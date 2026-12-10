// SPDX-License-Identifier: MPL-2.0

//! CPU execution context control.

use alloc::boxed::Box;
use core::{arch::global_asm, fmt::Debug};

use ostd_pod::IntoBytes;
use riscv::{
    interrupt::supervisor::{Exception, Interrupt},
    register::scause::Trap,
};

use crate::{
    arch::{
        cpu::extension::{IsaExtensions, has_extensions},
        trap::{RawUserContext, SSTATUS_FS_MASK, TrapFrame, handle_irq},
    },
    cpu::PrivilegeLevel,
    user::{ReturnReason, UserContextApi, UserContextApiInternal, UserModeHooks},
};

/// Userspace CPU context, including general-purpose registers and exception information.
#[repr(C)]
#[derive(Clone, Debug, Default)]
pub struct UserContext {
    user_context: RawUserContext,
    exception: Option<CpuException>,
}

/// General registers.
#[expect(missing_docs)]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct GeneralRegs {
    pub zero: usize,
    pub ra: usize,
    pub sp: usize,
    pub gp: usize,
    pub tp: usize,
    pub t0: usize,
    pub t1: usize,
    pub t2: usize,
    pub s0: usize,
    pub s1: usize,
    pub a0: usize,
    pub a1: usize,
    pub a2: usize,
    pub a3: usize,
    pub a4: usize,
    pub a5: usize,
    pub a6: usize,
    pub a7: usize,
    pub s2: usize,
    pub s3: usize,
    pub s4: usize,
    pub s5: usize,
    pub s6: usize,
    pub s7: usize,
    pub s8: usize,
    pub s9: usize,
    pub s10: usize,
    pub s11: usize,
    pub t3: usize,
    pub t4: usize,
    pub t5: usize,
    pub t6: usize,
}

/// RISC-V CPU exceptions.
///
/// Every enum variant corresponds to one exception defined by the RISC-V
/// architecture. Variants that naturally carry an error code (in stval
/// register) expose it through their associated data fields.
#[derive(Clone, Copy, Debug)]
pub enum CpuException {
    /// Instruction address misalignment exception.
    InstructionMisaligned,
    /// Instruction access fault exception.
    InstructionFault,
    /// Illegal instruction exception.
    IllegalInstruction(FaultInstruction),
    /// Breakpoint exception.
    Breakpoint,
    /// Load address misalignment exception.
    LoadMisaligned(FaultAddress),
    /// Load access fault exception.
    LoadFault(FaultAddress),
    /// Store address misalignment exception.
    StoreMisaligned(FaultAddress),
    /// Store access fault exception.
    StoreFault(FaultAddress),
    /// Environment call from user mode.
    UserEnvCall,
    /// Environment call from supervisor mode.
    SupervisorEnvCall,
    /// Instruction page fault exception.
    InstructionPageFault(FaultAddress),
    /// Load page fault exception.
    LoadPageFault(FaultAddress),
    /// Store page fault exception.
    StorePageFault(FaultAddress),
    /// Unknown.
    Unknown,
}

impl CpuException {
    pub(in crate::arch) fn new(raw_exception: Exception, stval: usize) -> Self {
        use Exception::*;

        match raw_exception {
            InstructionMisaligned => Self::InstructionMisaligned,
            InstructionFault => Self::InstructionFault,
            IllegalInstruction => Self::IllegalInstruction({
                if stval & 0x3 == 0x3 {
                    FaultInstruction::Normal(stval as u32)
                } else {
                    FaultInstruction::Compressed(stval as u16)
                }
            }),
            Breakpoint => Self::Breakpoint,
            LoadMisaligned => Self::LoadMisaligned(stval),
            LoadFault => Self::LoadFault(stval),
            StoreMisaligned => Self::StoreMisaligned(stval),
            StoreFault => Self::StoreFault(stval),
            UserEnvCall => Self::UserEnvCall,
            SupervisorEnvCall => Self::SupervisorEnvCall,
            InstructionPageFault => Self::InstructionPageFault(stval),
            LoadPageFault => Self::LoadPageFault(stval),
            StorePageFault => Self::StorePageFault(stval),
        }
    }
}

/// Data address of data access exceptions.
pub type FaultAddress = usize;

/// Illegal instruction that caused exception.
#[derive(Clone, Copy, Debug)]
pub enum FaultInstruction {
    /// Normal 4-byte instruction.
    Normal(u32),
    /// Compressed 2-byte instruction. Used only when compressed (C) extension
    /// is enabled.
    Compressed(u16),
}

impl UserContext {
    // Methods shared across all architectures (i.e., general registers and exceptions).

    /// Returns a reference to the general registers.
    pub fn general_regs(&self) -> &GeneralRegs {
        &self.user_context.general
    }

    /// Returns a mutable reference to the general registers.
    pub fn general_regs_mut(&mut self) -> &mut GeneralRegs {
        &mut self.user_context.general
    }

    /// Takes the CPU exception out.
    pub fn take_exception(&mut self) -> Option<CpuException> {
        self.exception.take()
    }

    // Architecture-specific methods.

    /// Gets the value of the thread-local storage pointer.
    pub fn tls_pointer(&self) -> usize {
        self.tp()
    }

    /// Sets the value of the thread-local storage pointer.
    pub fn set_tls_pointer(&mut self, tls: usize) {
        self.set_tp(tls)
    }
}

impl UserContextApiInternal for UserContext {
    fn execute<T: UserModeHooks>(&mut self, hooks: &T) -> ReturnReason {
        loop {
            crate::task::scheduler::might_preempt();

            let irq_guard = crate::irq::disable_local();
            hooks.pre_user_run(&irq_guard);
            self.user_context.run(&irq_guard);

            let scause = riscv::register::scause::read();
            let Ok(cause) = Trap::<Interrupt, Exception>::try_from(scause.cause()) else {
                match scause.cause() {
                    Trap::Interrupt(i) => {
                        panic!(
                            "Cannot handle unknown interrupt: {:#x?}; trapframe: {:#x?}",
                            i,
                            self.as_trap_frame()
                        );
                    }
                    Trap::Exception(e) => {
                        crate::info!("Unknown CPU exception in user mode: {:#x?}", e);
                        self.exception = Some(CpuException::Unknown);
                        break ReturnReason::UserException;
                    }
                }
            };
            match cause {
                Trap::Interrupt(interrupt) => {
                    handle_irq(&self.as_trap_frame(), interrupt, PrivilegeLevel::User);
                    drop(irq_guard);
                }
                Trap::Exception(Exception::UserEnvCall) => {
                    drop(irq_guard);
                    self.user_context.sepc += 4;
                    break ReturnReason::UserSyscall;
                }
                Trap::Exception(raw_exception) => {
                    let stval = riscv::register::stval::read();
                    drop(irq_guard);
                    let exception = CpuException::new(raw_exception, stval);
                    self.exception = Some(exception);
                    break ReturnReason::UserException;
                }
            }

            if hooks.has_kernel_event() {
                break ReturnReason::KernelEvent;
            }
        }
    }

    fn as_trap_frame(&self) -> TrapFrame {
        TrapFrame {
            general: self.user_context.general,
            sstatus: self.user_context.sstatus,
            sepc: self.user_context.sepc,
        }
    }
}

impl UserContextApi for UserContext {
    fn instruction_pointer(&self) -> usize {
        self.user_context.sepc
    }

    fn set_instruction_pointer(&mut self, ip: usize) {
        self.user_context.sepc = ip;
    }

    fn stack_pointer(&self) -> usize {
        self.sp()
    }

    fn set_stack_pointer(&mut self, sp: usize) {
        self.set_sp(sp);
    }
}

macro_rules! cpu_context_impl_getter_setter {
    ( $( [ $field: ident, $setter_name: ident] ),*) => {
        impl UserContext {
            $(
                #[doc = concat!("Gets the value of ", stringify!($field))]
                #[inline(always)]
                pub fn $field(&self) -> usize {
                    self.user_context.general.$field
                }

                #[doc = concat!("Sets the value of ", stringify!($field))]
                #[inline(always)]
                pub fn $setter_name(&mut self, $field: usize) {
                    self.user_context.general.$field = $field;
                }
            )*
        }
    };
}

cpu_context_impl_getter_setter!(
    [ra, set_ra],
    [sp, set_sp],
    [gp, set_gp],
    [tp, set_tp],
    [t0, set_t0],
    [t1, set_t1],
    [t2, set_t2],
    [s0, set_s0],
    [s1, set_s1],
    [a0, set_a0],
    [a1, set_a1],
    [a2, set_a2],
    [a3, set_a3],
    [a4, set_a4],
    [a5, set_a5],
    [a6, set_a6],
    [a7, set_a7],
    [s2, set_s2],
    [s3, set_s3],
    [s4, set_s4],
    [s5, set_s5],
    [s6, set_s6],
    [s7, set_s7],
    [s8, set_s8],
    [s9, set_s9],
    [s10, set_s10],
    [s11, set_s11],
    [t3, set_t3],
    [t4, set_t4],
    [t5, set_t5],
    [t6, set_t6]
);

/// The FPU context of a user task.
///
/// The context is laid out as the floating-point area of the Linux signal frame,
/// i.e., `union __riscv_fp_state` followed by an END extension header. So
/// [`Self::as_bytes`] can be copied directly into a signal frame.
#[derive(Clone, Debug)]
pub struct FpuContext {
    area: Box<FpArea>,
    kind: FpKind,
}

/// The floating-point extension whose registers are saved in an [`FpuContext`].
#[derive(Clone, Copy, Debug)]
enum FpKind {
    /// F extension (32-bit floating point).
    F,
    /// D extension (64-bit floating point).
    D,
    /// Q extension (128-bit floating point).
    Q,
    /// No floating-point extension.
    None,
}

impl FpuContext {
    /// Creates a new FPU context.
    pub fn new() -> Self {
        let kind = if has_extensions(IsaExtensions::Q) {
            FpKind::Q
        } else if has_extensions(IsaExtensions::D) {
            FpKind::D
        } else if has_extensions(IsaExtensions::F) {
            FpKind::F
        } else {
            FpKind::None
        };
        Self {
            area: Box::new(FpArea::new()),
            kind,
        }
    }

    /// Saves CPU's current FPU context to this instance.
    pub fn save(&mut self) {
        let _irq_guard = crate::irq::disable_local();

        let area = self.area.as_mut();
        // SAFETY:
        // 1. Local IRQs are disabled while `_irq_guard` is alive.
        // 2. The FPU extension is available, as was checked when constructing `self`.
        unsafe {
            match self.kind {
                FpKind::F => save_fpu_context_f(area),
                FpKind::D => save_fpu_context_d(area),
                FpKind::Q => save_fpu_context_q(area),
                FpKind::None => {}
            }
        }
    }

    /// Loads CPU's FPU context from this instance.
    pub fn load(&self) {
        let _irq_guard = crate::irq::disable_local();

        let area = self.area.as_ref();
        // SAFETY:
        // 1. Local IRQs are disabled while `_irq_guard` is alive.
        // 2. The FPU extension is available, as was checked when constructing `self`.
        unsafe {
            match self.kind {
                FpKind::F => load_fpu_context_f(area),
                FpKind::D => load_fpu_context_d(area),
                FpKind::Q => load_fpu_context_q(area),
                FpKind::None => {}
            }
        }
    }

    /// Returns the FPU context as a byte slice.
    pub fn as_bytes(&self) -> &[u8] {
        self.area.as_bytes()
    }

    /// Returns the FPU context as a mutable byte slice.
    pub fn as_bytes_mut(&mut self) -> &mut [u8] {
        self.area.as_mut_bytes()
    }
}

impl Default for FpuContext {
    fn default() -> Self {
        Self::new()
    }
}

// TODO: The layouts below are for Linux compatibility and are Linux-specific.
// They should be defined outside of OSTD.

/// The floating-point area of the Linux signal frame.
///
/// The register state at the beginning of the area is laid out as
/// `__riscv_f_ext_state`, `__riscv_d_ext_state`, or `__riscv_q_ext_state`,
/// depending on the floating-point extension.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/arch/riscv/include/uapi/asm/ptrace.h#L84-L98>.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Pod)]
struct FpArea {
    regs: [u8; 516],
    /// Reserved for expansion. It must be zero.
    reserved: u32,
    /// The first extension header, which is always the END header for now.
    hdr: CtxHdr,
}

const _: () = assert!(size_of::<FpArea>() == 528);
const _: () = assert!(core::mem::offset_of!(FpArea, reserved) == 516);
const _: () = assert!(core::mem::offset_of!(FpArea, hdr) == 520);

impl FpArea {
    const fn new() -> Self {
        Self {
            regs: [0; _],
            reserved: 0,
            hdr: CtxHdr::END,
        }
    }
}

/// A signal-frame extension header.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/arch/riscv/include/uapi/asm/ptrace.h#L79-L82>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct CtxHdr {
    magic: u32,
    size: u32,
}

impl CtxHdr {
    /// The header that ends the extension list.
    ///
    /// Reference: <https://elixir.bootlin.com/linux/v6.17/source/arch/riscv/include/uapi/asm/sigcontext.h#L13-L16>.
    const END: Self = Self { magic: 0, size: 0 };
}

global_asm!(include_str!("fpu.S"), SSTATUS_FS_MASK = const SSTATUS_FS_MASK);

// SAFETY:
// 1. The assembly routines correctly save and load the FPU registers.
// 2. The FPU registers do not affect the kernel's memory safety.
// 3. Since these functions temporarily enable FPU instructions in the kernel, they must only be
//    called while local IRQs are disabled and when the CPU supports the corresponding FPU
//    extension.
unsafe extern "C" {
    /// Saves the current single-precision floating-point register state.
    ///
    /// # Safety
    ///
    /// Local IRQs must be disabled and the CPU must support F extension.
    unsafe fn save_fpu_context_f(area: &mut FpArea);

    /// Restores the single-precision floating-point register state.
    ///
    /// # Safety
    ///
    /// Local IRQs must be disabled and the CPU must support F extension.
    unsafe fn load_fpu_context_f(area: &FpArea);

    /// Saves the current double-precision floating-point register state.
    ///
    /// # Safety
    ///
    /// Local IRQs must be disabled and the CPU must support D extension.
    unsafe fn save_fpu_context_d(area: &mut FpArea);

    /// Restores the double-precision floating-point register state.
    ///
    /// # Safety
    ///
    /// Local IRQs must be disabled and the CPU must support D extension.
    unsafe fn load_fpu_context_d(area: &FpArea);

    /// Saves the current quad-precision floating-point register state.
    ///
    /// # Safety
    ///
    /// Local IRQs must be disabled and the CPU must support Q extension.
    unsafe fn save_fpu_context_q(area: &mut FpArea);

    /// Restores the quad-precision floating-point register state.
    ///
    /// # Safety
    ///
    /// Local IRQs must be disabled and the CPU must support Q extension.
    unsafe fn load_fpu_context_q(area: &FpArea);
}

#[cfg(ktest)]
mod tests {
    use super::*;
    use crate::prelude::*;

    #[ktest]
    fn fpu_context_has_linux_fp_area_layout() {
        let context = FpuContext::new();
        let bytes = context.as_bytes();

        assert_eq!(bytes.len(), 528);
        // `reserved` is zero.
        assert_eq!(&bytes[516..520], &[0; 4]);
        // The END header follows.
        assert_eq!(&bytes[520..528], &[0; 8]);
    }

    #[ktest]
    fn fpu_context_save_keeps_trailer() {
        let mut context = FpuContext::new();
        context.save();
        let bytes = context.as_bytes();

        assert_eq!(&bytes[516..528], &[0; 12]);
    }
}
