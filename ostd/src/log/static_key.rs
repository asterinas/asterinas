// SPDX-License-Identifier: MPL-2.0

//! x86 jump labels for task-only Dynamic Debug sites.
//!
//! Each [`Entry`] describes a five-byte slot emitted by `debug!`.
//! [`Patch`] validates its current instruction before CPUs are parked.
//! Only the boot initializer and the serialized logging configuration
//! path may write the slots. No locks or allocations are needed while
//! other CPUs are parked.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::{
    cpu::{CpuSet, PinCurrentCpu},
    irq, smp, task,
};

const JMP_REL32: u8 = 0xe9;
const NOP: [u8; 5] = [0x0f, 0x1f, 0x44, 0, 0];

#[repr(C)]
struct Entry {
    slot: i32,
    target: i32,
    key: i32,
}

fn resolve(field: &i32) -> usize {
    core::ptr::from_ref(field)
        .addr()
        .wrapping_add_signed(*field as isize)
}

unsafe extern "C" {
    static __code_patch_branches_start: u8;
    static __code_patch_branches_end: u8;
    static __kernel_text_start: u8;
    static __etext: u8;
}

fn entries() -> &'static [Entry] {
    let start = (&raw const __code_patch_branches_start).cast::<Entry>();
    let size = (&raw const __code_patch_branches_end)
        .addr()
        .checked_sub(start.addr())
        .expect("invalid jump-label table range");
    if size == 0 {
        return &[];
    }
    assert!(start.is_aligned());
    assert_eq!(size % size_of::<Entry>(), 0);
    // SAFETY: The linker collects aligned triples of signed 32-bit offsets.
    unsafe { core::slice::from_raw_parts(start, size / size_of::<Entry>()) }
}

struct Patch {
    slot: usize,
    bytes: [u8; NOP.len()],
}

impl Patch {
    fn prepare(entry: &Entry, enabled: bool) -> Option<Self> {
        let slot = resolve(&entry.slot);
        let target = resolve(&entry.target);
        let text = (&raw const __kernel_text_start).addr()..(&raw const __etext).addr();
        let next_ip = slot.checked_add(NOP.len()).expect("jump slot overflow");
        assert!(text.contains(&slot) && next_ip <= text.end && text.contains(&target));
        assert!(!(slot..next_ip).contains(&target));
        let distance = i32::try_from(target as i128 - next_ip as i128)
            .expect("jump target out of rel32 range");
        let mut jump = [JMP_REL32; NOP.len()];
        jump[1..].copy_from_slice(&distance.to_le_bytes());
        let bytes = if enabled { jump } else { NOP };
        // SAFETY: The entire slot is in mapped kernel text. Configuration
        // serialization excludes other writers.
        let old = unsafe { (slot as *const [u8; NOP.len()]).read_volatile() };
        assert!(old == NOP || old == jump);
        (old != bytes).then_some(Self { slot, bytes })
    }

    /// Replaces the instruction in a previously validated slot.
    ///
    /// # Safety
    ///
    /// The caller must exclude concurrent execution and modification of
    /// the entire slot and serialize instruction execution on every CPU
    /// before allowing the site to execute again.
    unsafe fn write(&self) {
        // SAFETY: The caller excludes execution of this whole instruction.
        // The current x86 kernel image mapping is writable.
        unsafe { (self.slot as *mut [u8; NOP.len()]).write_volatile(self.bytes) };
    }
}

// Intel SDM, Vol. 3A, "Handling Self- and Cross-Modifying Code":
// both the writer and the executing CPUs serialize before resuming.
fn serialize() {
    core::arch::x86_64::__cpuid(0);
}

static PARKED: AtomicUsize = AtomicUsize::new(0);
static RELEASE: AtomicBool = AtomicBool::new(false);

fn park() {
    PARKED.fetch_add(1, Ordering::AcqRel);
    while !RELEASE.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    serialize();
    PARKED.fetch_sub(1, Ordering::AcqRel);
}

/// Called only from log initialization before AP startup or syscall entry.
pub(super) fn init_on_bsp(enabled: bool) {
    let entries = entries();
    if entries.is_empty() {
        return;
    }
    for entry in entries {
        if let Some(patch) = Patch::prepare(entry, enabled) {
            // SAFETY: No CPU can enter a syscall at this point.
            unsafe { patch.write() };
        }
    }
    serialize();
}

/// Called with the logging configuration mutex held, in task context.
pub(super) fn update(desired_fn: impl Fn(usize) -> Option<bool>) {
    let patches: Vec<_> = entries()
        .iter()
        .filter_map(|entry| Patch::prepare(entry, desired_fn(resolve(&entry.key))?))
        .collect();
    if patches.is_empty() {
        return;
    }

    assert!(crate::arch::irq::is_local_enabled());
    let pin = task::disable_preempt();
    let mut others = CpuSet::new_full();
    others.remove(pin.current_cpu());
    // The configuration lock spans the previous round's final decrement.
    // Enqueueing under each IPI queue lock publishes this reset to park().
    RELEASE.store(false, Ordering::Relaxed);
    let count = others.count();
    let _pending = smp::inter_processor_call(&others, park);
    while PARKED.load(Ordering::Acquire) != count {
        core::hint::spin_loop();
    }
    {
        let _irq = irq::disable_local();
        for patch in &patches {
            // SAFETY:
            // 1. The configuration lock excludes other writers. Peers are
            //    parked and no exceptional path reaches the audited sites.
            // 2. An IPI may suspend a syscall, but only at an instruction
            //    boundary (Intel SDM Vol. 3A, "Program or Task Restart").
            //    Each slot is one five-byte instruction in either state.
            // 3. Both the writer and parked peers serialize before resuming.
            unsafe { patch.write() };
        }
        serialize();
        RELEASE.store(true, Ordering::Release);
    }
    while PARKED.load(Ordering::Acquire) != 0 {
        core::hint::spin_loop();
    }
}
