// SPDX-License-Identifier: MPL-2.0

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
