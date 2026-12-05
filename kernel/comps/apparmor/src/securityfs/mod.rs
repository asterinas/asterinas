// SPDX-License-Identifier: MPL-2.0

//! AppArmor policy-management interface in securityfs.
//!
//! Static control and feature files (`.load`, `.remove`, `profiles`, and
//! `features/policy/versions/v5`) are paired with the dynamic `policy/` subtree.
//! Because control files mirror Linux's `0666` mode, policy reads and writes
//! explicitly require `CAP_MAC_ADMIN` in the initial user namespace on every
//! operation rather than relying on DAC permissions alone.

use alloc::vec::Vec;

use aster_core::{
    prelude::*,
    process::{UserNamespace, credentials::capabilities::CapSet, posix_thread::AsPosixThread},
    security::{
        lsm::hooks::{self as lsm_hooks, CapableContext},
        securityfs::{SecurityFsDirectory, SecurityFsFile},
    },
};
use aster_util::printer::VmPrinter;
use ostd::{
    mm::{FallibleVmRead, VmReader, VmWriter},
    task::Task,
};

use crate::policy;

mod policy_tree;

static FILES: [SecurityFsFile; 3] = [
    SecurityFsFile::write_control(".load", write_load),
    SecurityFsFile::write_control(".remove", write_remove),
    SecurityFsFile::read_only("profiles", read_profiles),
];
// Advertise ABI v5 support under `features/policy/versions/v5` so userspace
// tools such as `apparmor_parser` can negotiate the kernel's policy format.
static VERSION_FILES: [SecurityFsFile; 1] = [SecurityFsFile::read_only("v5", read_v5_support)];
static VERSION_DIRECTORIES: [SecurityFsDirectory; 1] =
    [SecurityFsDirectory::new("versions", &VERSION_FILES, &[])];
static POLICY_DIRECTORIES: [SecurityFsDirectory; 1] = [SecurityFsDirectory::new(
    "policy",
    &[],
    &VERSION_DIRECTORIES,
)];
static FEATURE_DIRECTORIES: [SecurityFsDirectory; 1] = [SecurityFsDirectory::new(
    "features",
    &[],
    &POLICY_DIRECTORIES,
)];
static APPARMOR_DIRECTORY: SecurityFsDirectory =
    SecurityFsDirectory::new("apparmor", &FILES, &FEATURE_DIRECTORIES);

pub(super) fn register() -> Result<()> {
    aster_core::security::securityfs::register_hierarchy(
        &APPARMOR_DIRECTORY,
        &[policy_tree::PolicyDir::new()],
    )
}

fn read_v5_support(offset: usize, writer: &mut VmWriter) -> Result<usize> {
    let mut printer = VmPrinter::new_skip(writer, offset);
    printer.write_fmt(format_args!("yes\n"))?;
    Ok(printer.bytes_written())
}

fn write_load(offset: usize, reader: &mut VmReader) -> Result<usize> {
    let blob = read_policy_input(offset, reader, policy::MAX_POLICY_BLOB_SIZE)?;
    let len = blob.len();
    policy::POLICY_STORE.load(blob)?;
    Ok(len)
}

fn write_remove(offset: usize, reader: &mut VmReader) -> Result<usize> {
    let name = read_policy_input(offset, reader, policy::MAX_PROFILE_NAME_LEN + 1)?;
    policy::POLICY_STORE.remove(&name)?;
    Ok(name.len())
}

fn read_profiles(offset: usize, writer: &mut VmWriter) -> Result<usize> {
    check_policy_admin()?;
    // Each read uses one snapshot; an open file does not pin the profile list.
    let snapshot = policy::POLICY_STORE.snapshot();
    let mut printer = VmPrinter::new_skip(writer, offset);

    if let Some(snapshot) = snapshot {
        for profile in snapshot.profiles() {
            printer.write_fmt(format_args!(
                "{} ({})\n",
                profile.name(),
                profile.mode().as_str()
            ))?;
        }
    }

    Ok(printer.bytes_written())
}

fn read_policy_input(offset: usize, reader: &mut VmReader, max_len: usize) -> Result<Vec<u8>> {
    check_policy_admin()?;
    // Each write to `.load` or `.remove` is a complete transaction at offset 0.
    // Sequential writes keep offset 0 via `should_advance_write_offset() == false`,
    // whereas explicit `lseek` or `pwrite` to a non-zero offset is rejected.
    if offset != 0 {
        return Err(errno!(ESPIPE));
    }

    let len = reader.remain();
    if len == 0 {
        return Err(errno!(EINVAL));
    }
    if len > max_len {
        return Err(errno!(E2BIG));
    }

    let mut blob = Vec::new();
    blob.try_reserve_exact(len).map_err(|_| errno!(ENOMEM))?;
    blob.resize(len, 0);
    let copied = reader
        .read_fallible(&mut VmWriter::from(blob.as_mut_slice()))
        .map_err(|_| errno!(EFAULT))?;
    if copied != len {
        return Err(errno!(EFAULT));
    }

    Ok(blob)
}

/// Checks whether the current task holds `CAP_MAC_ADMIN` in the initial user namespace.
///
/// Checking against the initial user namespace matches Linux AppArmor's policy
/// management boundary so unprivileged user-namespace roots cannot alter host policy.
fn check_policy_admin() -> Result<()> {
    let task = Task::current().ok_or_else(|| errno!(EACCES))?;
    let posix_thread = task.as_posix_thread().ok_or_else(|| errno!(EACCES))?;

    lsm_hooks::on_capable(CapableContext::new(
        UserNamespace::get_init_singleton().as_ref(),
        posix_thread,
        CapSet::MAC_ADMIN,
    ))
    .map_err(|_| errno!(EACCES))
}
