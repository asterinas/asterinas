// SPDX-License-Identifier: MPL-2.0

use self::controller::ControllerInitContext;
pub(crate) use self::controller::NvmeController;
use crate::transport::pci::transport::NvmePciTransport;

mod controller;
mod namespace;
mod stat;

/// Initializes a controller and registers its first namespace.
pub(crate) fn init(transport: NvmePciTransport) -> Result<(), NvmeDeviceError> {
    let mut init_ctx = ControllerInitContext::new(transport)?;
    let namespace = init_ctx
        .scan_namespaces()?
        .ok_or(NvmeDeviceError::NoNamespace)?;
    let (controller, index) = init_ctx.finish()?;

    namespace::register(controller, index, namespace)
}

#[derive(Debug)]
pub(crate) enum NvmeDeviceError {
    BlockDeviceRegisterFailed,
    CommandFailed,
    ControllerEnableTimeout,
    InvalidControllerConfig,
    InvalidNamespaceConfig,
    MsixAllocationFailed,
    NoNamespace,
    QueueAllocationFailed,
    SubmissionQueueFull,
    DmaAllocationFailed,
}
