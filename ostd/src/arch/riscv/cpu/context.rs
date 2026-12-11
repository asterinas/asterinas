// SPDX-License-Identifier: MPL-2.0

//! CPU execution context control.

use alloc::{boxed::Box, vec};
use core::{arch::global_asm, fmt::Debug};

use ostd_pod::{FromBytes, FromZeros, IntoBytes};
use riscv::{
    interrupt::supervisor::{Exception, Interrupt},
    register::scause::Trap,
};
use spin::Once;

use crate::{
    arch::{
        cpu::extension::{IsaExtensions, has_extensions},
        trap::{RawUserContext, SSTATUS_FS_MASK, SSTATUS_VS_MASK, TrapFrame, handle_irq},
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

    /// Returns whether the user program may have used the V extension.
    ///
    /// If not, the vector state of the program is still the initial one.
    pub fn has_used_vector(&self) -> bool {
        // The vector status is Off (0) or Initial (1) at first.
        // Vector instructions change it to Dirty (3), and nothing changes it back.
        const SSTATUS_VS_INITIAL: usize = 0b01 << 9;

        self.user_context.sstatus & SSTATUS_VS_MASK > SSTATUS_VS_INITIAL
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
/// The context is laid out as the floating-point area of the Linux signal frame
/// (`union __riscv_fp_state`),
/// followed by the signal-frame extensions and an END header.
/// So [`Self::as_bytes`] can be copied into a signal frame,
/// except that `datap` in the vector CSRs is not maintained by OSTD.
/// The caller must set it to the user-space address of the vector registers.
///
/// If the CPU supports the V extension, the vector state is the only extension:
///
/// | Offset             | Content                                       |
/// |--------------------|-----------------------------------------------|
/// | 0                  | F/D/Q registers                               |
/// | 516                | `reserved` (zero)                             |
/// | 520                | vector header (`RISCV_V_MAGIC`)               |
/// | 528                | vector CSRs (`struct __riscv_v_ext_state`)    |
/// | 576                | vector registers (`32 * vlenb` bytes)         |
/// | 576 + 32 * vlenb   | END header                                    |
///
/// Otherwise, the END header directly follows `reserved` at offset 520.
#[derive(Clone, Debug)]
pub struct FpuContext {
    /// The buffer of the context, which is 16-byte aligned.
    buf: Box<[Chunk]>,
    /// The size of the context in bytes.
    size: usize,
    kind: FpKind,
    has_vector: bool,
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
        let vlenb = vlenb();

        let size = Self::size_in_bytes();
        let buf = vec![Chunk::new_zeroed(); size.div_ceil(size_of::<Chunk>())].into_boxed_slice();
        let mut context = Self {
            buf,
            size,
            kind,
            has_vector: vlenb.is_some(),
        };

        // The buffer is zeroed,
        // so `reserved` is zero and the END header (which is also zero) is already in place.
        let (area, vector) = context.fp_and_vector_mut();
        if let (Some(vector), Some(vlenb)) = (vector, vlenb) {
            area.hdr = CtxHdr::vector(vlenb);
            vector.csrs.vlenb = vlenb;
        }

        context
    }

    /// Returns the size of an FPU context in bytes,
    /// i.e., the length of [`Self::as_bytes`].
    pub fn size_in_bytes() -> usize {
        size_of::<FpArea>() + vlenb().map_or(0, vector_ext_size)
    }

    /// Saves CPU's current FPU context to this instance.
    pub fn save(&mut self) {
        let _irq_guard = crate::irq::disable_local();

        let kind = self.kind;
        let (area, vector) = self.fp_and_vector_mut();
        // SAFETY:
        // 1. Local IRQs are disabled while `_irq_guard` is alive.
        // 2. The FPU extension is available, as was checked when constructing `self`.
        // 3. The V extension is available if `vector` is `Some`, as was checked when
        //    constructing `self`. In that case, `vector.regs` has `32 * vlenb` bytes, and
        //    the current hart has the same `vlenb` (see `init_vector_length`).
        unsafe {
            match kind {
                FpKind::F => save_fpu_context_f(area),
                FpKind::D => save_fpu_context_d(area),
                FpKind::Q => save_fpu_context_q(area),
                FpKind::None => {}
            }
            // TODO: Like Linux, skip saving the vector registers
            // unless `sstatus.VS` of the user context is Dirty.
            if let Some(vector) = vector {
                save_vector_context(vector.csrs, vector.regs.as_mut_ptr());
            }
        }
    }

    /// Loads CPU's FPU context from this instance.
    pub fn load(&self) {
        let _irq_guard = crate::irq::disable_local();

        let (area, vector) = self.fp_and_vector();
        // SAFETY:
        // 1. Local IRQs are disabled while `_irq_guard` is alive.
        // 2. The FPU extension is available, as was checked when constructing `self`.
        // 3. The V extension is available if `vector` is `Some`, as was checked when
        //    constructing `self`. In that case, `vector.regs` has `32 * vlenb` bytes, and
        //    the current hart has the same `vlenb` (see `init_vector_length`).
        unsafe {
            match self.kind {
                FpKind::F => load_fpu_context_f(area),
                FpKind::D => load_fpu_context_d(area),
                FpKind::Q => load_fpu_context_q(area),
                FpKind::None => {}
            }
            if let Some(vector) = vector {
                load_vector_context(vector.csrs, vector.regs.as_ptr());
            }
        }
    }

    /// Returns the FPU context as a byte slice.
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf.as_bytes()[..self.size]
    }

    /// Returns the FPU context as a mutable byte slice.
    pub fn as_bytes_mut(&mut self) -> &mut [u8] {
        &mut self.buf.as_mut_bytes()[..self.size]
    }

    /// Returns the FP area and,
    /// if the V extension is available, the vector state.
    fn fp_and_vector(&self) -> (&FpArea, Option<VectorState<'_>>) {
        let (area, rest) = FpArea::ref_from_prefix(self.as_bytes()).unwrap();
        if !self.has_vector {
            return (area, None);
        }
        let (csrs, rest) = VectorCsrs::ref_from_prefix(rest).unwrap();
        let regs = &rest[..rest.len() - size_of::<CtxHdr>()];
        (area, Some(VectorState { csrs, regs }))
    }

    /// Returns the FP area and,
    /// if the V extension is available, the vector state.
    pub fn fp_and_vector_mut(&mut self) -> (&mut FpArea, Option<VectorStateMut<'_>>) {
        let has_vector = self.has_vector;
        let (area, rest) = FpArea::mut_from_prefix(self.as_bytes_mut()).unwrap();
        if !has_vector {
            return (area, None);
        }
        let (csrs, rest) = VectorCsrs::mut_from_prefix(rest).unwrap();
        let regs_len = rest.len() - size_of::<CtxHdr>();
        let regs = &mut rest[..regs_len];
        (area, Some(VectorStateMut { csrs, regs }))
    }
}

impl Default for FpuContext {
    fn default() -> Self {
        Self::new()
    }
}

/// The vector state in an [`FpuContext`].
struct VectorState<'a> {
    csrs: &'a VectorCsrs,
    /// The vector registers, which have `32 * vlenb` bytes.
    regs: &'a [u8],
}

/// The mutable vector state in an [`FpuContext`].
pub struct VectorStateMut<'a> {
    /// The vector CSRs.
    pub csrs: &'a mut VectorCsrs,
    /// The vector registers, which have `32 * vlenb` bytes.
    pub regs: &'a mut [u8],
}

/// A 16-byte aligned chunk of the [`FpuContext`] buffer.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Pod)]
struct Chunk {
    bytes: [u8; 16],
}

/// The length of a vector register in bytes,
/// or `None` if the CPU does not support the V extension.
///
/// All harts have the same length, as checked by [`init_vector_length`].
static VLENB: Once<Option<usize>> = Once::new();

/// Detects the length of a vector register on the current hart.
///
/// The first call, which is on the BSP, records the length.
/// Each later call, which is on an AP, checks that the AP has the same length.
/// This is required because the buffer of an [`FpuContext`] is sized by the length,
/// while the context may be saved and loaded on any hart.
///
/// Like Linux, harts with different lengths are not supported.
/// Linux does not bring up such harts,
/// while here the boot fails with a panic.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/arch/riscv/kernel/smpboot.c#L215-L222>,
/// <https://elixir.bootlin.com/linux/v6.17/source/arch/riscv/kernel/vector.c#L32-L61>.
pub(in crate::arch) fn init_vector_length() {
    let vlenb = if has_extensions(IsaExtensions::V) {
        let _irq_guard = crate::irq::disable_local();
        // SAFETY: Local IRQs are disabled while `_irq_guard` is alive, and the V extension
        // is available.
        Some(unsafe { read_vlenb() })
    } else {
        None
    };

    let bsp_vlenb = *VLENB.call_once(|| vlenb);
    assert_eq!(
        vlenb, bsp_vlenb,
        "harts with different vector register lengths are not supported"
    );
}

/// Returns the length of a vector register in bytes,
/// or `None` if the CPU does not support the V extension.
fn vlenb() -> Option<usize> {
    *VLENB.get().unwrap()
}

/// Returns the size of the vector extension in the signal frame,
/// which is the `size` field of its header.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/arch/riscv/kernel/signal.c#L468-L469>.
const fn vector_ext_size(vlenb: usize) -> usize {
    const NR_VECTOR_REGS: usize = 32;

    size_of::<CtxHdr>() + size_of::<VectorCsrs>() + NR_VECTOR_REGS * vlenb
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
pub struct FpArea {
    /// The floating-point registers.
    pub regs: [u8; 516],
    /// Reserved for expansion. It must be zero.
    pub reserved: u32,
    /// The first extension header.
    pub hdr: CtxHdr,
}

const _: () = assert!(size_of::<FpArea>() == 528);
const _: () = assert!(core::mem::offset_of!(FpArea, reserved) == 516);
const _: () = assert!(core::mem::offset_of!(FpArea, hdr) == 520);

/// A signal-frame extension header.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/arch/riscv/include/uapi/asm/ptrace.h#L79-L82>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Pod)]
pub struct CtxHdr {
    /// The magic number that identifies the extension.
    pub magic: u32,
    /// The size of the extension in bytes, including this header.
    pub size: u32,
}

impl CtxHdr {
    /// The header that ends the extension list.
    ///
    /// Reference: <https://elixir.bootlin.com/linux/v6.17/source/arch/riscv/include/uapi/asm/sigcontext.h#L13-L16>.
    pub const END: Self = Self { magic: 0, size: 0 };

    /// The magic number of the vector extension.
    ///
    /// Reference: <https://elixir.bootlin.com/linux/v6.17/source/arch/riscv/include/uapi/asm/sigcontext.h#L12>.
    pub const RISCV_V_MAGIC: u32 = 0x53465457;

    /// Returns the header of the vector extension.
    const fn vector(vlenb: usize) -> Self {
        Self {
            magic: Self::RISCV_V_MAGIC,
            size: vector_ext_size(vlenb) as u32,
        }
    }
}

/// The vector CSRs, laid out as `struct __riscv_v_ext_state`.
///
/// The vector registers follow this structure in the signal frame.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/arch/riscv/include/uapi/asm/ptrace.h#L100-L112>.
#[expect(missing_docs)]
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub struct VectorCsrs {
    pub vstart: usize,
    pub vl: usize,
    pub vtype: usize,
    pub vcsr: usize,
    pub vlenb: usize,
    /// The user-space address of the vector registers in a signal frame.
    ///
    /// It is not used by OSTD.
    pub datap: usize,
}

const _: () = assert!(size_of::<VectorCsrs>() == 48);

global_asm!(
    include_str!("fpu.S"),
    SSTATUS_FS_MASK = const SSTATUS_FS_MASK,
    SSTATUS_VS_MASK = const SSTATUS_VS_MASK
);

// SAFETY:
// 1. The assembly routines correctly save and load the FPU and vector registers.
// 2. The FPU and vector registers do not affect the kernel's memory safety.
// 3. Since these functions temporarily enable FPU or vector instructions in the kernel,
//    they must only be called while local IRQs are disabled and when the CPU supports
//    the corresponding extension.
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

    /// Saves the current vector state.
    ///
    /// # Safety
    ///
    /// Local IRQs must be disabled,
    /// the CPU must support V extension,
    /// and `regs` must be valid for writing `32 * vlenb` bytes.
    unsafe fn save_vector_context(csrs: &mut VectorCsrs, regs: *mut u8);

    /// Restores the vector state.
    ///
    /// # Safety
    ///
    /// Local IRQs must be disabled,
    /// the CPU must support V extension,
    /// and `regs` must be valid for reading `32 * vlenb` bytes.
    unsafe fn load_vector_context(csrs: &VectorCsrs, regs: *const u8);

    /// Returns the length of a vector register in bytes.
    ///
    /// # Safety
    ///
    /// Local IRQs must be disabled and the CPU must support V extension.
    unsafe fn read_vlenb() -> usize;
}

#[cfg(ktest)]
mod tests {
    use super::*;
    use crate::prelude::*;

    #[ktest]
    fn fpu_context_has_linux_signal_frame_layout() {
        let context = FpuContext::new();
        let bytes = context.as_bytes();

        // `reserved` is zero.
        assert_eq!(&bytes[516..520], &[0; 4]);

        let Some(vlenb) = vlenb() else {
            assert_eq!(bytes.len(), 528);
            // The END header follows.
            assert_eq!(&bytes[520..528], &[0; 8]);
            return;
        };

        let ext_size = 8 + 48 + 32 * vlenb;
        assert_eq!(bytes.len(), 528 + ext_size);
        // The vector header follows.
        assert_eq!(&bytes[520..524], &0x53465457u32.to_ne_bytes());
        assert_eq!(&bytes[524..528], &(ext_size as u32).to_ne_bytes());
        // `vlenb` in the vector CSRs.
        assert_eq!(&bytes[560..568], &vlenb.to_ne_bytes());
        // The END header ends the context.
        assert_eq!(&bytes[bytes.len() - 8..], &[0; 8]);
    }

    #[ktest]
    fn fpu_context_save_keeps_headers() {
        let mut context = FpuContext::new();
        let expected = context.as_bytes()[516..528].to_vec();

        context.save();
        let bytes = context.as_bytes();
        assert_eq!(&bytes[516..528], expected.as_slice());
        assert_eq!(&bytes[bytes.len() - 8..], &[0; 8]);
    }

    /// Loads `src` to the CPU and saves the CPU state to a new context.
    fn load_and_save(src: &FpuContext) -> FpuContext {
        let _irq_guard = crate::irq::disable_local();

        let mut dst = FpuContext::new();
        src.load();
        dst.save();
        dst
    }

    #[ktest]
    fn vector_registers_roundtrip() {
        let Some(vlenb) = vlenb() else {
            return;
        };

        let mut src = FpuContext::new();
        let (_, vector) = src.fp_and_vector_mut();
        let VectorStateMut { csrs, regs } = vector.unwrap();
        // SEW = 32, LMUL = 1
        csrs.vtype = 0b010 << 3;
        csrs.vl = vlenb / 4 - 1;
        csrs.vcsr = 0b101;
        for (i, byte) in regs.iter_mut().enumerate() {
            *byte = (i * 7 + 3) as u8;
        }

        let dst = load_and_save(&src);
        assert_eq!(dst.as_bytes(), src.as_bytes());
    }

    /// The `vill` bit of `vtype`, which marks an illegal vector type.
    const VTYPE_VILL: usize = 1 << (usize::BITS - 1);

    #[ktest]
    fn vector_vill_and_vstart_roundtrip() {
        if vlenb().is_none() {
            return;
        }

        let mut src = FpuContext::new();
        let (_, vector) = src.fp_and_vector_mut();
        let csrs = vector.unwrap().csrs;
        csrs.vtype = VTYPE_VILL;
        csrs.vl = 0;
        csrs.vstart = 3;

        let dst = load_and_save(&src);
        let (_, vector) = dst.fp_and_vector();
        let csrs = vector.unwrap().csrs;
        assert_eq!(csrs.vtype, VTYPE_VILL);
        assert_eq!(csrs.vl, 0);
        assert_eq!(csrs.vstart, 3);
    }
}
