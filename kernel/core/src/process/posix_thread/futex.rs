// SPDX-License-Identifier: MPL-2.0

use core::sync::atomic::{AtomicUsize, Ordering};

use int_to_c_enum::TryFromInt;
use ostd::{
    cpu::num_cpus,
    sync::{PreemptDisabled, Waiter, Waker},
};
use spin::Once;

use crate::{
    context::current_userspace,
    prelude::*,
    process::VmarSnapshot,
    time::wait::ManagedTimeout,
    vm::{page_cache::Vmo, perms::VmPerms, vmar::PageFaultInfo},
};

type FutexBitSet = u32;

const FUTEX_BITSET_MATCH_ANY: FutexBitSet = 0xFFFF_FFFF;

/// Specifies whether a futex is scoped to the current process or shared through
/// its backing mapping.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FutexVisibility {
    /// Uses the calling process's private futex namespace.
    Private,
    /// Derives the futex identity from the backing mapping when possible, and
    /// otherwise falls back to a process-local shared identity.
    Shared,
}

impl From<FutexFlags> for FutexVisibility {
    fn from(flags: FutexFlags) -> Self {
        if flags.contains(FutexFlags::FUTEX_PRIVATE) {
            Self::Private
        } else {
            Self::Shared
        }
    }
}

pub(crate) fn futex_wait(
    futex_addr: u64,
    futex_val: i32,
    timeout: Option<ManagedTimeout>,
    ctx: &Context,
    visibility: FutexVisibility,
) -> Result<()> {
    futex_wait_bitset(
        futex_addr as _,
        futex_val,
        timeout,
        FUTEX_BITSET_MATCH_ANY,
        ctx,
        visibility,
    )
}

pub(crate) fn futex_wait_bitset(
    futex_addr: Vaddr,
    futex_val: i32,
    timeout: Option<ManagedTimeout>,
    bitset: FutexBitSet,
    ctx: &Context,
    visibility: FutexVisibility,
) -> Result<()> {
    debug!(
        "futex_wait_bitset: addr = {:#x}, val = {}, bitset = {:#x}",
        futex_addr, futex_val, bitset
    );

    if bitset == 0 {
        return Err(errno!(EINVAL, "at least one bit should be set"));
    }

    let user_space = ctx.user_space();
    let futex_key = FutexKey::new(futex_addr, bitset, &user_space, visibility)?;
    let (_, futex_bucket_ref) = get_futex_bucket(&futex_key);
    let (futex_item, waiter) = FutexItem::create(futex_key);
    let in_bucket = futex_item.in_bucket.clone();

    let (mut futex_bucket, val) = loop {
        // Lock the futex bucket first to avoid race conditions.
        let futex_bucket = futex_bucket_ref.lock();

        let pf_result = ctx
            .thread_local
            .with_page_fault_disabled(|| user_space.atomic_load::<u32>(futex_addr));
        if let Some(result) = pf_result {
            break (futex_bucket, result?);
        }

        drop(futex_bucket);

        // The futex word is aligned on a 4-byte boundary, so it cannot cross the page boundary.
        user_space
            .vmar()
            .handle_page_fault(&PageFaultInfo::new(futex_addr, VmPerms::READ))
            .map_err(|_| {
                errno!(
                    EFAULT,
                    "the page fault of the futex word cannot be resolved",
                )
            })?;
    };

    if val != futex_val.cast_unsigned() {
        return Err(errno!(
            EAGAIN,
            "the futex word does not contain the expected value"
        ));
    }

    futex_bucket.add_item(futex_item);

    // Release the lock.
    drop(futex_bucket);

    let has_timeout = timeout.is_some();
    // FIXME: Ideally, `pause_timeout` should return `Ok(())` when a futex wake wins the race, but
    // it currently may return errors due to race conditions.
    let result = waiter
        .pause_timeout(&timeout.into())
        .map_err(|err| match err.error() {
            Errno::ERESTARTSYS if has_timeout => errno!(EINTR, "futex wait was interrupted"),
            _ => err,
        });

    // Ensure that the `FutexItem` is removed from the bucket:
    // - If the item has already been removed, that means a futex wake has won the race, so we
    //   report success to the user.
    // - Otherwise, we remove the item and return an error according to the wait result.
    loop {
        let bucket_index = in_bucket.load(Ordering::Relaxed);
        if bucket_index == IN_BUCKET_REMOVED {
            return Ok(());
        }
        debug_assert_ne!(bucket_index, IN_BUCKET_UNQUEUED);

        let mut futex_bucket = FUTEX_BUCKETS
            .get()
            .unwrap()
            .get_bucket_by_index(bucket_index)
            .lock();
        // Re-check that the waiter is still in the bucket.
        if in_bucket.load(Ordering::Relaxed) != bucket_index {
            continue;
        }

        futex_bucket
            .remove_by_waker(&waiter.waker())
            .expect("item should be in bucket `in_bucket`");
        break;
    }

    match result {
        Err(err) => Err(err),
        // Spurious wakeups. Return `EINTR` anyway.
        Ok(()) => Err(errno!(EINTR, "a spurious wakeup occurs on the futex")),
    }
}

pub(crate) fn futex_wake(
    futex_addr: Vaddr,
    max_count: usize,
    visibility: FutexVisibility,
) -> Result<usize> {
    futex_wake_bitset(futex_addr, max_count, FUTEX_BITSET_MATCH_ANY, visibility)
}

pub(crate) fn futex_wake_bitset(
    futex_addr: Vaddr,
    max_count: usize,
    bitset: FutexBitSet,
    visibility: FutexVisibility,
) -> Result<usize> {
    debug!(
        "futex_wake_bitset: addr = {:#x}, max_count = {}, bitset = {:#x}",
        futex_addr, max_count, bitset
    );

    if bitset == 0 {
        return Err(errno!(EINVAL, "at least one bit should be set"));
    }

    let futex_key = FutexKey::new(futex_addr, bitset, &current_userspace!(), visibility)?;
    let (_, futex_bucket_ref) = get_futex_bucket(&futex_key);
    let mut futex_bucket = futex_bucket_ref.lock();
    let res = futex_bucket.remove_and_wake_items(&futex_key, max_count);

    Ok(res)
}

/// This struct encodes the operation and comparison that are to be performed during
/// the futex operation with `FUTEX_WAKE_OP`.
///
/// The encoding is as follows:
///
/// +---+---+-----------+-----------+
/// |op |cmp|   oparg   |  cmparg   |
/// +---+---+-----------+-----------+
///   4   4       12          12    <== # of bits
///
/// Reference: <https://man7.org/linux/man-pages/man2/futex.2.html>.
struct FutexWakeOpEncode {
    op: FutexWakeOp,
    /// A flag indicating that the operation will use `1 << oparg`
    /// as the operand instead of `oparg` when it is set `true`.
    ///
    /// e.g. With this flag, [`FutexWakeOp::FUTEX_OP_ADD`] will be interpreted
    /// as `res = (1 << oparg) + oldval`.
    is_oparg_shift: bool,
    cmp: FutexWakeCmp,
    oparg: u32,
    cmparg: u32,
}

#[expect(non_camel_case_types)]
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, TryFromInt)]
enum FutexWakeOp {
    /// Calculate `res = oparg`.
    FUTEX_OP_SET = 0,
    /// Calculate `res = oparg + oldval`.
    FUTEX_OP_ADD = 1,
    /// Calculate `res = oparg | oldval`.
    FUTEX_OP_OR = 2,
    /// Calculate `res = oparg & !oldval`.
    FUTEX_OP_ANDN = 3,
    /// Calculate `res = oparg ^ oldval`.
    FUTEX_OP_XOR = 4,
}

#[expect(non_camel_case_types)]
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, TryFromInt)]
enum FutexWakeCmp {
    /// If (oldval == cmparg) do wake.
    FUTEX_OP_CMP_EQ = 0,
    /// If (oldval != cmparg) do wake.
    FUTEX_OP_CMP_NE = 1,
    /// If (oldval < cmparg) do wake.
    FUTEX_OP_CMP_LT = 2,
    /// If (oldval <= cmparg) do wake.
    FUTEX_OP_CMP_LE = 3,
    /// If (oldval > cmparg) do wake.
    FUTEX_OP_CMP_GT = 4,
    /// If (oldval >= cmparg) do wake.
    FUTEX_OP_CMP_GE = 5,
}

impl FutexWakeOpEncode {
    fn from_u32(bits: u32) -> Result<Self> {
        let is_oparg_shift = (bits >> 31) & 1 == 1;
        let op = FutexWakeOp::try_from((bits >> 28) & 0x7)?;
        let cmp = FutexWakeCmp::try_from((bits >> 24) & 0xf)?;
        let oparg = (bits >> 12) & 0xfff;
        let cmparg = bits & 0xfff;

        Ok(FutexWakeOpEncode {
            op,
            is_oparg_shift,
            cmp,
            oparg,
            cmparg,
        })
    }

    fn calculate_new_val(&self, old_val: u32) -> u32 {
        let oparg = if self.is_oparg_shift {
            if self.oparg > 31 {
                // Linux might return EINVAL in the future
                // Reference: https://elixir.bootlin.com/linux/v6.15.2/source/kernel/futex/waitwake.c#L211-L222
                warn!("futex_wake_op: program tries to shift op by {}", self.oparg);
            }

            1 << (self.oparg & 31)
        } else {
            self.oparg
        };

        match self.op {
            FutexWakeOp::FUTEX_OP_SET => oparg,
            FutexWakeOp::FUTEX_OP_ADD => oparg.wrapping_add(old_val),
            FutexWakeOp::FUTEX_OP_OR => oparg | old_val,
            FutexWakeOp::FUTEX_OP_ANDN => !oparg & old_val,
            FutexWakeOp::FUTEX_OP_XOR => oparg ^ old_val,
        }
    }

    fn should_wake(&self, old_val: u32) -> bool {
        match self.cmp {
            FutexWakeCmp::FUTEX_OP_CMP_EQ => old_val == self.cmparg,
            FutexWakeCmp::FUTEX_OP_CMP_NE => old_val != self.cmparg,
            FutexWakeCmp::FUTEX_OP_CMP_LT => old_val < self.cmparg,
            FutexWakeCmp::FUTEX_OP_CMP_LE => old_val <= self.cmparg,
            FutexWakeCmp::FUTEX_OP_CMP_GT => old_val > self.cmparg,
            FutexWakeCmp::FUTEX_OP_CMP_GE => old_val >= self.cmparg,
        }
    }
}

pub(crate) fn futex_wake_op(
    futex_addr_1: Vaddr,
    futex_addr_2: Vaddr,
    max_count_1: usize,
    max_count_2: usize,
    wake_op_bits: u32,
    ctx: &Context,
    visibility: FutexVisibility,
) -> Result<usize> {
    let wake_op = FutexWakeOpEncode::from_u32(wake_op_bits)?;

    let user_space = ctx.user_space();
    let futex_key_1 = FutexKey::new(
        futex_addr_1,
        FUTEX_BITSET_MATCH_ANY,
        &user_space,
        visibility,
    )?;
    let futex_key_2 = FutexKey::new(
        futex_addr_2,
        FUTEX_BITSET_MATCH_ANY,
        &user_space,
        visibility,
    )?;

    let (mut futex_bucket_1, mut futex_bucket_2, old_val) = loop {
        let (futex_bucket_1, futex_bucket_2) = lock_bucket_pairs(&futex_key_1, &futex_key_2);

        let pf_result = ctx.thread_local.with_page_fault_disabled(|| {
            user_space
                .atomic_fetch_update::<u32>(futex_addr_2, |val| wake_op.calculate_new_val(val))
        });
        if let Some(result) = pf_result {
            break (futex_bucket_1, futex_bucket_2, result?);
        }

        drop(futex_bucket_1);
        drop(futex_bucket_2);

        // The futex word is aligned on a 4-byte boundary, so it cannot cross the page boundary.
        user_space
            .vmar()
            .handle_page_fault(&PageFaultInfo::new(
                futex_addr_2,
                VmPerms::READ | VmPerms::WRITE,
            ))
            .map_err(|_| {
                errno!(
                    EFAULT,
                    "the page fault of the futex word cannot be resolved",
                )
            })?;
    };

    let mut res = futex_bucket_1.remove_and_wake_items(&futex_key_1, max_count_1);
    if wake_op.should_wake(old_val) {
        let bucket = futex_bucket_2.as_mut().unwrap_or(&mut futex_bucket_1);
        res += bucket.remove_and_wake_items(&futex_key_2, max_count_2);
    }

    Ok(res)
}

/// Wakes up to `max_nwakes` waiters on `futex_addr` and requeues up to
/// `max_nrequeues` of the remaining waiters to `futex_new_addr`.
///
/// Returns the total number of waiters that are woken up or requeued.
pub(crate) fn futex_requeue(
    futex_addr: Vaddr,
    max_nwakes: usize,
    max_nrequeues: usize,
    futex_new_addr: Vaddr,
    ctx: &Context,
    visibility: FutexVisibility,
) -> Result<usize> {
    let user_space = ctx.user_space();
    let futex_key = FutexKey::new(futex_addr, FUTEX_BITSET_MATCH_ANY, &user_space, visibility)?;
    let futex_new_key = FutexKey::new(
        futex_new_addr,
        FUTEX_BITSET_MATCH_ANY,
        &user_space,
        visibility,
    )?;

    let (mut futex_bucket, futex_new_bucket) = lock_bucket_pairs(&futex_key, &futex_new_key);

    let nwakes = futex_bucket.remove_and_wake_items(&futex_key, max_nwakes);

    let nrequeues = if let Some(mut futex_new_bucket) = futex_new_bucket {
        futex_bucket.requeue_items_to_another_bucket(
            &futex_key,
            &mut futex_new_bucket,
            &futex_new_key,
            max_nrequeues,
        )
    } else {
        futex_bucket.update_item_keys(&futex_key, &futex_new_key, max_nrequeues)
    };

    Ok(nwakes + nrequeues)
}

static FUTEX_BUCKETS: Once<FutexBucketVec> = Once::new();

/// Gets the futex hash bucket count.
///
/// This number is calculated the same way as Linux's:
/// <https://elixir.bootlin.com/linux/v6.17/source/kernel/futex/core.c#L1981>.
fn get_bucket_count() -> usize {
    ((1 << 8) * num_cpus()).next_power_of_two()
}

fn get_futex_bucket(key: &FutexKey) -> (usize, &'static SpinLock<FutexBucket>) {
    FUTEX_BUCKETS.get().unwrap().get_bucket(key)
}

/// Locks the futex buckets associated with a given pair of keys in a consistent
/// order to avoid deadlock.
///
/// The order is defined by comparing the respective bucket indices and then locking
/// the one with the lowest index first. If both keys belong to the same bucket,
/// lock it and return the second lock guard as `None`.
fn lock_bucket_pairs(
    futex_key_1: &FutexKey,
    futex_key_2: &FutexKey,
) -> (
    SpinLockGuard<'static, FutexBucket, PreemptDisabled>,
    Option<SpinLockGuard<'static, FutexBucket, PreemptDisabled>>,
) {
    let (index_1, futex_bucket_ref_1) = get_futex_bucket(futex_key_1);
    let (index_2, futex_bucket_ref_2) = get_futex_bucket(futex_key_2);

    match index_1.cmp(&index_2) {
        core::cmp::Ordering::Equal => (futex_bucket_ref_1.lock(), None),
        core::cmp::Ordering::Less => {
            let bucket_1 = futex_bucket_ref_1.lock();
            let bucket_2 = futex_bucket_ref_2.lock();
            (bucket_1, Some(bucket_2))
        }
        core::cmp::Ordering::Greater => {
            let bucket_2 = futex_bucket_ref_2.lock();
            let bucket_1 = futex_bucket_ref_1.lock();
            (bucket_1, Some(bucket_2))
        }
    }
}

/// Initializes the futex system.
pub(crate) fn init() {
    FUTEX_BUCKETS.call_once(|| FutexBucketVec::new(get_bucket_count()));
}

struct FutexBucketVec {
    vec: Vec<SpinLock<FutexBucket>>,
}

impl FutexBucketVec {
    pub(self) fn new(size: usize) -> FutexBucketVec {
        let mut buckets = FutexBucketVec {
            vec: Vec::with_capacity(size),
        };
        for _ in 0..size {
            let bucket = SpinLock::new(FutexBucket::new());
            buckets.vec.push(bucket);
        }
        buckets
    }

    pub(self) fn get_bucket(&self, key: &FutexKey) -> (usize, &SpinLock<FutexBucket>) {
        // Since `self.size()` is known to be a power of 2, the following is
        // equivalent to `key.hash % self.size()`, buf faster.
        let index = key.hash & (self.size() - 1);
        (index, &self.vec[index])
    }

    pub(self) fn get_bucket_by_index(&self, index: usize) -> &SpinLock<FutexBucket> {
        &self.vec[index]
    }

    pub(self) fn size(&self) -> usize {
        self.vec.len()
    }
}

struct FutexBucket {
    items: Vec<FutexItem>,
}

impl FutexBucket {
    pub(self) fn new() -> FutexBucket {
        FutexBucket {
            items: Vec::with_capacity(1),
        }
    }

    pub(self) fn add_item(&mut self, item: FutexItem) {
        item.in_bucket
            .store(get_futex_bucket(&item.key).0, Ordering::Relaxed);
        self.items.push(item);
    }

    pub(self) fn remove_by_waker(&mut self, waker: &Arc<Waker>) -> Option<FutexItem> {
        let idx = self
            .items
            .iter()
            .position(|item| Arc::ptr_eq(&item.waker, waker))?;
        let item = self.items.swap_remove(idx);
        item.in_bucket.store(IN_BUCKET_REMOVED, Ordering::Relaxed);
        Some(item)
    }

    pub(self) fn remove_and_wake_items(&mut self, key: &FutexKey, max_count: usize) -> usize {
        let mut count = 0;

        self.items.retain(|item| {
            if item.key.match_up(key) && count < max_count && item.wake() {
                count += 1;
                item.in_bucket.store(IN_BUCKET_REMOVED, Ordering::Relaxed);
                false
            } else {
                true
            }
        });

        count
    }

    /// Updates matching items' futex identity while preserving each item's bitset;
    /// the bitset in `new_key` is ignored.
    pub(self) fn update_item_keys(
        &mut self,
        key: &FutexKey,
        new_key: &FutexKey,
        max_count: usize,
    ) -> usize {
        let mut count = 0;

        for item in self
            .items
            .iter_mut()
            .filter(|item| item.key.match_up(key))
            .take(max_count)
        {
            item.key = FutexKey {
                bitset: item.key.bitset,
                ..new_key.clone()
            };
            count += 1;
        }

        count
    }

    /// Moves matching items to another bucket while preserving each item's bitset;
    /// the bitset in `new_key` is ignored.
    pub(self) fn requeue_items_to_another_bucket(
        &mut self,
        key: &FutexKey,
        another: &mut Self,
        new_key: &FutexKey,
        max_nrequeues: usize,
    ) -> usize {
        let mut count = 0;

        self.items
            .extract_if(.., |item| {
                if item.key.match_up(key) && count < max_nrequeues {
                    count += 1;
                    true
                } else {
                    false
                }
            })
            .for_each(|mut extracted| {
                extracted.key = FutexKey {
                    bitset: extracted.key.bitset,
                    ..new_key.clone()
                };
                another.add_item(extracted);
            });

        count
    }
}

const IN_BUCKET_UNQUEUED: usize = usize::MAX;
const IN_BUCKET_REMOVED: usize = usize::MAX - 1;

struct FutexItem {
    key: FutexKey,
    waker: Arc<Waker>,
    /// The index of the bucket this item is in.
    ///
    /// Must be updated while holding the lock of that bucket so that the lock owner can be certain
    /// that the item is still in the bucket.
    in_bucket: Arc<AtomicUsize>,
}

impl FutexItem {
    pub(self) fn create(key: FutexKey) -> (Self, Waiter) {
        let (waiter, waker) = Waiter::new_pair();
        let futex_item = FutexItem {
            key,
            waker,
            in_bucket: Arc::new(AtomicUsize::new(IN_BUCKET_UNQUEUED)),
        };

        (futex_item, waiter)
    }

    #[must_use]
    pub(self) fn wake(&self) -> bool {
        self.waker.wake_up()
    }
}

/// The identity used for futex namespace and backing selection.
#[derive(Clone, Debug)]
enum FutexIdentity {
    Private { vmar: VmarSnapshot, addr: Vaddr },
    SharedLocal { vmar: VmarSnapshot, addr: Vaddr },
    Shared { vmo: Weak<Vmo>, offset: usize },
}

/// The lookup key used for futex bucket selection and matching.
#[derive(Clone, Debug)]
struct FutexKey {
    /// A hash value deterministically computed from the futex identity.
    hash: usize,
    identity: FutexIdentity,
    bitset: FutexBitSet,
}

impl FutexKey {
    pub(self) fn new(
        addr: Vaddr,
        bitset: FutexBitSet,
        user_space: &CurrentUserSpace<'_>,
        visibility: FutexVisibility,
    ) -> Result<Self> {
        // "On all platforms, futexes are four-byte integers that must be aligned on a four-byte
        // boundary."
        // Reference: <https://man7.org/linux/man-pages/man2/futex.2.html>.
        if !addr.is_multiple_of(align_of::<u32>()) {
            return Err(errno!(
                EINVAL,
                "the futex word is not aligned on a four-byte boundary"
            ));
        }

        let identity = match visibility {
            FutexVisibility::Private => FutexIdentity::Private {
                vmar: user_space.vmar_snapshot(),
                addr,
            },
            FutexVisibility::Shared => {
                let backing = user_space
                    .vmar()
                    .query(addr..addr + 1)
                    .iter()
                    .next()
                    .map(|mapping| mapping.futex_backing(addr))
                    .transpose()?
                    .flatten();

                backing.map_or(
                    FutexIdentity::SharedLocal {
                        vmar: user_space.vmar_snapshot(),
                        addr,
                    },
                    |(vmo, offset)| FutexIdentity::Shared { vmo, offset },
                )
            }
        };

        let hash = identity.hash();

        Ok(Self {
            hash,
            identity,
            bitset,
        })
    }

    pub(self) fn match_up(&self, another: &Self) -> bool {
        self.identity.match_up(&another.identity) && (self.bitset & another.bitset) != 0
    }
}

impl FutexIdentity {
    fn hash(&self) -> usize {
        // Use a distinct `initval` salt for each futex namespace so that
        // `Private`, `SharedLocal`, and `Shared` keys do not collapse into the
        // same buckets when their folded key material happens to match.
        match self {
            FutexIdentity::Private { vmar, addr } => {
                let vmar_id = vmar.as_ptr() as u64;
                let vmar_mix = (vmar_id as u32) ^ ((vmar_id >> 32) as u32).rotate_left(16);
                jhash::jhash_3vals(*addr as u32, (*addr >> 32) as u32, vmar_mix, 0) as usize
            }
            FutexIdentity::SharedLocal { vmar, addr } => {
                let vmar_id = vmar.as_ptr() as u64;
                let vmar_mix = (vmar_id as u32) ^ ((vmar_id >> 32) as u32).rotate_left(16);
                jhash::jhash_3vals(*addr as u32, (*addr >> 32) as u32, vmar_mix, 1) as usize
            }
            FutexIdentity::Shared { vmo, offset } => {
                let vmo_id = Weak::as_ptr(vmo) as u64;
                let vmo_mix = (vmo_id as u32) ^ ((vmo_id >> 32) as u32).rotate_left(16);
                jhash::jhash_3vals(*offset as u32, (*offset >> 32) as u32, vmo_mix, 2) as usize
            }
        }
    }

    fn match_up(&self, another: &Self) -> bool {
        match (self, another) {
            (
                FutexIdentity::Private {
                    vmar: left_vmar,
                    addr: left_addr,
                },
                FutexIdentity::Private {
                    vmar: right_vmar,
                    addr: right_addr,
                },
            )
            | (
                FutexIdentity::SharedLocal {
                    vmar: left_vmar,
                    addr: left_addr,
                },
                FutexIdentity::SharedLocal {
                    vmar: right_vmar,
                    addr: right_addr,
                },
            ) => left_addr == right_addr && left_vmar.ptr_eq(right_vmar),
            (
                FutexIdentity::Shared {
                    vmo: left_vmo,
                    offset: left_offset,
                },
                FutexIdentity::Shared {
                    vmo: right_vmo,
                    offset: right_offset,
                },
            ) => left_offset == right_offset && Weak::ptr_eq(left_vmo, right_vmo),
            _ => false,
        }
    }
}

// Reference: <https://elixir.bootlin.com/linux/v6.18.2/source/include/uapi/linux/futex.h#L11>
#[expect(non_camel_case_types)]
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, TryFromInt)]
pub(crate) enum FutexOp {
    FUTEX_WAIT = 0,
    FUTEX_WAKE = 1,
    FUTEX_FD = 2,
    FUTEX_REQUEUE = 3,
    FUTEX_CMP_REQUEUE = 4,
    FUTEX_WAKE_OP = 5,
    FUTEX_LOCK_PI = 6,
    FUTEX_UNLOCK_PI = 7,
    FUTEX_TRYLOCK_PI = 8,
    FUTEX_WAIT_BITSET = 9,
    FUTEX_WAKE_BITSET = 10,
}

bitflags! {
    // Reference: <https://elixir.bootlin.com/linux/v6.18.2/source/include/uapi/linux/futex.h#L26>
    #[derive(Clone, Copy, Debug)]
    pub(crate) struct FutexFlags: u32 {
        const FUTEX_PRIVATE        = 128;
        const FUTEX_CLOCK_REALTIME = 256;
    }
}

pub(crate) fn futex_op_and_flags_from_u32(bits: u32) -> Result<(FutexOp, FutexFlags)> {
    const FUTEX_OP_MASK: u32 = 0x0000_000F;
    const FUTEX_FLAGS_MASK: u32 = 0xFFFF_FFF0;

    let op = {
        let op_bits = bits & FUTEX_OP_MASK;
        FutexOp::try_from(op_bits)?
    };

    let flags = {
        let flags_bits = bits & FUTEX_FLAGS_MASK;
        FutexFlags::from_bits(flags_bits).ok_or_else(|| errno!(EINVAL, "invalid futex flags"))?
    };

    Ok((op, flags))
}
