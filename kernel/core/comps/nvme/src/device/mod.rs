// SPDX-License-Identifier: MPL-2.0

use ostd::error;

use self::controller::ControllerInitContext;
pub(crate) use self::controller::NvmeController;
use crate::transport::pci::transport::NvmePciTransport;

mod controller;
mod namespace;
mod stat;

/// Initializes a controller and registers it and its first namespace.
pub(crate) fn init(transport: NvmePciTransport) -> Result<(), NvmeDeviceError> {
    let mut init_ctx = ControllerInitContext::new(transport)?;
    let namespace = init_ctx.scan_namespaces();
    let (controller, index) = init_ctx.register()?;

    // Namespace discovery can fail independently of controller initialization.
    let namespace = match namespace {
        Ok(Some(namespace)) => namespace,
        Ok(None) => return Ok(()),
        Err(err) => {
            error!("cannot discover namespaces for nvme{}: {:?}", index, err);
            return Ok(());
        }
    };
    if let Err(err) = namespace::register(controller, index, namespace) {
        error!("cannot register namespaces for nvme{}: {:?}", index, err);
    }
    Ok(())
}

#[derive(Debug)]
pub(crate) enum NvmeDeviceError {
    BlockDeviceRegisterFailed,
    CommandFailed,
    ControllerDisableTimeout,
    ControllerEnableTimeout,
    ControllerRegisterFailed,
    InvalidControllerConfig,
    InvalidNamespaceConfig,
    MsixAllocationFailed,
    QueueAllocationFailed,
    SubmissionQueueFull,
    DmaAllocationFailed,
}
