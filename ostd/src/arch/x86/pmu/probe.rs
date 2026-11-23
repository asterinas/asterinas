// SPDX-License-Identifier: MPL-2.0

//! Discovers the local PMU register layout and counter capabilities from CPUID.

use x86::msr;

use super::{CounterLayout, FIXED_CTRL_STRIDE, FIXED_SLOT_BASE, Pmu};
use crate::{
    arch::{cpu::cpuid, irq},
    cpu::{CpuId, PinCurrentCpu},
    irq::DisabledLocalIrqGuard,
};

impl Pmu {
    /// Discovers this logical CPU's PMU without accessing its registers.
    ///
    /// Call with local interrupts disabled. Returns `None` for TDX guests,
    /// unsupported layouts or CPUs with no usable counters.
    pub fn probe(irq_guard: &DisabledLocalIrqGuard) -> Option<Self> {
        crate::if_tdx_enabled!({
            return None;
        });
        if irq::is_local_enabled() {
            return None;
        }
        let cpu = irq_guard.current_cpu();
        let base = cpuid::cpuid(0, 0)?;
        let vendor = [
            base.ebx.to_le_bytes(),
            base.edx.to_le_bytes(),
            base.ecx.to_le_bytes(),
        ];
        match vendor.as_flattened() {
            b"GenuineIntel" if base.eax >= 0xa => Self::intel(cpu, base.eax),
            b"AuthenticAMD" if base.eax >= 1 => Self::amd(cpu),
            _ => None,
        }
    }

    /// Discovers Intel architectural PMU versions 1 through 6.
    ///
    /// Leaf 23H enumerates the counters available on the current logical CPU.
    /// See Intel SDM volume 3B, sections 22.2, 22.10 and 22.11.
    ///
    /// Reference: <https://cdrdv2-public.intel.com/874250/253669-090-sdm-vol-3b.pdf>
    fn intel(cpu: CpuId, max_leaf: u32) -> Option<Self> {
        let info = cpuid::cpuid(0xa, 0)?;
        let version = info.eax as u8;
        if !(1..=6).contains(&version) {
            return None;
        }

        let subleaves = if version == 6
            && max_leaf >= 0x23
            && cpuid::cpuid(7, 0).is_some_and(|leaf| leaf.eax >= 1)
            && cpuid::cpuid(7, 1)?.eax & ARCH_PERFMON_EXT != 0
        {
            cpuid::cpuid(0x23, 0)?.eax
        } else {
            0
        };
        let subleaf_fn = |n: u32| {
            (subleaves & (1 << n) != 0)
                .then(|| cpuid::cpuid(0x23, n))
                .flatten()
        };

        let (layout, programmable, fixed) = if let Some(slots) = subleaf_fn(1) {
            (CounterLayout::IntelExtended, slots.eax, slots.ebx)
        } else {
            let count = (info.eax >> 8) & 0xff;
            if count > u32::BITS {
                return None;
            }
            let fixed = match version {
                1 => 0,
                2..=4 => low_mask(info.edx & 0x1f),
                _ => low_mask(info.edx & 0x1f) | info.ecx,
            };
            // The legacy event selectors occupy MSRs 186H through 18FH.
            let programmable = low_mask(count.min(LEGACY_GP_COUNTERS));
            (CounterLayout::IntelLegacy, programmable, fixed)
        };
        if fixed & !low_mask(u64::BITS / FIXED_CTRL_STRIDE) != 0 || (fixed | programmable) == 0 {
            return None;
        }

        // Leaf 0AH marks unavailable events, whereas leaf 23H marks available ones.
        let intel_events =
            subleaf_fn(3).map_or_else(|| !info.ebx & low_mask(info.eax >> 24), |events| events.eax);
        let reload = subleaf_fn(2).map_or(0, |r| slot_mask(r.eax, r.ebx));
        let pebs = subleaf_fn(5).map_or(0, |r| slot_mask(r.eax, r.ecx));
        Some(Self {
            cpu,
            layout,
            programmable,
            programmable_width: counter_width(programmable, (info.eax >> 16) as u8)?,
            fixed,
            fixed_width: counter_width(fixed, ((info.edx >> 5) & 0xff) as u8)?,
            intel_events,
            global_msr: (version >= 2).then_some(msr::IA32_PERF_GLOBAL_CTRL),
            reload,
            pebs,
        })
    }

    /// Discovers the core counter layout on supported AMD Zen families.
    ///
    /// PerfMonV2 reports the number of counters and adds global control.
    /// See AMD64 Architecture Programmer's Manual volume 2, section 13.2.
    ///
    /// Reference: <https://www.amd.com/content/dam/amd/en/documents/processor-tech-docs/programmer-references/24593.pdf>
    fn amd(cpu: CpuId) -> Option<Self> {
        let signature = cpuid::cpuid(1, 0)?.eax;
        let base = (signature >> 8) & 0xf;
        let family = base + ((signature >> 20) & 0xff);
        if base != 0xf || !matches!(family, 0x17 | 0x19 | 0x1a) {
            return None;
        }
        let max = cpuid::cpuid(0x8000_0000, 0)?.eax;
        if max < 0x8000_0001 {
            return None;
        }
        let (layout, count, global_msr) = if max >= 0x8000_0022
            && let Some(info) = cpuid::cpuid(0x8000_0022, 0)
            && info.eax & 1 != 0
        {
            let count = info.ebx & 0xf;
            if count == 0 {
                return None;
            }
            (CounterLayout::AmdCore, count, Some(AMD_GLOBAL_CTRL))
        } else if cpuid::cpuid(0x8000_0001, 0)?.ecx & EXTENDED_CORE != 0 {
            (CounterLayout::AmdCore, 6, None)
        } else {
            (CounterLayout::AmdLegacy, 4, None)
        };
        Some(Self {
            cpu,
            layout,
            programmable: low_mask(count),
            programmable_width: AMD_COUNTER_WIDTH,
            fixed: 0,
            fixed_width: 0,
            intel_events: 0,
            global_msr,
            reload: 0,
            pebs: 0,
        })
    }
}

fn counter_width(mask: u32, width: u8) -> Option<u8> {
    if mask == 0 {
        Some(0)
    } else {
        (1..=64).contains(&width).then_some(width)
    }
}

/// Uses the global control bit numbering for both types of Intel counters.
fn slot_mask(programmable: u32, fixed: u32) -> u64 {
    u64::from(programmable) | (u64::from(fixed) << FIXED_SLOT_BASE)
}

fn low_mask(count: u32) -> u32 {
    if count >= u32::BITS {
        u32::MAX
    } else {
        (1 << count) - 1
    }
}

const ARCH_PERFMON_EXT: u32 = 1 << 8;
const LEGACY_GP_COUNTERS: u32 = 10;
const EXTENDED_CORE: u32 = 1 << 23;
const AMD_GLOBAL_CTRL: u32 = 0xc000_0301;
const AMD_COUNTER_WIDTH: u8 = 48;
