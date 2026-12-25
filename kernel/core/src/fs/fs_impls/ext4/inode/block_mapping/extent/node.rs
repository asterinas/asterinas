// SPDX-License-Identifier: MPL-2.0

//! Extent node layout, parsing, and validation.

#![short_vis_path::add(ext4)]

use ostd::{
    const_assert,
    mm::io::{Infallible, util::HasVmReaderWriter},
};

use super::{ExtentReader, RAW_BLOCK_PTRS_LEN};
use crate::{
    fs::fs_impls::ext4::{
        fs::Ext4,
        metadata::{MetadataPageExt, MetadataReader},
        prelude::*,
    },
    vm::page_cache::LockedCachePage,
};

pub(super) const ENTRY_SIZE: usize = 12;
pub(super) const INLINE_NODE_CAPACITY: usize =
    (size_of::<[u32; RAW_BLOCK_PTRS_LEN]>() - ENTRY_SIZE) / ENTRY_SIZE;
pub(super) const EXTERNAL_NODE_CAPACITY: usize = (BLOCK_SIZE - ENTRY_SIZE) / ENTRY_SIZE;

pub(super) const EXTENT_MAGIC: u16 = 0xF30A;
pub(super) const MAX_EXTENT_DEPTH: u16 = 5;
/// The length field encodes 32768 as initialized, and larger values as unwritten.
pub(super) const MAX_INITIALIZED_EXTENT_LEN: u16 = 1 << 15;
pub(super) const MAX_UNWRITTEN_EXTENT_LEN: u16 = MAX_INITIALIZED_EXTENT_LEN - 1;
const UNWRITTEN_EXTENT_BIAS: u16 = MAX_INITIALIZED_EXTENT_LEN;

const_assert!(size_of::<RawExtentHeader>() == ENTRY_SIZE);
const_assert!(size_of::<RawExtentIdx>() == ENTRY_SIZE);
const_assert!(size_of::<RawExtent>() == ENTRY_SIZE);

/// A decoded EXT4 index or leaf node with ordered, non-overlapping entries.
/// External nodes are read from and published directly to metadata pages.
///
/// Supports depth up to five and 32-bit physical addresses; parsing rejects
/// unsupported high address bits with `EOPNOTSUPP`.
#[derive(Clone, Debug)]
pub(in ext4) struct ExtentNode {
    pub(super) depth: u16,
    pub(super) capacity: usize,
    pub(super) entries: NodeEntries,
}

#[derive(Clone, Debug)]
pub(super) enum NodeEntries {
    Leaf(Vec<Extent>),
    Index(Vec<ExtentIdx>),
}

impl ExtentNode {
    pub(super) fn len(&self) -> usize {
        match &self.entries {
            NodeEntries::Leaf(e) => e.len(),
            NodeEntries::Index(e) => e.len(),
        }
    }

    pub(super) fn write_into(&self, bytes: &mut [u8]) {
        bytes.fill(0);
        self.encode(|offset, entry| bytes[offset..offset + ENTRY_SIZE].copy_from_slice(entry));
    }

    pub(super) fn write_page(&self, page: &LockedCachePage) {
        // A lookup may have verified the old contents since reservation.
        page.invalidate_verification();
        let mut writer = page.writer();
        self.encode(|_, entry| {
            writer.write(&mut VmReader::from(entry));
        });
        writer.fill_zeros(writer.avail());
    }

    pub(super) fn load(fs: &impl ExtentReader, bid: Ext4Bid, expected_depth: u16) -> Result<Self> {
        let node = fs.read_node(bid)?;
        if node.depth != expected_depth {
            return Err(errno!(EUCLEAN, "extent child has an invalid depth"));
        }
        Ok(node)
    }

    pub(super) fn read_page(fs: &Ext4, page: &LockedCachePage) -> Result<Self> {
        let node = Self::decode(page.reader())?;
        if !page.is_extent_verified() {
            node.validate_addresses(fs)?;
            page.set_extent_verified();
        }
        Ok(node)
    }

    pub(super) fn parse(bytes: &[u8]) -> Result<Self> {
        Self::decode(VmReader::from(bytes))
    }

    /// Decodes a node and checks its internal structure and entry order.
    /// Volume address checks and bounds imposed by the parent are separate.
    pub(super) fn decode(mut reader: VmReader<'_, Infallible>) -> Result<Self> {
        let raw = reader
            .read_val::<RawExtentHeader>()
            .map_err(|_| errno!(EUCLEAN, "extent node header is truncated"))?;
        if raw.magic != EXTENT_MAGIC {
            return Err(errno!(EUCLEAN, "bad extent header magic"));
        }
        if raw.depth > MAX_EXTENT_DEPTH {
            return Err(errno!(EUCLEAN, "extent tree is too deep"));
        }
        let capacity = reader.remain() / ENTRY_SIZE;
        if usize::from(raw.max) > capacity || raw.entries > raw.max {
            return Err(errno!(EUCLEAN, "invalid extent node capacity"));
        }
        if raw.max == 0 {
            return Err(errno!(EUCLEAN, "extent node has zero capacity"));
        }
        let entries = if raw.depth == 0 {
            let mut entries: Vec<Extent> = Vec::with_capacity(usize::from(raw.entries));
            for _ in 0..raw.entries {
                let e = Extent::try_from(&reader.read_val::<RawExtent>()?)?;
                if e.block().checked_add(u32::from(e.len())).is_none()
                    || entries
                        .last()
                        .is_some_and(|p| p.logical_end() > u64::from(e.block()))
                {
                    return Err(errno!(EUCLEAN, "invalid extent logical range"));
                }
                entries.push(e);
            }
            NodeEntries::Leaf(entries)
        } else {
            if raw.entries == 0 {
                return Err(errno!(EUCLEAN, "empty extent index"));
            }
            let mut entries: Vec<ExtentIdx> = Vec::with_capacity(usize::from(raw.entries));
            for _ in 0..raw.entries {
                let e = ExtentIdx::try_from(&reader.read_val::<RawExtentIdx>()?)?;
                if entries.last().is_some_and(|p| p.block() >= e.block()) {
                    return Err(errno!(EUCLEAN, "extent indexes are unsorted"));
                }
                entries.push(e);
            }
            NodeEntries::Index(entries)
        };
        Ok(Self {
            depth: raw.depth,
            capacity: raw.max as usize,
            entries,
        })
    }

    /// Checks that each physical range lies in filesystem data space.
    pub(super) fn validate_addresses(&self, fs: &impl MetadataReader) -> Result<()> {
        match &self.entries {
            NodeEntries::Leaf(entries) => {
                // Logical holes can still leave adjacent physical ranges.
                // Validate each contiguous run against the block group layout.
                for run in entries
                    .chunk_by(|a, b| a.start().checked_add(u32::from(a.len())) == Some(b.start()))
                {
                    let start = run[0].start();
                    let last = run.last().unwrap();
                    let end = last
                        .start()
                        .checked_add(u32::from(last.len()))
                        .ok_or_else(|| errno!(EUCLEAN, "extent block range overflow"))?;
                    fs.validate_data_range(start, end - start)?;
                }
            }
            NodeEntries::Index(entries) => {
                for e in entries {
                    fs.validate_data_range(e.leaf(), 1)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn first_key(&self) -> Option<Iblock> {
        match &self.entries {
            NodeEntries::Leaf(entries) => entries.first().map(|e| e.block()),
            NodeEntries::Index(entries) => entries.first().map(|e| e.block()),
        }
    }

    pub(super) fn validate_bounds(&self, lower: u64, upper: u64, root: bool) -> Result<()> {
        if !root && self.first_key().map(u64::from) != Some(lower) {
            return Err(errno!(
                EUCLEAN,
                "extent child first key differs from parent"
            ));
        }
        let outside = match &self.entries {
            NodeEntries::Leaf(entries) => {
                entries
                    .first()
                    .is_some_and(|e| u64::from(e.block()) < lower)
                    || entries.last().is_some_and(|e| e.logical_end() > upper)
            }
            NodeEntries::Index(entries) => {
                entries
                    .first()
                    .is_some_and(|e| u64::from(e.block()) < lower)
                    || entries
                        .last()
                        .is_some_and(|e| u64::from(e.block()) >= upper)
            }
        };
        if outside {
            return Err(errno!(EUCLEAN, "extent node crosses parent bounds"));
        }
        Ok(())
    }

    /// Encodes the node header and live entries in on-disk order.
    /// `write` receives a byte offset within the node and the bytes at that
    /// offset. The caller is responsible for zeroing unused space.
    fn encode(&self, mut write: impl FnMut(usize, &[u8])) {
        let header = RawExtentHeader {
            magic: EXTENT_MAGIC,
            entries: self.len() as u16,
            max: self.capacity as u16,
            depth: self.depth,
            generation: 0,
        };
        write(0, header.as_bytes());
        match &self.entries {
            NodeEntries::Leaf(entries) => {
                for (i, e) in entries.iter().enumerate() {
                    let offset = ENTRY_SIZE * (i + 1);
                    write(offset, e.to_raw().as_bytes());
                }
            }
            NodeEntries::Index(entries) => {
                for (i, e) in entries.iter().enumerate() {
                    let offset = ENTRY_SIZE * (i + 1);
                    write(offset, RawExtentIdx::new(e.block(), e.leaf()).as_bytes());
                }
            }
        }
    }
}

/// A read-only view of a verified external node under the page lock.
pub(super) struct VerifiedExtentNodeView<'a> {
    entries: VmReader<'a, Infallible>,
    len: usize,
}

impl<'a> VerifiedExtentNodeView<'a> {
    /// Borrows a child node at the `depth` and logical `bounds` specified by its parent.
    ///
    /// Even on a verified page the first key must match `bounds.start`
    /// and every entry must fit within the half-open range.
    #[inline]
    pub(super) fn from_locked_page(
        fs: &Ext4,
        page: &'a LockedCachePage,
        depth: u16,
        bounds: &Range<Iblock>,
    ) -> Result<Self> {
        if !page.is_extent_verified() {
            ExtentNode::read_page(fs, page)?;
        }

        // These constraints belong to the current parent, even on a cache hit.
        let mut entries = page.reader();
        let header = entries.read_val::<RawExtentHeader>()?;
        if header.depth != depth || header.entries == 0 {
            return Err(errno!(EUCLEAN, "invalid extent child depth or entry count"));
        }
        let view = Self {
            entries,
            len: usize::from(header.entries),
        };
        if view.key(0)? != bounds.start {
            return Err(errno!(
                EUCLEAN,
                "extent child first key differs from parent"
            ));
        }
        let last = view.len - 1;
        let outside = if depth == 0 {
            view.extent(last)?.logical_end() > u64::from(bounds.end)
        } else {
            view.key(last)? >= bounds.end
        };
        if outside {
            return Err(errno!(EUCLEAN, "extent node crosses parent bounds"));
        }
        Ok(view)
    }

    #[inline]
    pub(super) fn extent(&self, slot: usize) -> Result<Extent> {
        Extent::try_from(&self.entry::<RawExtent>(slot)?)
    }

    pub(super) fn index(&self, slot: usize) -> Result<ExtentIdx> {
        ExtentIdx::try_from(&self.entry::<RawExtentIdx>(slot)?)
    }

    #[inline]
    pub(super) fn key_or_end(&self, slot: usize, end: Iblock) -> Result<Iblock> {
        if slot < self.len {
            self.key(slot)
        } else {
            Ok(end)
        }
    }

    /// Finds the first entry whose key exceeds `iblock`.
    pub(super) fn upper_bound(&self, iblock: Iblock) -> Result<usize> {
        let (mut lo, mut hi) = (0, self.len);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.key(mid)? <= iblock {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        Ok(lo)
    }

    // Both entry formats start with the logical block number.
    fn key(&self, slot: usize) -> Result<Iblock> {
        self.entry(slot)
    }

    fn entry<T: Pod>(&self, slot: usize) -> Result<T> {
        debug_assert!(slot < self.len);
        Ok(self.entries.clone().skip(slot * ENTRY_SIZE).read_val()?)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod)]
pub(super) struct RawExtentHeader {
    pub(super) magic: u16,
    pub(super) entries: u16,
    pub(super) max: u16,
    pub(super) depth: u16,
    pub(super) generation: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod)]
pub(super) struct RawExtentIdx {
    pub(super) block: u32,
    pub(super) leaf_lo: u32,
    pub(super) leaf_hi: u16,
    pub(super) unused: u16,
}

impl RawExtentIdx {
    pub(super) const fn new(block: Iblock, leaf: Ext4Bid) -> Self {
        Self {
            block,
            leaf_lo: leaf,
            leaf_hi: 0,
            unused: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod)]
pub(super) struct RawExtent {
    pub(super) block: u32,
    pub(super) len: u16,
    pub(super) start_hi: u16,
    pub(super) start_lo: u32,
}

impl RawExtent {
    pub(super) const fn new(block: Iblock, len: u16, start: Ext4Bid) -> Self {
        Self {
            block,
            len,
            start_hi: 0,
            start_lo: start,
        }
    }
}

/// A validated internal-node index entry.
#[derive(Clone, Copy, Debug)]
pub(super) struct ExtentIdx {
    block: Iblock,
    leaf: Ext4Bid,
}

impl TryFrom<&RawExtentIdx> for ExtentIdx {
    type Error = Error;

    fn try_from(raw: &RawExtentIdx) -> Result<Self> {
        if raw.leaf_hi != 0 {
            return Err(errno!(EOPNOTSUPP, "48-bit extent index is unsupported"));
        }
        Ok(Self {
            block: raw.block,
            leaf: raw.leaf_lo,
        })
    }
}

impl ExtentIdx {
    pub(super) const fn new(block: Iblock, leaf: Ext4Bid) -> Self {
        Self { block, leaf }
    }

    pub(super) const fn block(self) -> Iblock {
        self.block
    }

    pub(super) const fn leaf(self) -> Ext4Bid {
        self.leaf
    }
}

/// A validated mapping of a contiguous logical range to physical blocks.
///
/// The logical interval is `[block, block + len)` and maps linearly from
/// `start`. Decoding rejects zero lengths and overflowing physical ranges;
/// an unwritten extent reserves blocks whose contents must read as zeros.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Extent {
    block: Iblock,
    len: u16,
    start: Ext4Bid,
    unwritten: bool,
}

impl TryFrom<&RawExtent> for Extent {
    type Error = Error;

    fn try_from(raw: &RawExtent) -> Result<Self> {
        if raw.len == 0 {
            return Err(errno!(EUCLEAN, "extent has zero length"));
        }
        let unwritten = raw.len > UNWRITTEN_EXTENT_BIAS;
        let len = if unwritten {
            raw.len - UNWRITTEN_EXTENT_BIAS
        } else {
            raw.len
        };
        if raw.start_hi != 0 {
            return Err(errno!(EOPNOTSUPP, "48-bit physical block is unsupported"));
        }
        let physical_end = u64::from(raw.start_lo) + u64::from(len);
        if physical_end > u64::from(u32::MAX) + 1 {
            return Err(errno!(EOVERFLOW, "extent physical range overflows"));
        }
        Ok(Self {
            block: raw.block,
            len,
            start: raw.start_lo,
            unwritten,
        })
    }
}

impl Extent {
    /// Returns the last extent starting at or before the query and the next key.
    pub(super) fn neighbors(entries: &[Self], iblock: Iblock) -> (Option<Self>, Option<Iblock>) {
        let next = entries.partition_point(|e| e.block() <= iblock);
        let prev = next.checked_sub(1).map(|i| entries[i]);
        (prev, entries.get(next).map(|e| e.block()))
    }

    pub(super) const fn new(block: Iblock, len: u16, start: Ext4Bid) -> Self {
        Self {
            block,
            len,
            start,
            unwritten: false,
        }
    }

    pub(super) fn with_unwritten(mut self, unwritten: bool) -> Self {
        debug_assert!(!unwritten || self.len <= MAX_UNWRITTEN_EXTENT_LEN);
        self.unwritten = unwritten;
        self
    }

    pub(super) const fn is_unwritten(self) -> bool {
        self.unwritten
    }

    pub(super) fn slice(self, start: Iblock, end: u64) -> Self {
        Self::new(
            start,
            (end - u64::from(start)) as u16,
            self.physical_block(start),
        )
        .with_unwritten(self.unwritten)
    }

    pub(super) const fn block(self) -> Iblock {
        self.block
    }

    pub(super) const fn logical_end(self) -> u64 {
        self.block as u64 + self.len as u64
    }

    pub(super) const fn covers(self, iblock: Iblock) -> bool {
        iblock >= self.block && (iblock as u64) < self.logical_end()
    }

    pub(super) const fn physical_block(self, iblock: Iblock) -> Ext4Bid {
        self.start + (iblock - self.block)
    }

    pub(super) const fn start(self) -> Ext4Bid {
        self.start
    }

    pub(super) const fn len(self) -> u16 {
        self.len
    }

    pub(super) fn to_raw(self) -> RawExtent {
        RawExtent::new(
            self.block,
            self.len
                + if self.unwritten {
                    UNWRITTEN_EXTENT_BIAS
                } else {
                    0
                },
            self.start,
        )
    }
}
