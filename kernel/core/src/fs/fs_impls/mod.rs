// SPDX-License-Identifier: MPL-2.0

//! Concrete file system implementations.
//!
//! This module contains all the specific file system implementations supported by the kernel.

pub(crate) mod cgroupfs;
pub(crate) mod configfs;
pub(crate) mod devpts;
pub mod devtmpfs;
pub(crate) mod erofs;
pub(crate) mod exfat;
pub(crate) mod ext4;
pub(crate) mod overlayfs;
pub(crate) mod procfs;
pub(crate) mod pseudofs;
pub(crate) mod ramfs;
pub(crate) mod securityfs;
pub(crate) mod sysfs;
pub(crate) mod tmpfs;
pub(crate) mod virtiofs;

pub(super) fn init() {
    sysfs::init();
    securityfs::init();
    procfs::init();
    cgroupfs::init();
    configfs::init();
    ramfs::init();
    tmpfs::init();
    devtmpfs::init();
    devpts::init();
    pseudofs::init();

    erofs::init();
    ext4::init();
    exfat::init();
    overlayfs::init();
    virtiofs::init();
}

pub(super) fn init_on_each_cpu() {
    procfs::init_on_each_cpu();
}

pub(super) fn init_in_first_kthread() {
    devtmpfs::init_in_first_kthread();
}
