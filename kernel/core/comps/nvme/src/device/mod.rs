// SPDX-License-Identifier: MPL-2.0

pub(crate) mod block_device;
mod namespace;
mod stat;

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
