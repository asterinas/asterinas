// SPDX-License-Identifier: MPL-2.0

use core::arch::global_asm;
use core::mem::offset_of;

use crate::vm::GuestMode;
use super::guest_mode::ArchGuestMode;
use crate::arch::cpu::extension::{has_extensions, IsaExtensions};
use super::csr::{HstatusFlags, HenvcfgFlags, Hstatus, Vsie, Hedeleg, Hideleg, Henvcfg, Hgatp, Vsstatus, Vstvec, Vsscratch, Vsepc, Vscause, Vstval, Vsatp, Hvip};
use super::types::{VCPU_HEDELEG_DEFAULT, VCPU_HIDELEG_DEFAULT, InterruptCauses, HGATP_MODE_LEVEL_48, HGATP_MODE_SHIFT, HGATP_PPN};
use riscv::register::sstatus::{Sstatus, SPP, FS};

/// The guest-visible architectural state of a RISC-V vCPU.
///
/// Register values can be modified without affecting the host CPU. The caller
/// is responsible for initializing them for the guest's execution mode.
pub struct GuestContext {
    arch: VcpuArchState,
}

impl GuestContext {
    /// Creates a guest vCPU context from initialized register state.
    pub fn new(arch: VcpuArchState) -> Self {
        Self { arch }
    }

    /// Returns the guest's architectural state.
    pub fn arch(&self) -> &VcpuArchState {
        &self.arch
    }

    /// Returns a mutable reference to the guest's architectural state.
    pub fn arch_mut(&mut self) -> &mut VcpuArchState {
        &mut self.arch
    }
}

/// The register state of a RISC-V vCPU.
///
/// This struct contains registers used by both the host and guest.
///
/// They must be saved before entering the guest and restored after exiting the guest so that host
/// execution is not affected by the guest state and does not corrupt it.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VcpuArchState {
    /// Guest general-purpose registers.
    pub regs: VcpuRegs,
    /// Guest status registers.
    pub status: VcpuStatus,
}

/// The supplementary register state of a RISC-V vCPU.
///
/// This struct contains registers used only by the guest.
///
/// These registers must be set correctly when entering a guest run. Otherwise, the guest will
/// malfunction. However, these registers do not affect host execution, so the host can load or
/// restore them at any time.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VcpuSuppState {
    /// Guest control and status registers (CSRs).
    pub csrs: VcpuCsrs,
    /// Guest config registers.
    pub cfg: VcpuConfig,
}

/// Guest general-purpose registers.
#[expect(missing_docs)]
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VcpuRegs {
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

/// Guest status registers.
#[expect(missing_docs)]
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VcpuStatus {
    pub hstatus: usize,
    pub scounteren: usize,
    pub senvcfg: usize,
    pub sepc: usize,
    pub sstatus: usize,
}

impl VcpuStatus {
    /// Setup reset state of shadow SSTATUS and HSTATUS CSRs.
    pub fn reset(&mut self) {
        let mut sstatus = Sstatus::from_bits(0);
        sstatus.set_spp(SPP::Supervisor);
        sstatus.set_spie(true);
        self.sstatus = sstatus.bits();

        let mut hstatus = HstatusFlags::from_bits(self.hstatus).unwrap();
        hstatus |= HstatusFlags::VTW | HstatusFlags::SPVP | HstatusFlags::SPV;
        self.hstatus = hstatus.bits();
    }

    /// Enable floating-point extensions for the vCPU.
    pub fn reset_fp(&mut self) {
        let mut sstatus = Sstatus::from_bits(self.sstatus);

        if has_extensions(IsaExtensions::F) || has_extensions(IsaExtensions::D) {
            sstatus.set_fs(FS::Initial);
        } else {
            sstatus.set_fs(FS::Off);
        }

        self.sstatus = sstatus.bits();
    }
}

/// Guest control and status registers (CSRs).
#[expect(missing_docs)]
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VcpuCsrs {
    pub hvip: usize,
    pub vsstatus: usize,
    pub vsie: usize,
    pub vstvec: usize,
    pub vsscratch: usize,
    pub vsepc: usize,
    pub vscause: usize,
    pub vstval: usize,
    pub vsatp: usize,
}

impl VcpuCsrs {
    /// 1
    pub fn load(&self, guest_mode: &GuestMode) {
        // SAFETY: This call occurs before the execution of any guest operations and is invoked exactly once per `ioctl` call.
        // The subsequent switching of all registers is guaranteed to be handled automatically by the hardware.
        unsafe {
            Vsstatus::write(self.vsstatus, guest_mode.arch());
            Vsie::write(self.vsie, guest_mode.arch());
            Vstvec::write(self.vstvec, guest_mode.arch());
            Vsscratch::write(self.vsscratch, guest_mode.arch());
            Vsepc::write(self.vsepc, guest_mode.arch());
            Vscause::write(self.vscause, guest_mode.arch());
            Vstval::write(self.vstval, guest_mode.arch());
            Hvip::write(self.hvip, guest_mode.arch());
            Vsatp::write(self.vsatp, guest_mode.arch());
        }
    }

    /// 1
    pub fn put(&mut self, guest_mode: &GuestMode) {
        self.vsstatus = Vsstatus::read(guest_mode.arch());
        self.vsie=Vsie::read(guest_mode.arch());
        self.vstvec=Vstvec::read(guest_mode.arch());
        self.vsscratch=Vsscratch::read(guest_mode.arch());
        self.vsepc=Vsepc::read(guest_mode.arch());
        self.vscause=Vscause::read(guest_mode.arch());
        self.vstval=Vstval::read(guest_mode.arch());
        self.hvip=Hvip::read(guest_mode.arch());
        self.vsatp=Vsatp::read(guest_mode.arch());
    }
}

/// Guest config registers.
#[expect(missing_docs)]
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VcpuConfig {
    pub hedeleg: usize,
    pub henvcfg: usize,
    pub hideleg: usize,
    pub hstateen0: usize,
}

impl VcpuConfig {
    /// 1
    pub fn new() -> Self {
        Self {
            hedeleg: VCPU_HEDELEG_DEFAULT,
            henvcfg: 0,
            hideleg: VCPU_HIDELEG_DEFAULT,
            hstateen0: 0,
        }
    }

    /// Sets config regs to vCPU which has ran once.
    pub fn config_ran_once(&mut self) {
        let mut henvcfg = HenvcfgFlags::from_bits(self.henvcfg).unwrap();

        henvcfg |= HenvcfgFlags::STCE;
        henvcfg |= HenvcfgFlags::CBZE;
        henvcfg |= HenvcfgFlags::ADUE;
        henvcfg |= HenvcfgFlags::CBIE | HenvcfgFlags::CBCFE;

        self.henvcfg = henvcfg.bits();
    }

    /// 1
    pub fn load(&self, guest_mode: &GuestMode) {
        // SAFETY: The call occurs before any guest operations are executed,
        // and it is guaranteed to be invoked exactly once per `ioctl` call.
        unsafe {
            Hedeleg::write(self.hedeleg, guest_mode.arch());
            Hideleg::write(self.hideleg, guest_mode.arch());
            Henvcfg::write(self.henvcfg, guest_mode.arch());
        }
    }
}

macro_rules! kvm_arch_offset {
    (
        $(
            $name:ident => $($field:ident).+
        ),+ $(,)?
    ) => {
        global_asm!(
            concat!(
                $(
                    ".global ", stringify!($name), "\n",
                    ".set ",    stringify!($name), ", {", stringify!($name), "}\n",
                )+
            ),
            $(
                $name = const offset_of!(VcpuArchState, $($field).+),
            )+
        );
    };
}

// We might will continue to make changes to VcpuArchState; 
// using the definition below allows us to avoid the impact of these changes on overall correctness.
kvm_arch_offset! {
    VCPU_GUEST_RA       => regs.ra,
    VCPU_GUEST_SP       => regs.sp,
    VCPU_GUEST_GP       => regs.gp,
    VCPU_GUEST_TP       => regs.tp,
    VCPU_GUEST_T0       => regs.t0,
    VCPU_GUEST_T1       => regs.t1,
    VCPU_GUEST_T2       => regs.t2,
    VCPU_GUEST_S0       => regs.s0,
    VCPU_GUEST_S1       => regs.s1,
    VCPU_GUEST_A0       => regs.a0,
    VCPU_GUEST_A1       => regs.a1,
    VCPU_GUEST_A2       => regs.a2,
    VCPU_GUEST_A3       => regs.a3,
    VCPU_GUEST_A4       => regs.a4,
    VCPU_GUEST_A5       => regs.a5,
    VCPU_GUEST_A6       => regs.a6,
    VCPU_GUEST_A7       => regs.a7,
    VCPU_GUEST_S2       => regs.s2,
    VCPU_GUEST_S3       => regs.s3,
    VCPU_GUEST_S4       => regs.s4,
    VCPU_GUEST_S5       => regs.s5,
    VCPU_GUEST_S6       => regs.s6,
    VCPU_GUEST_S7       => regs.s7,
    VCPU_GUEST_S8       => regs.s8,
    VCPU_GUEST_S9       => regs.s9,
    VCPU_GUEST_S10      => regs.s10,
    VCPU_GUEST_S11      => regs.s11,
    VCPU_GUEST_T3       => regs.t3,
    VCPU_GUEST_T4       => regs.t4,
    VCPU_GUEST_T5       => regs.t5,
    VCPU_GUEST_T6       => regs.t6,
    VCPU_GUEST_HSTATUS     => status.hstatus,
    VCPU_GUEST_SCOUNTEREN  => status.scounteren,
    VCPU_GUEST_SENVCFG     => status.senvcfg,
    VCPU_GUEST_SEPC     => status.sepc,
    VCPU_GUEST_SSTATUS  => status.sstatus,
}

global_asm!(include_str!("switch.S"));
