// SPDX-License-Identifier: MPL-2.0

//! Decoding of AppArmor ABI v5 binary policy streams.
//!
//! The decoder uses a fail-closed whitelist over the ABI v5 TLV wire format:
//! malformed or truncated streams fail with `EPROTO`,
//! while syntactically valid ABI v5 constructs that the kernel cannot yet enforce
//! fail with `EOPNOTSUPP` rather than being silently ignored.
//! This prevents userspace from assuming a policy's rules are active
//! when the kernel only understands a subset of the format.
//!
//! The wire format follows the [AppArmor 5.0.2 serializer][parser] and
//! the [Linux policy decoder][linux].
//!
//! [parser]: https://gitlab.com/apparmor/apparmor/-/blob/v5.0.2/parser/parser_interface.c
//! [linux]: https://github.com/torvalds/linux/blob/db2ddb87143519e20a95aa36c60b36107b736a58/security/apparmor/policy_unpack.c

use alloc::{string::String, vec::Vec};
use core::str;

use aster_core::prelude::*;

use super::{Profile, ProfileMode};

const SUPPORTED_ABI_VERSION: u32 = 5;
// AppArmor 5.0.2 packs 4 capability words per block:
// `allowed_caps`, `allowed_caps & audit`, `deny & quiet`, and a reserved `0` word.
const ABI_CAPABILITY_WORDS: usize = 4;
// AppArmor ABI v5 packed mode values (`policy_unpack.c`):
// 0 = enforce, 1 = complain, 2..=4 = kill / unconfined / user.
const PACKED_MODE_ENFORCE: u32 = 0;
const PACKED_MODE_COMPLAIN: u32 = 1;
const PACKED_MODE_KILL: u32 = 2;
const PACKED_MODE_MAX: u32 = 4;

/// Decodes a single ABI v5 policy blob into a validated [`Profile`].
pub(super) fn decode(blob: Vec<u8>) -> Result<Profile> {
    if blob.is_empty() {
        return Err(errno!(EINVAL));
    }

    let mut cursor = Cursor::new(&blob);
    decode_header(&mut cursor)?;
    let (name, mode) = decode_profile(&mut cursor)?;
    if !cursor.is_eof() {
        // AppArmor concatenates multiple profiles by starting another `version` header;
        // distinguish an unsupported multi-profile stream from trailing garbage.
        return if cursor.peek_name()? == Some(b"version") {
            Err(errno!(EOPNOTSUPP))
        } else {
            Err(errno!(EPROTO))
        };
    }
    Profile::new(name, mode, blob)
}

fn decode_header(cursor: &mut Cursor<'_>) -> Result<()> {
    if cursor.named_u32(b"version")? != SUPPORTED_ABI_VERSION {
        return Err(errno!(EPROTONOSUPPORT));
    }
    if cursor.peek_name()? == Some(b"namespace") {
        return Err(errno!(EOPNOTSUPP));
    }
    Ok(())
}

fn decode_profile(cursor: &mut Cursor<'_>) -> Result<(String, ProfileMode)> {
    cursor.named_struct(b"profile")?;
    let validated_name = validate_profile_name(cursor.string()?)?;
    let mut name = String::new();
    name.try_reserve_exact(validated_name.len())
        .map_err(|_| errno!(ENOMEM))?;
    name.push_str(validated_name);
    let mode = decode_flags(cursor)?;
    if cursor.peek_name()? == Some(b"path_flags") {
        return Err(errno!(EOPNOTSUPP));
    }
    decode_zero_capabilities(cursor)?;
    decode_zero_caps64(cursor)?;
    if cursor.peek_name()?.is_some() {
        return Err(errno!(EOPNOTSUPP));
    }
    cursor.expect_code(Code::StructEnd)?;

    Ok((name, mode))
}

/// Validates a raw profile name and returns it as a borrowed UTF-8 slice.
///
/// Namespace prefixes (`:ns:`) and child-profile/hat hierarchies (`parent//child`)
/// are rejected with `EOPNOTSUPP` until hierarchical profile namespaces are supported.
pub(super) fn validate_profile_name(raw: &[u8]) -> Result<&str> {
    let name = str::from_utf8(raw).map_err(|_| errno!(EILSEQ))?;
    if raw.is_empty()
        || raw.len() > super::MAX_PROFILE_NAME_LEN
        || name.chars().any(char::is_control)
    {
        return Err(errno!(EINVAL));
    }
    if name.starts_with(':') || name.contains("//") {
        return Err(errno!(EOPNOTSUPP));
    }

    Ok(name)
}

fn decode_mode(raw: u32) -> Result<ProfileMode> {
    match raw {
        PACKED_MODE_ENFORCE => Ok(ProfileMode::Enforce),
        PACKED_MODE_COMPLAIN => Ok(ProfileMode::Complain),
        PACKED_MODE_KILL..=PACKED_MODE_MAX => Err(errno!(EOPNOTSUPP)),
        _ => Err(errno!(EPROTO)),
    }
}

fn decode_flags(cursor: &mut Cursor<'_>) -> Result<ProfileMode> {
    cursor.expect_no_named_field_before(b"flags")?;
    cursor.named_struct(b"flags")?;
    let flags = cursor.u32()?;
    let mode = cursor.u32()?;
    let audit = cursor.u32()?;
    cursor.expect_code(Code::StructEnd)?;
    if flags != 0 || audit != 0 {
        // Reject non-zero profile flags or audit masks so enforcement semantics
        // that the kernel does not yet implement are never silently dropped.
        return Err(errno!(EOPNOTSUPP));
    }
    decode_mode(mode)
}

fn decode_zero_capabilities(cursor: &mut Cursor<'_>) -> Result<()> {
    let mut any = 0;
    for _ in 0..ABI_CAPABILITY_WORDS {
        any |= cursor.u32()?;
    }
    if any == 0 {
        Ok(())
    } else {
        // Reject non-zero capability rules until capability mediation is implemented.
        Err(errno!(EOPNOTSUPP))
    }
}

fn decode_zero_caps64(cursor: &mut Cursor<'_>) -> Result<()> {
    cursor.expect_no_named_field_before(b"caps64")?;
    cursor.named_struct(b"caps64")?;
    decode_zero_capabilities(cursor)?;
    cursor.expect_code(Code::StructEnd)
}

/// Binary TLV type tags defined by the Linux AppArmor policy ABI (`AA_U8`..`AA_ARRAYEND`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Code {
    U8 = 0,
    U16 = 1,
    U32 = 2,
    U64 = 3,
    Name = 4,
    String = 5,
    Blob = 6,
    Struct = 7,
    StructEnd = 8,
    List = 9,
    ListEnd = 10,
    Array = 11,
    ArrayEnd = 12,
}

impl TryFrom<u8> for Code {
    type Error = Error;

    #[track_caller]
    fn try_from(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::U8),
            1 => Ok(Self::U16),
            2 => Ok(Self::U32),
            3 => Ok(Self::U64),
            4 => Ok(Self::Name),
            5 => Ok(Self::String),
            6 => Ok(Self::Blob),
            7 => Ok(Self::Struct),
            8 => Ok(Self::StructEnd),
            9 => Ok(Self::List),
            10 => Ok(Self::ListEnd),
            11 => Ok(Self::Array),
            12 => Ok(Self::ArrayEnd),
            _ => Err(errno!(EPROTO)),
        }
    }
}

/// A zero-copy bounds-checked reader over a packed ABI v5 policy buffer.
///
/// Implementing `Copy` lets [`Cursor::peek_name`] perform speculative lookahead
/// on a temporary copy without mutating or rewinding the caller's cursor.
#[derive(Clone, Copy)]
struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn is_eof(&self) -> bool {
        self.pos == self.bytes.len()
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(len).ok_or_else(|| errno!(EPROTO))?;
        let bytes = self
            .bytes
            .get(self.pos..end)
            .ok_or_else(|| errno!(EPROTO))?;
        self.pos = end;
        Ok(bytes)
    }

    fn code(&mut self) -> Result<Code> {
        Code::try_from(self.take(1)?[0])
    }

    fn u16_le(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(
            self.take(2)?.try_into().map_err(|_| errno!(EPROTO))?,
        ))
    }

    fn u32_le(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().map_err(|_| errno!(EPROTO))?,
        ))
    }

    fn name(&mut self) -> Result<&'a [u8]> {
        self.nul_terminated_chunk(Code::Name)
    }

    fn string(&mut self) -> Result<&'a [u8]> {
        self.nul_terminated_chunk(Code::String)
    }

    fn nul_terminated_chunk(&mut self, expected: Code) -> Result<&'a [u8]> {
        self.expect_code(expected)?;
        let len = usize::from(self.u16_le()?);
        let chunk = self.take(len)?;
        let Some((&0, value)) = chunk.split_last() else {
            return Err(errno!(EPROTO));
        };
        if value.is_empty() || value.contains(&0) {
            return Err(errno!(EPROTO));
        }
        Ok(value)
    }

    fn expect_name(&mut self, expected: &[u8]) -> Result<()> {
        if self.name()? == expected {
            Ok(())
        } else {
            Err(errno!(EPROTO))
        }
    }

    fn expect_code(&mut self, expected: Code) -> Result<()> {
        if self.code()? == expected {
            Ok(())
        } else {
            Err(errno!(EPROTO))
        }
    }

    fn u32(&mut self) -> Result<u32> {
        self.expect_code(Code::U32)?;
        self.u32_le()
    }

    fn named_u32(&mut self, name: &[u8]) -> Result<u32> {
        self.expect_name(name)?;
        self.u32()
    }

    fn named_struct(&mut self, name: &[u8]) -> Result<()> {
        self.expect_name(name)?;
        self.expect_code(Code::Struct)
    }

    fn peek_name(&self) -> Result<Option<&'a [u8]>> {
        if self.bytes.get(self.pos) != Some(&(Code::Name as u8)) {
            return Ok(None);
        }
        let mut cursor = *self;
        cursor.name().map(Some)
    }

    fn expect_no_named_field_before(&self, expected: &[u8]) -> Result<()> {
        if self.peek_name()?.is_some_and(|actual| actual != expected) {
            Err(errno!(EOPNOTSUPP))
        } else {
            Ok(())
        }
    }
}

#[cfg(ktest)]
mod test {
    use ostd::prelude::ktest;

    use super::*;

    fn push_u32(out: &mut Vec<u8>, value: u32) {
        out.push(Code::U32 as u8);
        out.extend_from_slice(&value.to_le_bytes());
    }

    fn push_chunk(out: &mut Vec<u8>, code: Code, bytes: &[u8]) {
        out.push(code as u8);
        let len = u16::try_from(bytes.len() + 1).unwrap();
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(bytes);
        out.push(0);
    }

    fn build_blob(
        version: u32,
        name: &[u8],
        flags: u32,
        mode: u32,
        audit: u32,
        cap0: u32,
    ) -> Vec<u8> {
        let mut blob = Vec::new();
        push_chunk(&mut blob, Code::Name, b"version");
        push_u32(&mut blob, version);
        push_chunk(&mut blob, Code::Name, b"profile");
        blob.push(Code::Struct as u8);
        push_chunk(&mut blob, Code::String, name);
        push_chunk(&mut blob, Code::Name, b"flags");
        blob.push(Code::Struct as u8);
        push_u32(&mut blob, flags);
        push_u32(&mut blob, mode);
        push_u32(&mut blob, audit);
        blob.push(Code::StructEnd as u8);
        push_u32(&mut blob, cap0);
        for _ in 1..ABI_CAPABILITY_WORDS {
            push_u32(&mut blob, 0);
        }
        push_chunk(&mut blob, Code::Name, b"caps64");
        blob.push(Code::Struct as u8);
        for _ in 0..ABI_CAPABILITY_WORDS {
            push_u32(&mut blob, 0);
        }
        blob.push(Code::StructEnd as u8);
        blob.push(Code::StructEnd as u8);
        blob
    }

    #[ktest]
    fn decode_accepts_valid_minimal_profiles() {
        aster_systree::init_for_ktest();

        let enforce = decode(build_blob(5, b"test_enforce", 0, 0, 0, 0)).unwrap();
        assert_eq!(enforce.name(), "test_enforce");
        assert_eq!(enforce.mode(), ProfileMode::Enforce);

        let complain = decode(build_blob(5, b"test_complain", 0, 1, 0, 0)).unwrap();
        assert_eq!(complain.name(), "test_complain");
        assert_eq!(complain.mode(), ProfileMode::Complain);
    }

    #[ktest]
    fn decode_rejects_truncated_and_malformed_blobs() {
        aster_systree::init_for_ktest();

        let valid = build_blob(5, b"truncated", 0, 0, 0, 0);
        assert!(matches!(
            decode(Vec::new()),
            Err(error) if error.error() == Errno::EINVAL
        ));
        for prefix_len in 1..valid.len() {
            assert!(matches!(
                decode(valid[..prefix_len].to_vec()),
                Err(error) if error.error() == Errno::EPROTO
            ));
        }

        let mut trailing_garbage = valid.clone();
        trailing_garbage.push(0xff);
        assert!(matches!(
            decode(trailing_garbage),
            Err(error) if error.error() == Errno::EPROTO
        ));

        assert!(matches!(
            decode(build_blob(5, b"bad_mode", 0, 5, 0, 0)),
            Err(error) if error.error() == Errno::EPROTO
        ));

        let mut bad_header = Vec::new();
        push_chunk(&mut bad_header, Code::Name, b"bad");
        push_u32(&mut bad_header, 5);
        assert!(matches!(
            decode(bad_header),
            Err(error) if error.error() == Errno::EPROTO
        ));
    }

    #[ktest]
    fn decode_rejects_unsupported_abi_constructs() {
        aster_systree::init_for_ktest();

        assert!(matches!(
            decode(build_blob(4, b"wrong_ver", 0, 0, 0, 0)),
            Err(error) if error.error() == Errno::EPROTONOSUPPORT
        ));
        assert!(matches!(
            decode(build_blob(5, b"nonzero_flags", 1, 0, 0, 0)),
            Err(error) if error.error() == Errno::EOPNOTSUPP
        ));
        assert!(matches!(
            decode(build_blob(5, b"nonzero_audit", 0, 0, 1, 0)),
            Err(error) if error.error() == Errno::EOPNOTSUPP
        ));
        assert!(matches!(
            decode(build_blob(5, b"nonzero_cap", 0, 0, 0, 1)),
            Err(error) if error.error() == Errno::EOPNOTSUPP
        ));
        for mode in 2..=4 {
            assert!(matches!(
                decode(build_blob(5, b"unsupported_mode", 0, mode, 0, 0)),
                Err(error) if error.error() == Errno::EOPNOTSUPP
            ));
        }

        // Second `version` header represents a multi-profile stream (`EOPNOTSUPP`).
        let mut multi_profile = build_blob(5, b"first", 0, 0, 0, 0);
        multi_profile.extend_from_slice(&build_blob(5, b"second", 0, 0, 0, 0));
        assert!(matches!(
            decode(multi_profile),
            Err(error) if error.error() == Errno::EOPNOTSUPP
        ));

        // Extra named field before profile struct end (`EOPNOTSUPP`).
        let mut extra_field = build_blob(5, b"extra", 0, 0, 0, 0);
        extra_field.pop(); // Remove outer `StructEnd`.
        push_chunk(&mut extra_field, Code::Name, b"xattrs");
        extra_field.push(Code::StructEnd as u8);
        assert!(matches!(
            decode(extra_field),
            Err(error) if error.error() == Errno::EOPNOTSUPP
        ));
    }

    #[ktest]
    fn validate_profile_name_enforces_naming_rules() {
        assert_eq!(validate_profile_name(b"simple").unwrap(), "simple");
        assert!(matches!(
            validate_profile_name(b""),
            Err(error) if error.error() == Errno::EINVAL
        ));
        assert!(matches!(
            validate_profile_name(b"bad\nname"),
            Err(error) if error.error() == Errno::EINVAL
        ));
        assert!(matches!(
            validate_profile_name(b":bad\n"),
            Err(error) if error.error() == Errno::EINVAL
        ));
        assert!(matches!(
            validate_profile_name(b":ns:child"),
            Err(error) if error.error() == Errno::EOPNOTSUPP
        ));
        assert!(matches!(
            validate_profile_name(b"parent//hat"),
            Err(error) if error.error() == Errno::EOPNOTSUPP
        ));
    }
}
