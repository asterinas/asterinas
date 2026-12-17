// SPDX-License-Identifier: MPL-2.0

//! The MP floating pointer structure (MPS 1.4, section 4.1).

use core::num::NonZeroU32;

use crate::{Error, Result, is_checksum_valid, read_array, read_u8, read_u32};

/// The MP floating pointer structure, which points to the configuration table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FloatingPointer {
    config_table_address: u32,
    default_configuration: u8,
    imcr_present: bool,
}

impl FloatingPointer {
    pub const SIGNATURE: [u8; 4] = *b"_MP_";
    pub const SIZE: usize = 16;
    /// The alignment of the structure in physical memory, in bytes.
    pub const ALIGN: usize = 16;

    const IMCRP: u8 = 1 << 7;

    /// Parses the structure at the start of `bytes`.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let bytes = bytes.get(..Self::SIZE).ok_or(Error::Truncated)?;

        if read_array::<4>(bytes, 0)? != Self::SIGNATURE {
            return Err(Error::BadSignature);
        }
        // The specification defines a single, 16-byte version of the structure.
        if read_u8(bytes, 8)? != 1 {
            return Err(Error::BadLength);
        }
        if !is_checksum_valid(bytes) {
            return Err(Error::BadChecksum);
        }

        Ok(Self {
            config_table_address: read_u32(bytes, 4)?,
            default_configuration: read_u8(bytes, 11)?,
            imcr_present: read_u8(bytes, 12)? & Self::IMCRP != 0,
        })
    }

    /// Returns the physical address of the MP configuration table, if the platform has one.
    pub fn config_table_address(&self) -> Option<NonZeroU32> {
        if self.default_configuration != 0 {
            return None;
        }
        NonZeroU32::new(self.config_table_address)
    }

    /// Returns whether the IMCR is present, i.e., whether the platform starts in PIC mode.
    pub fn imcr_present(&self) -> bool {
        self.imcr_present
    }
}

/// Finds the first valid floating pointer in `region`, which must start 16-byte aligned.
pub fn find_floating_pointer(region: &[u8]) -> Option<(usize, FloatingPointer)> {
    (0..region.len())
        .step_by(FloatingPointer::ALIGN)
        .find_map(|offset| {
            let candidate = region.get(offset..)?;
            FloatingPointer::parse(candidate)
                .ok()
                .map(|floating_pointer| (offset, floating_pointer))
        })
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::test_util::{floating_pointer_bytes, set_checksum};

    const TABLE_ADDRESS: u32 = 0x9d000;

    #[test]
    fn libkrun_floating_pointer() {
        // libkrun leaves the feature bytes zeroed.
        let bytes = floating_pointer_bytes(TABLE_ADDRESS, 0, 0);
        let floating_pointer = FloatingPointer::parse(&bytes).unwrap();

        assert_eq!(
            floating_pointer.config_table_address(),
            NonZeroU32::new(TABLE_ADDRESS)
        );
        assert!(!floating_pointer.imcr_present());
    }

    #[test]
    fn imcr_present() {
        let bytes = floating_pointer_bytes(TABLE_ADDRESS, 0, FloatingPointer::IMCRP);
        assert!(FloatingPointer::parse(&bytes).unwrap().imcr_present());
    }

    #[test]
    fn default_configuration_has_no_table() {
        let bytes = floating_pointer_bytes(TABLE_ADDRESS, 5, 0);
        let floating_pointer = FloatingPointer::parse(&bytes).unwrap();
        assert_eq!(floating_pointer.config_table_address(), None);
    }

    #[test]
    fn zero_address_has_no_table() {
        let bytes = floating_pointer_bytes(0, 0, 0);
        let floating_pointer = FloatingPointer::parse(&bytes).unwrap();
        assert_eq!(floating_pointer.config_table_address(), None);
    }

    #[test]
    fn trailing_bytes_are_ignored() {
        let mut bytes = floating_pointer_bytes(TABLE_ADDRESS, 0, 0).to_vec();
        bytes.extend_from_slice(&[0xaa; 16]);
        assert!(FloatingPointer::parse(&bytes).is_ok());
    }

    #[test]
    fn truncated() {
        let bytes = floating_pointer_bytes(TABLE_ADDRESS, 0, 0);
        assert_eq!(
            FloatingPointer::parse(&bytes[..FloatingPointer::SIZE - 1]),
            Err(Error::Truncated)
        );
        assert_eq!(FloatingPointer::parse(&[]), Err(Error::Truncated));
    }

    #[test]
    fn bad_signature() {
        let mut bytes = floating_pointer_bytes(TABLE_ADDRESS, 0, 0);
        bytes[0..4].copy_from_slice(b"_MQ_");
        set_checksum(&mut bytes, 10);
        assert_eq!(FloatingPointer::parse(&bytes), Err(Error::BadSignature));
    }

    #[test]
    fn bad_length() {
        let mut bytes = floating_pointer_bytes(TABLE_ADDRESS, 0, 0);
        bytes[8] = 2;
        set_checksum(&mut bytes, 10);
        assert_eq!(FloatingPointer::parse(&bytes), Err(Error::BadLength));
    }

    #[test]
    fn bad_checksum() {
        let mut bytes = floating_pointer_bytes(TABLE_ADDRESS, 0, 0);
        bytes[10] = bytes[10].wrapping_add(1);
        assert_eq!(FloatingPointer::parse(&bytes), Err(Error::BadChecksum));
    }

    #[test]
    fn find_in_region() {
        let mut region = vec![0u8; 1024];
        let offset = 0x40;
        region[offset..offset + 16].copy_from_slice(&floating_pointer_bytes(TABLE_ADDRESS, 0, 0));

        let (found_offset, floating_pointer) = find_floating_pointer(&region).unwrap();
        assert_eq!(found_offset, offset);
        assert_eq!(
            floating_pointer.config_table_address(),
            NonZeroU32::new(TABLE_ADDRESS)
        );
    }

    #[test]
    fn find_skips_invalid_candidates() {
        let mut region = vec![0u8; 1024];
        let mut corrupted = floating_pointer_bytes(0x1000, 0, 0);
        corrupted[10] = corrupted[10].wrapping_add(1);
        region[0..16].copy_from_slice(&corrupted);
        region[0x100..0x110].copy_from_slice(&floating_pointer_bytes(0x2000, 0, 0));

        let (found_offset, floating_pointer) = find_floating_pointer(&region).unwrap();
        assert_eq!(found_offset, 0x100);
        assert_eq!(
            floating_pointer.config_table_address(),
            NonZeroU32::new(0x2000)
        );
    }

    #[test]
    fn find_ignores_unaligned_structures() {
        let mut region = vec![0u8; 1024];
        region[8..24].copy_from_slice(&floating_pointer_bytes(TABLE_ADDRESS, 0, 0));
        assert_eq!(find_floating_pointer(&region), None);
    }

    #[test]
    fn find_ignores_structures_cut_by_the_region_end() {
        let mut region = vec![0u8; 1024 + 8];
        region[1024..].copy_from_slice(&floating_pointer_bytes(TABLE_ADDRESS, 0, 0)[..8]);
        assert_eq!(find_floating_pointer(&region), None);
        assert_eq!(find_floating_pointer(&[]), None);
    }
}
