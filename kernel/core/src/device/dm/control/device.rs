// SPDX-License-Identifier: MPL-2.0

//! Device lookup, identity encoding, and status response headers.

use aster_dm::{DmCreateError, DmDevice};

use super::ioctl;
use crate::prelude::*;

/// Creates a tableless mapped device and writes its identity into the header.
///
/// `PERSISTENT_DEV_FLAG` requests the minor encoded in `dev`; the block major
/// always comes from the manager. Read/write mode belongs to a later table.
pub(super) fn create_device(buffer: &mut [u8]) -> Result<()> {
    let name = required_name(buffer)?;
    let uuid = optional_uuid(buffer)?;
    let flags = ioctl::read_u32(buffer, ioctl::OFF_FLAGS);
    let requested_minor = if flags & ioctl::PERSISTENT_DEV_FLAG != 0 {
        // Linux decodes `dev` with `huge_decode_dev`, which truncates to 32 bits.
        let raw_dev = ioctl::read_u64(buffer, ioctl::OFF_DEV) as u32;
        Some(device_id::decode_device_numbers(u64::from(raw_dev)).1)
    } else {
        None
    };

    validate_mapper_name(&name)?;
    let device = aster_dm::manager()
        .create(name, uuid, requested_minor)
        .map_err(map_create_error)?;
    fill_device_header(buffer, &device);
    Ok(())
}

fn required_name(buffer: &[u8]) -> Result<Vec<u8>> {
    let name = &buffer[ioctl::OFF_NAME..ioctl::OFF_NAME + ioctl::NAME_LEN];
    let Some(end) = name.iter().position(|byte| *byte == 0) else {
        return Err(errno!(EINVAL, "mapper name is not NUL-terminated"));
    };
    if end == 0 {
        return Err(errno!(EINVAL, "missing mapper name"));
    }
    Ok(name[..end].to_vec())
}

fn optional_uuid(buffer: &[u8]) -> Result<Option<Vec<u8>>> {
    let uuid = &buffer[ioctl::OFF_UUID..ioctl::OFF_UUID + ioctl::UUID_LEN];
    let Some(end) = uuid.iter().position(|byte| *byte == 0) else {
        return Err(errno!(EINVAL, "mapper UUID is not NUL-terminated"));
    };
    Ok((end != 0).then(|| uuid[..end].to_vec()))
}

/// Fills in the device identity and tableless state flags for a response header.
fn fill_device_header(buffer: &mut [u8], device: &DmDevice) {
    ioctl::write_u32(buffer, ioctl::OFF_TARGET_COUNT, 0);
    ioctl::write_u32(buffer, ioctl::OFF_OPEN_COUNT, 0);
    ioctl::write_u32(buffer, ioctl::OFF_EVENT_NR, 0);
    ioctl::write_u64(buffer, ioctl::OFF_DEV, device.id().as_encoded_u64());

    let flags = ioctl::read_u32(buffer, ioctl::OFF_FLAGS)
        & !(ioctl::READONLY_FLAG
            | ioctl::SUSPEND_FLAG
            | ioctl::ACTIVE_PRESENT_FLAG
            | ioctl::INACTIVE_PRESENT_FLAG
            | ioctl::INTERNAL_SUSPEND_FLAG);
    ioctl::write_u32(buffer, ioctl::OFF_FLAGS, flags);

    buffer[ioctl::OFF_NAME..ioctl::OFF_NAME + ioctl::NAME_LEN].fill(0);
    let name = device.mapper_name();
    debug_assert!(name.len() < ioctl::NAME_LEN);
    buffer[ioctl::OFF_NAME..ioctl::OFF_NAME + name.len()].copy_from_slice(name);

    buffer[ioctl::OFF_UUID..ioctl::OFF_UUID + ioctl::UUID_LEN].fill(0);
    if let Some(uuid) = device.uuid() {
        debug_assert!(uuid.len() < ioctl::UUID_LEN);
        buffer[ioctl::OFF_UUID..ioctl::OFF_UUID + uuid.len()].copy_from_slice(uuid);
    }
}

/// Rejects the mapper names Linux `check_name` forbids: path separators and
/// reserved device names.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.6/source/drivers/md/dm-ioctl.c>.
fn validate_mapper_name(name: &[u8]) -> Result<()> {
    if name.contains(&b'/')
        || name == b".".as_slice()
        || name == b"..".as_slice()
        || name == b"control".as_slice()
    {
        return Err(errno!(EINVAL, "invalid mapper name"));
    }
    Ok(())
}

fn map_create_error(error: DmCreateError) -> Error {
    match error {
        DmCreateError::NameExists | DmCreateError::UuidExists => {
            errno!(EBUSY, "mapper identity already exists")
        }
        DmCreateError::MinorBusy
        | DmCreateError::MinorExhausted
        | DmCreateError::MinorOutOfRange => {
            errno!(ENXIO, "cannot allocate mapper device number")
        }
    }
}

#[cfg(ktest)]
mod tests {
    use ostd::prelude::ktest;

    use super::*;

    fn init_manager() {
        let _ = aster_dm::manager();
    }

    fn request(
        name: &[u8],
        uuid: Option<&[u8]>,
        device: Option<(u32, u32)>,
    ) -> [u8; ioctl::FIXED_PREFIX_SIZE] {
        let mut header = [0u8; ioctl::FIXED_PREFIX_SIZE];
        header[ioctl::OFF_NAME..ioctl::OFF_NAME + name.len()].copy_from_slice(name);
        if let Some(uuid) = uuid {
            header[ioctl::OFF_UUID..ioctl::OFF_UUID + uuid.len()].copy_from_slice(uuid);
        }
        if let Some((major, minor)) = device {
            ioctl::write_u32(&mut header, ioctl::OFF_FLAGS, ioctl::PERSISTENT_DEV_FLAG);
            ioctl::write_u64(
                &mut header,
                ioctl::OFF_DEV,
                device_id::encode_device_numbers(major, minor),
            );
        }
        header
    }

    #[ktest]
    fn create_returns_requested_minor_and_identity_header() {
        init_manager();
        let mut dynamic = request(b"dm-ktest-dynamic", None, None);
        create_device(&mut dynamic).unwrap();
        let (dm_major, _) =
            device_id::decode_device_numbers(ioctl::read_u64(&dynamic, ioctl::OFF_DEV));
        assert_ne!(dm_major, 0);

        let mut header = request(b"dm-ktest-persist", Some(b"dm-ktest-uuid"), Some((0, 1500)));
        ioctl::write_u32(
            &mut header,
            ioctl::OFF_FLAGS,
            ioctl::PERSISTENT_DEV_FLAG
                | ioctl::READONLY_FLAG
                | ioctl::SUSPEND_FLAG
                | ioctl::ACTIVE_PRESENT_FLAG
                | ioctl::INACTIVE_PRESENT_FLAG
                | ioctl::INTERNAL_SUSPEND_FLAG,
        );
        create_device(&mut header).unwrap();

        assert_eq!(
            device_id::decode_device_numbers(ioctl::read_u64(&header, ioctl::OFF_DEV)),
            (dm_major, 1500)
        );
        assert_eq!(ioctl::read_u32(&header, ioctl::OFF_TARGET_COUNT), 0);
        assert_eq!(ioctl::read_u32(&header, ioctl::OFF_OPEN_COUNT), 0);
        assert_eq!(ioctl::read_u32(&header, ioctl::OFF_EVENT_NR), 0);
        assert_eq!(
            ioctl::read_u32(&header, ioctl::OFF_FLAGS),
            ioctl::PERSISTENT_DEV_FLAG
        );
        assert_eq!(
            &header[ioctl::OFF_NAME..ioctl::OFF_NAME + "dm-ktest-persist".len()],
            b"dm-ktest-persist"
        );
        assert_eq!(
            &header[ioctl::OFF_UUID..ioctl::OFF_UUID + "dm-ktest-uuid".len()],
            b"dm-ktest-uuid"
        );

        let max_minor = device_id::MinorId::MAX.get();
        let mut max_header = request(b"dm-ktest-max-minor", None, Some((0, max_minor)));
        create_device(&mut max_header).unwrap();
        assert_eq!(
            device_id::decode_device_numbers(ioctl::read_u64(&max_header, ioctl::OFF_DEV)).1,
            max_minor
        );
    }

    #[ktest]
    fn create_ignores_device_number_bits_above_u32_and_major() {
        init_manager();
        let mut header = request(b"dm-ktest-high-dev", None, Some((1234, 1505)));
        let dev = ioctl::read_u64(&header, ioctl::OFF_DEV) | (1u64 << 40);
        ioctl::write_u64(&mut header, ioctl::OFF_DEV, dev);

        create_device(&mut header).unwrap();
        assert_eq!(
            device_id::decode_device_numbers(ioctl::read_u64(&header, ioctl::OFF_DEV)).1,
            1505
        );
    }

    #[ktest]
    fn create_accepts_non_utf8_names() {
        init_manager();
        let mut header = request(b"dm-ktest-\xff", None, Some((0, 1506)));
        create_device(&mut header).unwrap();
        assert_eq!(
            &header[ioctl::OFF_NAME..ioctl::OFF_NAME + "dm-ktest-".len() + 1],
            b"dm-ktest-\xff"
        );
    }

    #[ktest]
    fn create_rejects_conflicts_and_releases_minor() {
        init_manager();
        create_device(&mut request(
            b"dm-ktest-conflict",
            Some(b"dm-ktest-conflict-uuid"),
            Some((0, 1501)),
        ))
        .unwrap();

        let mut duplicate_name = request(b"dm-ktest-conflict", None, Some((0, 1502)));
        assert_eq!(
            create_device(&mut duplicate_name).unwrap_err().error(),
            Errno::EBUSY
        );
        let mut duplicate_uuid = request(
            b"dm-ktest-uuid-dup",
            Some(b"dm-ktest-conflict-uuid"),
            Some((0, 1503)),
        );
        assert_eq!(
            create_device(&mut duplicate_uuid).unwrap_err().error(),
            Errno::EBUSY
        );

        // A busy requested minor takes precedence over a name collision.
        let mut busy_minor = request(b"dm-ktest-conflict", None, Some((0, 1501)));
        assert_eq!(
            create_device(&mut busy_minor).unwrap_err().error(),
            Errno::ENXIO
        );

        let mut retry = request(b"dm-ktest-retry", None, Some((0, 1502)));
        create_device(&mut retry).unwrap();
        assert_eq!(
            device_id::decode_device_numbers(ioctl::read_u64(&retry, ioctl::OFF_DEV)).1,
            1502
        );
    }

    #[ktest]
    fn create_rejects_invalid_mapper_names() {
        init_manager();
        for name in [
            &b""[..],
            &b"bad/name"[..],
            &b"."[..],
            &b".."[..],
            &b"control"[..],
        ] {
            let mut header = request(name, None, Some((0, 1504)));
            assert_eq!(
                create_device(&mut header).unwrap_err().error(),
                Errno::EINVAL
            );
        }
    }
}
