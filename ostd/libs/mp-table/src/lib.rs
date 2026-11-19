// SPDX-License-Identifier: MPL-2.0

//! A parser for the MP tables of the Intel MultiProcessor Specification (MPS) 1.4.
//!
//! The caller reads the tables from memory,
//! and the parser checks their signatures, checksums, lengths and reserved values.
//!
//! Reference: Intel MultiProcessor Specification, Version 1.4, May 1997, chapter 4.

#![cfg_attr(not(test), no_std)]
#![deny(unsafe_code)]

mod config_table;
mod floating_pointer;
#[cfg(test)]
mod test_util;

pub use config_table::{
    Bus, ConfigTable, Entries, Entry, InterruptEntry, InterruptKind, IoApic, Polarity, Processor,
    TriggerMode,
};
pub use floating_pointer::{FloatingPointer, find_floating_pointer};

/// An error that occurs when parsing an MP table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The input is shorter than the structure that it should contain.
    Truncated,
    /// The signature does not match the expected one.
    BadSignature,
    /// The bytes of the structure do not sum to zero.
    BadChecksum,
    /// A length field holds an invalid value.
    BadLength,
    /// The configuration table has an entry of an unknown type, and thus of an unknown size.
    UnknownEntryType(u8),
    /// A field holds a value that the specification reserves.
    ReservedValue,
}

/// The result type of this crate.
pub type Result<T> = core::result::Result<T, Error>;

/// Returns whether the bytes sum to zero (modulo 256), as the MP tables' checksums require.
fn is_checksum_valid(bytes: &[u8]) -> bool {
    bytes.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte)) == 0
}

fn read_array<const N: usize>(bytes: &[u8], offset: usize) -> Result<[u8; N]> {
    let end = offset.checked_add(N).ok_or(Error::Truncated)?;
    let slice = bytes.get(offset..end).ok_or(Error::Truncated)?;
    slice.try_into().map_err(|_| Error::Truncated)
}

fn read_u8(bytes: &[u8], offset: usize) -> Result<u8> {
    bytes.get(offset).copied().ok_or(Error::Truncated)
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16> {
    read_array(bytes, offset).map(u16::from_le_bytes)
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32> {
    read_array(bytes, offset).map(u32::from_le_bytes)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn checksum() {
        assert!(is_checksum_valid(&[]));
        assert!(is_checksum_valid(&[0x01, 0xff]));
        assert!(is_checksum_valid(&[0x80, 0x80]));
        assert!(!is_checksum_valid(&[0x01]));
    }

    #[test]
    fn little_endian_reads() {
        let bytes = [0x78, 0x56, 0x34, 0x12];
        assert_eq!(read_u8(&bytes, 3), Ok(0x12));
        assert_eq!(read_u16(&bytes, 0), Ok(0x5678));
        assert_eq!(read_u32(&bytes, 0), Ok(0x1234_5678));
    }

    #[test]
    fn out_of_bounds_reads() {
        let bytes = [0u8; 4];
        assert_eq!(read_u8(&bytes, 4), Err(Error::Truncated));
        assert_eq!(read_u16(&bytes, 3), Err(Error::Truncated));
        assert_eq!(read_u32(&bytes, 1), Err(Error::Truncated));
        assert_eq!(read_u32(&bytes, usize::MAX), Err(Error::Truncated));
    }
}
