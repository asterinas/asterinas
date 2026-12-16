// SPDX-License-Identifier: MPL-2.0

/// A flag indicating whether an interruption has occurred(from host).
pub(super) const CAUSE_IRQ_FLAG: usize = 0x1 << 63;
/// The irq mask of SIP.
pub(super) const IRQ_LOCAL_MASK: usize = 0x3FFF;

/// The shift from VSIP to HVIP.
pub(super) const VSIP_TO_HVIP_SHIFT: usize =
    InterruptCauses::VsSoft as usize - InterruptCauses::SSoft as usize;
/// A mask for VSIP that retains only the valid bits
pub(super) const VSIP_VALID_MASK: usize = (1 << InterruptCauses::SSoft as usize)
    | (1 << InterruptCauses::STimer as usize)
    | (1 << InterruptCauses::SExt as usize)
    | (1 << InterruptCauses::PmuOvf as usize);

/// Source of an interrupt that occurs while a guest is running.
pub(super) enum InterruptCauses {
    /// Supervisor software interrupt.
    SSoft = 1,
    /// Virtual Supervisor software interrupt.
    VsSoft = 2,
    /// Machine software interrupt.
    MSoft = 3,
    /// Supervisor timer interrupt.
    STimer = 5,
    /// Virtual Supervisor timer interrupt.
    VsTimer = 6,
    /// Machine timer interrupt.
    MTimer = 7,
    /// Supervisor external interrupt.
    SExt = 9,
    /// Virtual Supervisor external interrupt.
    VsExt = 10,
    /// Machine external interrupt.
    MExt = 11,
    /// Supervisor guest external interrupt.
    SGext = 12,
    /// Performance Monitoring Unit overflow.
    PmuOvf = 13,
}
