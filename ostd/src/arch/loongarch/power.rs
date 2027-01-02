// SPDX-License-Identifier: MPL-2.0

//! Power management.

use fdt::{Fdt, node::FdtNode};
use int_to_c_enum::TryFromInt;
use spin::Once;

pub(in crate::arch) use self::init::InitPower;
use crate::{
    io::IoMem,
    mm::{HasPaddr, HasSize, VmIoOnce},
    power::ExitCode,
};

static POWEROFF: Once<PowerAction> = Once::new();
static RESTART: Once<PowerAction> = Once::new();

/// Attempts to power off the system using an architecture-specific mechanism.
///
/// On LoongArch, this function attempts to power off the system if a supported `syscon-poweroff`
/// device tree node exists. Otherwise, it does nothing and returns.
pub fn try_poweroff(_code: ExitCode) {
    // If possible, keep this method panic-free because it may be called by the panic handler.
    if let Some(action) = POWEROFF.get() {
        action.trigger();
    }
}

/// Attempts to restart the system using an architecture-specific mechanism.
///
/// On LoongArch, this function attempts to restart the system if a supported `syscon-reboot` device
/// tree node exists. Otherwise, it does nothing and returns.
pub fn try_restart(_code: ExitCode) {
    // If possible, keep this method panic-free because it may be called by the panic handler.
    if let Some(action) = RESTART.get() {
        action.trigger();
    }
}

fn is_available(node: &FdtNode) -> bool {
    match node.property("status") {
        None => true,
        Some(status) => matches!(status.as_str(), Some("okay" | "ok")),
    }
}

/// The width of a syscon register, in bytes.
#[repr(usize)]
#[derive(Clone, Copy, TryFromInt)]
enum IoWidth {
    Byte = 1,
    Half = 2,
    Word = 4,
}

struct PowerAction {
    register: IoMem,
    io_width: IoWidth,
    value: u32,
    mask: u32,
}

impl PowerAction {
    fn parse(
        device_tree: &Fdt,
        node: FdtNode,
        parent: FdtNode,
        shared: Option<&Self>,
    ) -> Option<Self> {
        // References: <https://www.kernel.org/doc/Documentation/devicetree/bindings/power/reset/syscon-poweroff.yaml>
        // <https://www.kernel.org/doc/Documentation/devicetree/bindings/power/reset/syscon-reboot.yaml>
        let syscon = match node.property("regmap") {
            Some(phandle) => device_tree.find_phandle(phandle.as_usize()?.try_into().ok()?)?,
            None => parent,
        };
        if !is_available(&syscon) || !syscon.compatible()?.all().any(|c| c == "syscon") {
            return None;
        }

        let io_width = match syscon.property("reg-io-width") {
            Some(width) => IoWidth::try_from(width.as_usize()?).ok()?,
            None => IoWidth::Word,
        };
        let io_width_bytes = io_width as usize;

        let (value, mask): (u32, u32) = match (node.property("value"), node.property("mask")) {
            (Some(value), mask) => (
                value.as_usize()?.try_into().ok()?,
                match mask {
                    Some(mask) => mask.as_usize()?.try_into().ok()?,
                    None => u32::MAX,
                },
            ),
            // The legacy mask-only binding uses the mask as a full-register value.
            (None, Some(mask)) => (mask.as_usize()?.try_into().ok()?, u32::MAX),
            _ => return None,
        };
        let register_mask = u32::MAX >> (8 * (4 - io_width_bytes));
        if value & !register_mask != 0 {
            return None;
        }

        let (value, mask) = if syscon.property("big-endian").is_some() {
            match io_width {
                IoWidth::Half => (
                    (value as u16).swap_bytes() as u32,
                    (mask as u16).swap_bytes() as u32,
                ),
                IoWidth::Word => (value.swap_bytes(), mask.swap_bytes()),
                IoWidth::Byte => (value, mask),
            }
        } else {
            (value, mask)
        };

        let reg = syscon.reg()?.next()?;
        let offset = node.property("offset")?.as_usize()?;
        if !offset.is_multiple_of(io_width_bytes)
            || offset.checked_add(io_width_bytes)? > reg.size?
        {
            return None;
        }
        let start = (reg.starting_address as usize).checked_add(offset)?;
        let end = start.checked_add(io_width_bytes)?;
        if !start.is_multiple_of(io_width_bytes) {
            return None;
        }

        let register = match shared {
            Some(action)
                if action.register.paddr() == start && action.register.size() == io_width_bytes =>
            {
                action.register.clone()
            }
            _ => IoMem::acquire(start..end).ok()?,
        };

        Some(Self {
            register,
            io_width,
            value,
            mask,
        })
    }

    fn trigger(&self) {
        let io_width = self.io_width as usize;
        let register_mask = u32::MAX >> (8 * (4 - io_width));
        // A full-register write does not require reading a potentially write-only register.
        let old_value = if self.mask & register_mask == register_mask {
            0
        } else {
            match self.io_width {
                IoWidth::Byte => self.register.read_once::<u8>(0).unwrap() as u32,
                IoWidth::Half => self.register.read_once::<u16>(0).unwrap() as u32,
                IoWidth::Word => self.register.read_once::<u32>(0).unwrap(),
            }
        };
        let value = (old_value & !self.mask) | (self.value & self.mask);

        match self.io_width {
            IoWidth::Byte => self.register.write_once(0, &(value as u8)).unwrap(),
            IoWidth::Half => self.register.write_once(0, &(value as u16)).unwrap(),
            IoWidth::Word => self.register.write_once(0, &value).unwrap(),
        }
    }
}

mod init {
    use fdt::Fdt;

    use super::{POWEROFF, PowerAction, RESTART, is_available};
    use crate::{
        arch::boot,
        boot::EARLY_BOOT_INFO_READY,
        bootstrap::{BootstrapStep, Condition},
        cpu::{CPU_FEATURES_ENABLED, local::CPU_LOCAL_READY},
        io::IO_ALLOCATORS_READY,
        mm::{heap::HEAP_READY, kspace::KERNEL_PAGE_TABLE_ACTIVE},
        power::POWER_READY,
    };

    /// A step that initializes power management according to the device tree.
    pub(in crate::arch) struct InitPower;

    // SAFETY: `run_once` acquires I/O memory, which is never released.
    unsafe impl BootstrapStep for InitPower {
        type Output = ();

        const NAME: &'static str = "arch::power::InitPower";
        const REQUIRED_CONDS: &'static [Condition] = &[
            EARLY_BOOT_INFO_READY,
            CPU_FEATURES_ENABLED,
            CPU_LOCAL_READY,
            HEAP_READY,
            KERNEL_PAGE_TABLE_ACTIVE,
            IO_ALLOCATORS_READY,
        ];
        const WILL_ADD_CONDS: &'static [Condition] = &[POWER_READY];

        unsafe fn run_once(self) {
            let device_tree = boot::DEVICE_TREE.get().unwrap();

            let poweroff = find_action(device_tree, "syscon-poweroff", None);
            let restart = find_action(device_tree, "syscon-reboot", poweroff.as_ref());

            if let Some(action) = poweroff {
                POWEROFF.call_once(|| action);
            }
            if let Some(action) = restart {
                RESTART.call_once(|| action);
            }
        }
    }

    fn find_action(
        device_tree: &Fdt,
        compatible: &str,
        shared: Option<&PowerAction>,
    ) -> Option<PowerAction> {
        device_tree
            .all_nodes()
            .filter(is_available)
            .find_map(|parent| {
                parent
                    .children()
                    .filter(is_available)
                    .filter(|node| {
                        node.compatible()
                            .is_some_and(|c| c.all().any(|c| c == compatible))
                    })
                    .find_map(|node| PowerAction::parse(device_tree, node, parent, shared))
            })
    }
}
