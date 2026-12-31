// SPDX-License-Identifier: MPL-2.0

//! Probe the fixed x86-64 TIS register window and bring up the TPM.

use ostd::mm::Paddr;
use tpm_core::{ChipLink, TPM_HEADER_SIZE, Tis, Xfer, bring_up, cmd::SU_CLEAR};

use crate::{device::TpmDevice, mmio::TisMmio};

const TPM_TIS_BASE: Paddr = 0xFED4_0000;
const TPM_TIS_SIZE: usize = 0x5000;

#[derive(Debug)]
pub(super) enum ProbeError {
    Mmio,
    Boot,
    Commands,
}

pub(super) fn probe() -> Result<TpmDevice, ProbeError> {
    let mmio = TisMmio::acquire(TPM_TIS_BASE..TPM_TIS_BASE + TPM_TIS_SIZE)
        .map_err(|_| ProbeError::Mmio)?;
    let transport = Xfer::new(Tis::new(mmio, 0));
    let (transport, limits) = bring_up(transport, SU_CLEAR, true).map_err(|_| ProbeError::Boot)?;
    if limits.max_response < TPM_HEADER_SIZE as u32 {
        return Err(ProbeError::Boot);
    }

    TpmDevice::new(ChipLink::new(transport), limits).map_err(|_| ProbeError::Commands)
}
