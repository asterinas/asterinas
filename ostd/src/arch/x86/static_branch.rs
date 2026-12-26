// SPDX-License-Identifier: MPL-2.0

//! x86 debug branch updates using a dedicated IPI rendezvous.

use alloc::{boxed::Box, collections::BTreeMap, vec::Vec};
use core::{
    arch::x86_64::__cpuid,
    hint::spin_loop,
    sync::atomic::{AtomicU8, AtomicUsize, Ordering, compiler_fence},
};

use spin::Once;

use crate::{
    cpu::{CpuId, PinCurrentCpu},
    irq::IrqLine,
    log::dynamic_debug::{self, Update, UpdateError},
    util::id_set::Id,
};

const COLLECT: u8 = 1;
const SYNCHRONIZE: u8 = 2;
const RELEASE: u8 = 3;
const WATCHDOG_CYCLES: u64 = 30_000_000_000;
const NOP5: [u8; 5] = [0x0f, 0x1f, 0x44, 0x00, 0x00];

#[repr(C)]
struct Site {
    instruction: usize,
    enabled: usize,
    early: usize,
    descriptor: usize,
}

struct CpuState {
    requested: AtomicUsize,
    arrived: AtomicUsize,
    synchronized: AtomicUsize,
    exited: AtomicUsize,
}

struct Runtime {
    irq: IrqLine,
    cpus: Box<[CpuState]>,
    // Immutable records are validated once, before the first text transaction.
    sites: BTreeMap<usize, Vec<&'static Site>>,
}

static RUNTIME: Once<Runtime> = Once::new();
static PHASE: AtomicU8 = AtomicU8::new(RELEASE);
static GENERATION: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn init() {
    let cpus = (0..crate::cpu::num_cpus())
        .map(|_| CpuState {
            requested: AtomicUsize::new(0),
            arrived: AtomicUsize::new(0),
            synchronized: AtomicUsize::new(0),
            exited: AtomicUsize::new(0),
        })
        .collect();
    let mut irq = IrqLine::alloc().expect("no IRQ vector for dynamic debug");
    irq.on_active(|_| park());
    let sites = index_sites().expect("invalid dynamic debug branch directory");
    RUNTIME.call_once(|| Runtime { irq, cpus, sites });
}

fn sites() -> &'static [Site] {
    unsafe extern "C" {
        static __static_branch_sites: u8;
        static __static_branch_sites_end: u8;
    }
    let start = core::ptr::addr_of!(__static_branch_sites) as usize;
    let end = core::ptr::addr_of!(__static_branch_sites_end) as usize;
    assert_eq!((end - start) % size_of::<Site>(), 0);
    // SAFETY: OSDK retains and aligns this immutable section. Only the OSTD
    // branch macro emits its fixed four-word records. Integers are validated
    // against the inventory directory before any descriptor is dereferenced.
    unsafe { core::slice::from_raw_parts(start as *const Site, (end - start) / size_of::<Site>()) }
}

fn encode_jump(address: usize, target: usize) -> Result<[u8; 5], UpdateError> {
    let next = address.checked_add(5).ok_or(UpdateError::InvalidSlot)?;
    let relative: i32 = (target as i128 - next as i128)
        .try_into()
        .map_err(|_| UpdateError::InvalidSlot)?;
    let mut bytes = [0xe9, 0, 0, 0, 0];
    bytes[1..].copy_from_slice(&relative.to_le_bytes());
    Ok(bytes)
}

struct Patch {
    address: usize,
    old: [u8; 5],
    new: [u8; 5],
}

fn read_slot(address: usize) -> [u8; 5] {
    let mut bytes = [0; 5];
    for (index, byte) in bytes.iter_mut().enumerate() {
        // SAFETY: Addresses originate solely in the branch macro's retained
        // instruction records. The kernel text is mapped for its lifetime.
        *byte = unsafe { (address as *const u8).add(index).read_volatile() };
    }
    bytes
}

fn index_sites() -> Result<BTreeMap<usize, Vec<&'static Site>>, UpdateError> {
    unsafe extern "C" {
        static __dynamic_debug_text_start: u8;
        static __dynamic_debug_text_end: u8;
    }
    let text_start = core::ptr::addr_of!(__dynamic_debug_text_start) as usize;
    let text_end = core::ptr::addr_of!(__dynamic_debug_text_end) as usize;
    let mut ordered: Vec<_> = sites().iter().collect();
    ordered.sort_unstable_by_key(|site| site.instruction);
    let mut indexed: BTreeMap<usize, Vec<&'static Site>> = BTreeMap::new();
    let mut previous: Option<&Site> = None;
    for site in ordered {
        if site.instruction < text_start
            || site
                .instruction
                .checked_add(5)
                .is_none_or(|end| end > text_end)
            || !(text_start..text_end).contains(&site.enabled)
            || !(text_start..text_end).contains(&site.early)
        {
            return Err(UpdateError::InvalidSlot);
        }
        if !dynamic_debug::is_registered(site.descriptor) {
            return Err(UpdateError::InvalidDescriptor);
        }
        encode_jump(site.instruction, site.enabled)?;
        encode_jump(site.instruction, site.early)?;
        if let Some(old) = previous {
            if old.instruction == site.instruction
                && old.enabled == site.enabled
                && old.early == site.early
                && old.descriptor == site.descriptor
            {
                continue;
            }
            if old.instruction + 5 > site.instruction {
                return Err(UpdateError::InvalidSlot);
            }
        }
        indexed.entry(site.descriptor).or_default().push(site);
        previous = Some(site);
    }
    Ok(indexed)
}

fn prepare(updates: &[&Update]) -> Result<Vec<Patch>, UpdateError> {
    let runtime = RUNTIME.get().ok_or(UpdateError::Unavailable)?;
    let mut patches = Vec::new();
    for update in updates {
        let (descriptor, enabled) = dynamic_debug::desired(update);
        let Some(instances) = runtime
            .sites
            .get(&(core::ptr::from_ref(descriptor) as usize))
        else {
            // Metadata may survive a compile-time-eliminated call site.
            continue;
        };
        for site in instances {
            let old = if !dynamic_debug::is_ready() {
                encode_jump(site.instruction, site.early)?
            } else if descriptor.enabled() {
                encode_jump(site.instruction, site.enabled)?
            } else {
                NOP5
            };
            let new = if enabled {
                encode_jump(site.instruction, site.enabled)?
            } else {
                NOP5
            };
            if read_slot(site.instruction) != old {
                return Err(UpdateError::InvalidSlot);
            }
            if old != new {
                patches.push(Patch {
                    address: site.instruction,
                    old,
                    new,
                });
            }
        }
    }
    Ok(patches)
}

fn wait_for(mut complete: impl FnMut() -> bool) {
    // SAFETY: RDTSC is available on supported x86_64 CPUs.
    let start = unsafe { core::arch::x86_64::_rdtsc() };
    while !complete() {
        // SAFETY: RDTSC only reads the local timestamp counter.
        if unsafe { core::arch::x86_64::_rdtsc() }.wrapping_sub(start) >= WATCHDOG_CYCLES {
            fail_stop();
        }
        spin_loop();
    }
}

// A stopped CPU may own allocator or logging locks. Never unwind or call an
// injected power policy after a synchronization failure, because it may acquire
// one of those locks. Leave CPUs stopped if the direct platform exit fails.
// Upstream treats NMI and machine-check exceptions as fatal. During a text
// transaction, bypass the customizable panic handler, which could allocate or
// execute a branch while its bytes are being replaced.
pub(crate) fn critical_exception() {
    if PHASE.load(Ordering::Acquire) != RELEASE {
        fail_stop();
    }
}

fn fail_stop() -> ! {
    crate::arch::power::try_poweroff(crate::power::ExitCode::Failure);
    crate::arch::irq::disable_local_and_halt();
}

fn synchronize() {
    compiler_fence(Ordering::SeqCst);
    let _ = __cpuid(0);
    compiler_fence(Ordering::SeqCst);
}

fn park() {
    let runtime = RUNTIME.get().unwrap();
    let cpu = CpuId::current_racy().as_usize();
    let state = &runtime.cpus[cpu];
    let generation = state.requested.load(Ordering::Acquire);
    if generation == 0 || state.exited.load(Ordering::Acquire) >= generation {
        return;
    }
    state.arrived.store(generation, Ordering::Release);
    wait_for(|| PHASE.load(Ordering::Acquire) == SYNCHRONIZE);
    synchronize();
    state.synchronized.store(generation, Ordering::Release);
    wait_for(|| PHASE.load(Ordering::Acquire) == RELEASE);
    state.exited.store(generation, Ordering::Release);
}

struct WriteProtectGuard(x86_64::registers::control::Cr0Flags);

impl WriteProtectGuard {
    fn new(_guard: &crate::irq::DisabledLocalIrqGuard) -> Self {
        use x86_64::registers::control::{Cr0, Cr0Flags};
        let flags = Cr0::read();
        // SAFETY: The pinned coordinator has disabled IRQs and every other CPU
        // is parked. Only prevalidated branch slots are modified in this scope.
        unsafe { Cr0::write(flags - Cr0Flags::WRITE_PROTECT) };
        Self(flags)
    }
}

impl Drop for WriteProtectGuard {
    fn drop(&mut self) {
        // SAFETY: The same pinned coordinator restores its saved CR0 before
        // local IRQs can be enabled again.
        unsafe { x86_64::registers::control::Cr0::write(self.0) };
    }
}

fn write_slot(address: usize, bytes: &[u8; 5]) {
    for (index, byte) in bytes.iter().enumerate() {
        // SAFETY: The transaction owns the trusted slot, all remote CPUs are
        // parked and local IRQs and write protection are disabled.
        unsafe { (address as *mut u8).add(index).write_volatile(*byte) };
    }
}

/// Holds remote CPUs until the caller publishes descriptor states.
pub(crate) struct Rendezvous {
    generation: usize,
    coordinator: usize,
    irq: Option<crate::irq::DisabledLocalIrqGuard>,
    _patches: Vec<Patch>,
}

impl Drop for Rendezvous {
    fn drop(&mut self) {
        if self.generation == 0 {
            return;
        }
        let runtime = RUNTIME.get().unwrap();
        PHASE.store(RELEASE, Ordering::Release);
        wait_for(|| {
            runtime.cpus.iter().enumerate().all(|(cpu, state)| {
                cpu == self.coordinator || state.exited.load(Ordering::Acquire) == self.generation
            })
        });
        // Release IRQ masking before Patch storage is deallocated. A stopped
        // CPU may have been interrupted while holding an allocator lock.
        drop(self.irq.take());
    }
}

pub(crate) fn apply(updates: &[&Update]) -> Result<Rendezvous, UpdateError> {
    let patches = prepare(updates)?;
    let pin = crate::task::disable_preempt();
    let coordinator = pin.current_cpu().as_usize();
    if patches.is_empty() {
        return Ok(Rendezvous {
            generation: 0,
            coordinator,
            irq: None,
            _patches: patches,
        });
    }
    let runtime = RUNTIME.get().ok_or(UpdateError::Unavailable)?;
    let generation = GENERATION
        .fetch_add(1, Ordering::Relaxed)
        .checked_add(1)
        .expect("rendezvous generation exhausted");
    // Once a remote CPU parks, it may hold a lock needed by a local IRQ
    // callback. Mask local IRQs before sending the first stop request so the
    // coordinator cannot enter such a callback while waiting for rendezvous.
    let irq = crate::irq::disable_local();
    PHASE.store(COLLECT, Ordering::Release);
    for (cpu, state) in runtime.cpus.iter().enumerate() {
        if cpu == coordinator {
            continue;
        }
        state.requested.store(generation, Ordering::Release);
        crate::smp::send_debug_ipi(cpu, runtime.irq.num(), &irq);
    }
    wait_for(|| {
        runtime.cpus.iter().enumerate().all(|(cpu, state)| {
            cpu == coordinator || state.arrived.load(Ordering::Acquire) == generation
        })
    });
    let mut restored = false;
    {
        let _write_protect = WriteProtectGuard::new(&irq);
        for patch in &patches {
            write_slot(patch.address, &patch.new);
        }
        if patches
            .iter()
            .any(|patch| read_slot(patch.address) != patch.new)
        {
            for patch in &patches {
                write_slot(patch.address, &patch.old);
            }
            if !patches
                .iter()
                .all(|patch| read_slot(patch.address) == patch.old)
            {
                fail_stop();
            }
            restored = true;
        }
    }
    synchronize();
    PHASE.store(SYNCHRONIZE, Ordering::Release);
    wait_for(|| {
        runtime.cpus.iter().enumerate().all(|(cpu, state)| {
            cpu == coordinator || state.synchronized.load(Ordering::Acquire) == generation
        })
    });
    let rendezvous = Rendezvous {
        generation,
        coordinator,
        irq: Some(irq),
        _patches: patches,
    };
    if restored {
        drop(rendezvous);
        return Err(UpdateError::Restored);
    }
    Ok(rendezvous)
}
