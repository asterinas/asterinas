// SPDX-License-Identifier: MPL-2.0

//! Provides access to the performance counters of one logical CPU.
//!
//! [`PmuRegisters::probe`] discovers the local register layout. The kernel chooses an event
//! and a counter, then [`PmuRegisters::configure`] reserves it until [`Counter::stop`].
//! The CPU or hypervisor must expose the registers advertised by CPUID.

pub(super) mod probe;

use x86::msr;

use crate::{
    Error, Result,
    arch::irq,
    cpu::{CpuId, PinCurrentCpu},
    irq::DisabledLocalIrqGuard,
};

/// The counters and register capabilities discovered on one logical CPU.
///
/// The kernel can query the cached capabilities from any CPU.
/// Only the CPU that produced this value can configure its counters.
#[derive(Debug)]
pub struct PmuRegisters {
    cpu: CpuId,
    layout: CounterLayout,
    programmable: u32,
    programmable_width: u8,
    fixed: u32,
    fixed_width: u8,
    global_msr: Option<u32>,
    reload: u64,
    pebs: u64,
}

/// The register addressing scheme for the local PMU.
#[derive(Debug)]
enum CounterLayout {
    Intel { events: u32, extended: bool },
    AmdCore,
    AmdLegacy,
}

/// Selects one counter and, for a programmable counter, the event to count.
///
/// The kernel chooses the event encoding. The PMU supplies the register layout.
#[derive(Clone, Copy, Debug)]
pub enum CounterConfig {
    /// The counter index determines the event.
    Fixed(u32),
    /// A programmable counter with an eight-bit event selector.
    Programmable {
        /// The counter index in [`PmuRegisters::programmable_mask`].
        index: u32,
        /// The low eight bits of the event-select register.
        code: u8,
    },
}

/// The privilege levels at which the counter runs.
#[derive(Clone, Copy, Debug)]
#[repr(u64)]
pub enum Privilege {
    /// Count only at privilege levels 1 through 3.
    User = 1,
    /// Count only at privilege level 0.
    Os = 2,
    /// Count at all privilege levels.
    Both = 3,
}

impl PmuRegisters {
    /// Returns the number of counters, including those currently in use.
    pub fn num_counters(&self) -> usize {
        (self.programmable.count_ones() + self.fixed.count_ones()) as usize
    }

    /// Returns the programmable counter bitmap. Bit `i` identifies counter `i`.
    pub fn programmable_mask(&self) -> u32 {
        self.programmable
    }

    /// Returns the width of a programmable counter in bits, or zero if none exist.
    pub fn programmable_width(&self) -> u8 {
        self.programmable_width
    }

    /// Returns the fixed counter bitmap. Bit `i` identifies counter `i`.
    pub fn fixed_mask(&self) -> u32 {
        self.fixed
    }

    /// Returns the width of a fixed counter in bits, or zero if none exist.
    pub fn fixed_width(&self) -> u8 {
        self.fixed_width
    }

    /// Returns the Intel architectural event bitmap, or `None` on AMD.
    ///
    /// A set bit denotes an event available on programmable counters.
    pub fn intel_event_mask(&self) -> Option<u32> {
        match self.layout {
            CounterLayout::Intel { events, .. } => Some(events),
            CounterLayout::AmdCore | CounterLayout::AmdLegacy => None,
        }
    }

    /// Reserves an idle counter and leaves it stopped.
    ///
    /// Returns `Ok(None)` without writing registers if the counter is busy.
    /// An absent counter, the wrong CPU or enabled interrupts cause [`Error::IoError`]
    /// before any register access.
    pub fn configure(
        &self,
        config: CounterConfig,
        privilege: Privilege,
        irq_guard: &DisabledLocalIrqGuard,
    ) -> Result<Option<Counter>> {
        if !on_owner(self.cpu, irq_guard) {
            return Err(Error::IoError);
        }
        let (count_msr, control, bits, slot) = match config {
            CounterConfig::Fixed(index) if contains(self.fixed, index) => {
                let slot = FIXED_SLOT_BASE + index;
                let count = match self.layout {
                    CounterLayout::Intel { extended: true, .. } => extended_base(slot),
                    _ => msr::IA32_FIXED_CTR0 + index,
                };
                // Fixed counters put OS before USR, the reverse of programmable counters.
                let modes = match privilege {
                    Privilege::User => 2,
                    Privilege::Os => 1,
                    Privilege::Both => 3,
                };
                let shift = FIXED_CTRL_STRIDE * index;
                let field = MsrField::new(msr::IA32_FIXED_CTR_CTRL, FIXED_CTRL_MASK << shift);
                (count, field, modes << shift, slot)
            }
            CounterConfig::Programmable { index, code } if contains(self.programmable, index) => {
                let (count, select) = match self.layout {
                    CounterLayout::Intel {
                        extended: false, ..
                    } => (msr::IA32_PMC0 + index, msr::IA32_PERFEVTSEL0 + index),
                    CounterLayout::Intel { extended: true, .. } => {
                        (extended_base(index), extended_base(index) + 1)
                    }
                    CounterLayout::AmdCore => (0xc001_0201 + 2 * index, 0xc001_0200 + 2 * index),
                    CounterLayout::AmdLegacy => (AMD_LEGACY_CTR + index, AMD_LEGACY_CTL + index),
                };
                let bits = u64::from(code) | ((privilege as u64) << 16);
                (count, MsrField::new(select, u64::MAX), bits, index)
            }
            _ => return Err(Error::IoError),
        };

        let bit = 1u64 << slot;
        let base = extended_base(slot);
        // SAFETY: The owner's masks select implemented registers. Intel auto reload
        // uses CFG_B and CFG_C, while architectural PEBS alone uses only CFG_C.
        let busy = unsafe {
            msr::rdmsr(control.msr) & control.mask != 0
                || (self.reload & bit != 0 && msr::rdmsr(base + 2) != 0)
                || ((self.reload | self.pebs) & bit != 0 && msr::rdmsr(base + 3) != 0)
        };
        if busy {
            return Ok(None);
        }

        // Fixed counters start as soon as their mode bits are set. A programmable
        // counter has its own enable bit, so an open global gate can stay open.
        let global = self.global_msr.map(|msr| MsrField::new(msr, bit));
        let saved_gate = global.as_ref().map_or(0, |gate| match config {
            CounterConfig::Fixed(_) => gate.replace(0, irq_guard),
            CounterConfig::Programmable { .. } => gate.read(irq_guard),
        });
        let counter = Counter {
            cpu: self.cpu,
            count_msr,
            control,
            config_bits: bits,
            global,
            saved_gate,
        };
        counter.program(bits, irq_guard);
        Ok(Some(counter))
    }
}

/// A hardware counter reserved until [`Self::stop`] on its owning CPU.
#[must_use = "dropping a counter leaves its registers occupied"]
#[derive(Debug)]
pub struct Counter {
    cpu: CpuId,
    count_msr: u32,
    control: MsrField,
    config_bits: u64,
    global: Option<MsrField>,
    saved_gate: u64,
}

impl Counter {
    /// Returns the logical CPU that owns this counter.
    pub fn cpu(&self) -> CpuId {
        self.cpu
    }

    /// Starts counting on the owner CPU and returns the initial raw count.
    pub fn start(&self, irq_guard: &DisabledLocalIrqGuard) -> Result<u64> {
        let initial = self.read(irq_guard)?;
        if self.is_programmable() {
            // SAFETY: The read checked the owner. A programmable counter owns
            // its entire event selector and only the enable bit changes here.
            unsafe { msr::wrmsr(self.control.msr, self.config_bits | EVTSEL_ENABLE) };
        }
        if let Some(gate) = self.managed_gate() {
            gate.replace(gate.mask, irq_guard);
        }
        Ok(initial)
    }

    /// Reads the raw count on the owner CPU.
    ///
    /// The caller applies the counter width reported by [`PmuRegisters`].
    pub fn read(&self, irq_guard: &DisabledLocalIrqGuard) -> Result<u64> {
        if !on_owner(self.cpu, irq_guard) {
            return Err(Error::IoError);
        }
        Ok(self.read_raw(irq_guard))
    }

    /// Stops counting, reads the final value and releases the counter.
    ///
    /// Returns the untouched counter for retry on the wrong CPU or with IRQs enabled.
    pub fn stop(self, irq_guard: &DisabledLocalIrqGuard) -> core::result::Result<u64, Self> {
        if !on_owner(self.cpu, irq_guard) {
            return Err(self);
        }
        if let Some(gate) = self.managed_gate() {
            gate.replace(0, irq_guard);
        }
        self.program(0, irq_guard);
        let last = self.read_raw(irq_guard);
        if self.saved_gate != 0
            && let Some(gate) = self.managed_gate()
        {
            gate.replace(self.saved_gate, irq_guard);
        }
        Ok(last)
    }

    fn is_programmable(&self) -> bool {
        self.control.mask == u64::MAX
    }

    /// Leaves an already-open global gate alone if the counter has its own enable bit.
    fn managed_gate(&self) -> Option<&MsrField> {
        self.global
            .as_ref()
            .filter(|_| !self.is_programmable() || self.saved_gate == 0)
    }

    fn read_raw(&self, _irq_guard: &DisabledLocalIrqGuard) -> u64 {
        // SAFETY: Both callers verified the owner of this enumerated counter.
        unsafe { msr::rdmsr(self.count_msr) }
    }

    fn program(&self, bits: u64, irq_guard: &DisabledLocalIrqGuard) {
        if self.is_programmable() {
            // SAFETY: This counter exclusively owns its programmable selector.
            unsafe { msr::wrmsr(self.control.msr, bits) };
        } else {
            self.control.replace(bits, irq_guard);
        }
        if let Some(gate) = &self.global {
            // SAFETY: Both vendors place overflow reset after global control.
            // Writing one clears only this counter's status.
            unsafe { msr::wrmsr(gate.msr + 1, gate.mask) };
        }
    }
}

/// The bits of a control register owned by one counter.
#[derive(Debug)]
struct MsrField {
    msr: u32,
    mask: u64,
}

impl MsrField {
    fn new(msr: u32, mask: u64) -> Self {
        Self { msr, mask }
    }

    fn read(&self, _irq_guard: &DisabledLocalIrqGuard) -> u64 {
        // SAFETY: The register belongs to the probed layout on the current CPU.
        unsafe { msr::rdmsr(self.msr) & self.mask }
    }

    /// Replaces the field and returns its previous bits in their original positions.
    fn replace(&self, bits: u64, _irq_guard: &DisabledLocalIrqGuard) -> u64 {
        // SAFETY: Only the owner updates this enumerated control register with
        // local IRQs disabled. Other counters retain their current bits.
        unsafe {
            let old = msr::rdmsr(self.msr);
            msr::wrmsr(self.msr, (old & !self.mask) | (bits & self.mask));
            old & self.mask
        }
    }
}

fn on_owner(cpu: CpuId, irq_guard: &DisabledLocalIrqGuard) -> bool {
    !irq::is_local_enabled() && irq_guard.current_cpu() == cpu
}

fn contains(mask: u32, index: u32) -> bool {
    index < u32::BITS && mask & (1 << index) != 0
}

/// Returns the base of an Intel PMU v6 counter's four-register block.
fn extended_base(slot: u32) -> u32 {
    0x1900 + 4 * slot
}

const AMD_LEGACY_CTL: u32 = 0xc001_0000;
const AMD_LEGACY_CTR: u32 = 0xc001_0004;
const FIXED_SLOT_BASE: u32 = 32;
const FIXED_CTRL_STRIDE: u32 = 4;
const FIXED_CTRL_MASK: u64 = 0xf;
const EVTSEL_ENABLE: u64 = 1 << 22;
