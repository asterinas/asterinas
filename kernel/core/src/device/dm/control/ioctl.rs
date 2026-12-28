// SPDX-License-Identifier: MPL-2.0

//! Device Mapper ioctl ABI and parameter handling for control commands.

use ostd::mm::VmIo;

use crate::{context::current_userspace, prelude::*};

/// The ioctl magic that identifies Device Mapper commands.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.6/source/include/uapi/linux/dm-ioctl.h>.
pub(super) const DM_IOCTL_MAGIC: u8 = 0xfd;

/// The command number of `DM_VERSION`.
pub(super) const DM_VERSION_CMD: u8 = 0;

/// The command number of `DM_DEV_CREATE`.
pub(super) const DM_DEV_CREATE_CMD: u8 = 3;

/// The Device Mapper interface version implemented by this kernel.
pub(super) const DM_VERSION: [u32; 3] = [4, 48, 0];

// Field offsets and lengths of Linux `struct dm_ioctl`.
//
// Reference: <https://elixir.bootlin.com/linux/v6.6/source/include/uapi/linux/dm-ioctl.h>.
pub(super) const OFF_DATA_SIZE: usize = 12;
pub(super) const OFF_TARGET_COUNT: usize = 20;
pub(super) const OFF_OPEN_COUNT: usize = 24;
pub(super) const OFF_FLAGS: usize = 28;
pub(super) const OFF_EVENT_NR: usize = 32;
pub(super) const OFF_DEV: usize = 40;
pub(super) const OFF_NAME: usize = 48;
pub(super) const NAME_LEN: usize = 128;
pub(super) const OFF_UUID: usize = 176;
pub(super) const UUID_LEN: usize = 129;

/// The size of the fixed `struct dm_ioctl` prefix, up to its `data` field.
pub(super) const FIXED_PREFIX_SIZE: usize = OFF_UUID + UUID_LEN;

/// The maximum accepted `data_size`.
pub(super) const MAX_IOCTL_SIZE: u32 = 1024 * 1024 * 1024;

// Header flags. CREATE clears the table/suspend state flags in its response
// header, matching Linux `__dev_status`; `PERSISTENT_DEV_FLAG` requests a minor.
pub(super) const READONLY_FLAG: u32 = 1 << 0;
pub(super) const SUSPEND_FLAG: u32 = 1 << 1;
pub(super) const PERSISTENT_DEV_FLAG: u32 = 1 << 3;
pub(super) const ACTIVE_PRESENT_FLAG: u32 = 1 << 5;
pub(super) const INACTIVE_PRESENT_FLAG: u32 = 1 << 6;
pub(super) const BUFFER_FULL_FLAG: u32 = 1 << 8;
pub(super) const UEVENT_GENERATED_FLAG: u32 = 1 << 13;
pub(super) const SECURE_DATA_FLAG: u32 = 1 << 15;
pub(super) const DATA_OUT_FLAG: u32 = 1 << 16;
pub(super) const INTERNAL_SUSPEND_FLAG: u32 = 1 << 18;

/// Returns whether a client version is compatible with this kernel.
///
/// The major version must match and the minor version must not exceed the
/// kernel's; the patch level is not checked.
pub(super) fn is_version_compatible(client: [u32; 3]) -> bool {
    client[0] == DM_VERSION[0] && client[1] <= DM_VERSION[1]
}

pub(super) fn validate_ioctl_size(size: u32) -> Result<()> {
    if !(FIXED_PREFIX_SIZE as u32..=MAX_IOCTL_SIZE).contains(&size) {
        return Err(errno!(EINVAL, "invalid device-mapper data_size"));
    }
    Ok(())
}

/// Clears output-only flags and makes the name and UUID NUL-terminated.
pub(super) fn normalize_ioctl_params(buffer: &mut [u8]) {
    let flags = read_u32(buffer, OFF_FLAGS)
        & !(BUFFER_FULL_FLAG | UEVENT_GENERATED_FLAG | SECURE_DATA_FLAG | DATA_OUT_FLAG);
    write_u32(buffer, OFF_FLAGS, flags);

    buffer[OFF_NAME + NAME_LEN - 1] = 0;
    buffer[OFF_UUID + UUID_LEN - 1] = 0;
}

pub(super) fn read_u32(buffer: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(buffer[offset..offset + 4].try_into().unwrap())
}

pub(super) fn read_u64(buffer: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(buffer[offset..offset + 8].try_into().unwrap())
}

pub(super) fn write_u32(buffer: &mut [u8], offset: usize, value: u32) {
    buffer[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

pub(super) fn write_u64(buffer: &mut [u8], offset: usize, value: u64) {
    buffer[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

/// Owns copied ioctl input and wipes the full payload of secure requests.
struct IoctlBuffer {
    bytes: Vec<u8>,
    secure: bool,
}

impl Drop for IoctlBuffer {
    fn drop(&mut self) {
        if self.secure {
            let len = self.bytes.len();
            VmWriter::from(self.bytes.as_mut_slice()).fill_zeros(len);
        }
    }
}

/// Copies a user request, validates and dispatches it, then copies the result back.
///
/// The caller must supply a supported `command`. `dispatch` receives
/// kernel-owned bytes with a normalized header and prefix-sized output; it
/// must validate the command payload and set the result size.
/// The version was already negotiated by the caller; Linux reuses the kernel
/// copy instead of reading the version bytes from userspace again.
/// Dispatch errors skip copyout; neither dispatch nor copyout errors undo side
/// effects. Secure requests clear the user request before validation and wipe
/// the kernel copy on drop; user-memory clearing can fail.
pub(super) fn process_ioctl_parameters(
    arg: usize,
    command: u8,
    dispatch: impl FnOnce(&mut [u8]) -> Result<()>,
) -> Result<i32> {
    let mut header = [0u8; FIXED_PREFIX_SIZE];
    for (index, word) in DM_VERSION.iter().enumerate() {
        write_u32(&mut header, index * size_of::<u32>(), *word);
    }
    let version_len = size_of_val(&DM_VERSION);
    let rest_addr = arg
        .checked_add(version_len)
        .ok_or_else(|| errno!(EFAULT, "device-mapper ioctl address overflow"))?;
    current_userspace!().read_bytes(rest_addr, &mut header[version_len..])?;

    let input_size = read_u32(&header, OFF_DATA_SIZE);
    validate_ioctl_size(input_size)?;

    let _ = command;
    let size = FIXED_PREFIX_SIZE;

    let secure = read_u32(&header, OFF_FLAGS) & SECURE_DATA_FLAG != 0;
    if secure {
        // Linux clears the full user request buffer before validating it.
        current_userspace!()
            .writer(arg, size)?
            .fill_zeros(size)
            .map_err(|(error, _)| error)?;
    }

    let mut bytes = vec![0u8; size];
    bytes[..FIXED_PREFIX_SIZE].copy_from_slice(&header);
    let mut buffer = IoctlBuffer { bytes, secure };

    normalize_ioctl_params(&mut buffer.bytes);
    write_u32(&mut buffer.bytes, OFF_DATA_SIZE, FIXED_PREFIX_SIZE as u32);
    dispatch(&mut buffer.bytes)?;

    current_userspace!().write_bytes(arg, &buffer.bytes[..FIXED_PREFIX_SIZE])?;
    Ok(0)
}

#[cfg(ktest)]
mod tests {
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn accepts_backward_compatible_client_versions() {
        for client in [[4, 0, 0], [4, 48, 0], [4, 48, u32::MAX]] {
            assert!(is_version_compatible(client));
        }
    }

    #[ktest]
    fn rejects_incompatible_client_versions() {
        for client in [[3, 0, 0], [5, 0, 0], [4, 49, 0]] {
            assert!(!is_version_compatible(client));
        }
    }
}
