// SPDX-License-Identifier: MPL-2.0

use x86::{
    msr,
    vmx::vmcs::{control, guest},
};
use x86_64::{VirtAddr, instructions::tables::lgdt, structures::DescriptorTablePointer};

use super::{
    GuestContext, GuestExitInfo, VcpuArchState, VmxExitReason, exit,
    vmx::{VmxGuard, vmcs::CurrentVmcs},
};
use crate::{
    arch::{
        self,
        cpu::context::GsBase,
        trap::{gdt, syscall},
    },
    irq::DisabledLocalIrqGuard,
    prelude::*,
    vm::{GuestModeHooks, GuestPhysMemSpace},
};

/// An execution object that keeps VMX operation enabled.
pub(crate) struct ArchGuestMode {
    vmx_guard: VmxGuard,
}

impl ArchGuestMode {
    /// Creates a guest execution object without entering a guest.
    pub(crate) fn new() -> Result<Self> {
        Ok(Self {
            vmx_guard: VmxGuard::acquire_vmx()?,
        })
    }

    /// Attempts one guest entry and returns an exit that needs higher-level handling.
    ///
    /// Returns `None` for an internally handled exit, with local IRQs enabled.
    ///
    /// # Panics
    ///
    /// Local IRQs must be enabled.
    pub(crate) fn execute_once<H: GuestModeHooks + ?Sized>(
        &self,
        context: &mut GuestContext,
        guest_mem: &GuestPhysMemSpace,
        hooks: &H,
    ) -> Result<Option<GuestExitInfo>> {
        let (arch, vmcs) = context.arch_and_vmcs();

        let mut irq_guard = None;
        let current_vmcs = vmcs.load(&self.vmx_guard, &mut irq_guard)?;

        let rflags = arch.regs.rflags;
        let mut interruptibility = current_vmcs.read(guest::INTERRUPTIBILITY_STATE)?;
        if arch.clear_interrupt_block {
            interruptibility &= !3;
            unsafe { current_vmcs.write(guest::INTERRUPTIBILITY_STATE, interruptibility) }?;
            arch.clear_interrupt_block = false;
        }
        arch.is_interruptible = rflags & (1 << 9) != 0 && interruptibility & 3 == 0;

        hooks.pre_guest_run(arch, current_vmcs.irq_guard());
        let result = current_vmcs.run_guest(arch, guest_mem, &self.vmx_guard);
        hooks.post_guest_run(arch, current_vmcs.irq_guard());
        let exit = result?;

        // `ACK_INTERRUPT_ON_EXIT` is clear, so enabling IRQs delivers
        // pending host interrupts through the normal IRQ path.
        drop(current_vmcs);
        drop(irq_guard);

        match VmxExitReason::try_from(exit.exit_reason & 0xffff) {
            Ok(VmxExitReason::EXTERNAL_INTERRUPT | VmxExitReason::INTERRUPT_WINDOW) => Ok(None),
            _ => Ok(Some(exit)),
        }
    }
}

impl CurrentVmcs<'_> {
    /// Runs a guest and restores host state before returning, including on errors.
    fn run_guest(
        &self,
        arch: &mut VcpuArchState,
        guest_mem: &GuestPhysMemSpace,
        vmx_guard: &VmxGuard,
    ) -> Result<GuestExitInfo> {
        // SAFETY: The borrowed `guest_mem` ensures EPT isolation and frame lifetimes.
        unsafe { self.sync_controls(guest_mem.root_paddr(), arch.sregs.efer) }?;
        self.load_guest_context(arch, vmx_guard)?;
        self.prepare_events(arch)?;
        self.sync_host()?;

        let kernel_gs_base_restorer = KernelGsBaseRestorer::new(self.irq_guard());
        // SAFETY: `syscall_msrs_restorer` is always dropped below.
        let syscall_msrs_restorer = unsafe { arch.load_run_state(self.irq_guard()) }?;

        // SAFETY:
        // 1. The controls and host state have been installed in this current VMCS.
        // 2. `self` and `guest_mem` keep the VMCS and EPT resources alive.
        unsafe { self.run(&mut arch.regs) }?;
        let exit = exit::exit_info(self)?;

        arch.save_run_state(self.irq_guard());

        drop(syscall_msrs_restorer);
        drop(kernel_gs_base_restorer);

        if exit.exit_reason & (1 << 31) == 0 {
            arch.interruption_info = None;

            let is_exception = |interruption_info: u32| -> bool {
                interruption_info & (1 << 31) != 0 && ((interruption_info >> 8) & 0x7) == 3
            };
            let is_interrupt = |interruption_info: u32| -> bool {
                interruption_info & (1 << 31) != 0 && ((interruption_info >> 8) & 0x7) == 0
            };
            if is_exception(exit.idt_vectoring_info) {
                arch.interruption_info = Some((
                    exit.idt_vectoring_info & 0x8000_0fff,
                    exit.idt_vectoring_error_code,
                ));
            } else if is_interrupt(exit.idt_vectoring_info) {
                arch.interruption_info = Some((exit.idt_vectoring_info & 0x8000_00ff, 0));
            }
        }

        self.save_guest_context(arch)?;

        Ok(exit)
    }

    /// Prepares events and returns whether a new external interrupt is armed.
    fn prepare_events(&self, arch: &mut VcpuArchState) -> Result<()> {
        let timer_count = if arch.request_immediate_exit {
            0
        } else if let Some(deadline) = arch.timer_deadline {
            // SAFETY: `self` keeps VMX enabled, so `IA32_VMX_MISC` exists.
            let rate = unsafe { msr::rdmsr(msr::IA32_VMX_MISC) } & 0x1f;
            let cycles = deadline.tsc.wrapping_sub(arch::read_tsc()) as i64;
            let cycles = cycles.max(0) as u64;
            u32::try_from(cycles.div_ceil(1u64 << rate)).unwrap_or(u32::MAX)
        } else {
            u32::MAX
        };
        // SAFETY: This only bounds guest execution.
        unsafe { self.write(guest::VMX_PREEMPTION_TIMER_VALUE, timer_count as usize) }?;

        let mut primary = self.read(control::PRIMARY_PROCBASED_EXEC_CONTROLS)?;
        if arch.request_interrupt_window {
            primary |= control::PrimaryControls::INTERRUPT_WINDOW_EXITING.bits() as usize;
        } else {
            primary &= !(control::PrimaryControls::INTERRUPT_WINDOW_EXITING.bits() as usize);
        }
        // SAFETY: This only enables exits when the guest can accept an interrupt.
        unsafe { self.write(control::PRIMARY_PROCBASED_EXEC_CONTROLS, primary) }?;

        // SAFETY: This only provides details about the event to be injected into the guest.
        let (info, error_code) = arch.interruption_info.unwrap_or((0, 0));
        unsafe { self.write(control::VMENTRY_INTERRUPTION_INFO_FIELD, info as usize) }?;
        unsafe { self.write(control::VMENTRY_EXCEPTION_ERR_CODE, error_code as usize) }?;

        Ok(())
    }
}

struct KernelGsBaseRestorer<'a> {
    kernel_gs_base: GsBase,
    irq_guard: &'a DisabledLocalIrqGuard,
}

impl<'a> KernelGsBaseRestorer<'a> {
    fn new(irq_guard: &'a DisabledLocalIrqGuard) -> Self {
        let mut kernel_gs_base = GsBase::default();
        kernel_gs_base.save(irq_guard);
        Self {
            kernel_gs_base,
            irq_guard,
        }
    }
}

impl<'a> Drop for KernelGsBaseRestorer<'a> {
    fn drop(&mut self) {
        self.kernel_gs_base.load(self.irq_guard);
    }
}

pub(super) struct SyscallMsrsRestorer<'a> {
    irq_guard: &'a DisabledLocalIrqGuard,
}

impl<'a> SyscallMsrsRestorer<'a> {
    pub(super) fn new(irq_guard: &'a DisabledLocalIrqGuard) -> Self {
        Self { irq_guard }
    }
}

impl<'a> Drop for SyscallMsrsRestorer<'a> {
    fn drop(&mut self) {
        // VM exits set GDTR limits to 0xffff, so reload the host GDTR.
        let gdtr = DescriptorTablePointer {
            limit: gdt::gdt_limit(),
            base: VirtAddr::new(gdt::gdt_base(self.irq_guard) as u64),
        };
        // SAFETY: The GDT is valid to load because it is the correct one for the current CPU.
        unsafe { lgdt(&gdtr) };

        syscall::configure_msrs(self.irq_guard);
    }
}
