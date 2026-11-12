// SPDX-License-Identifier: MPL-2.0

//! Read access to extents before and after mount.

#![short_vis_path::add(ext4)]

use core::cell::RefCell;

use ostd::mm::io::util::HasVmReaderWriter;

use super::node::ExtentNode;
use crate::{
    fs::fs_impls::ext4::{
        block_group::BlockGroup,
        fs::Ext4,
        metadata::{MetadataBackend, MetadataReader},
        prelude::*,
        super_block::SuperBlock,
    },
    vm::page_cache::ErrorRecord,
};

/// Supplies the metadata needed to walk and validate an extent tree.
pub(in ext4) trait ExtentReader: MetadataReader {
    /// Reads a node and validates its physical addresses.
    ///
    /// The caller must check its depth and logical bounds against the parent.
    fn read_node(&self, bid: Ext4Bid) -> Result<ExtentNode>;
}

impl ExtentReader for Ext4 {
    fn read_node(&self, bid: Ext4Bid) -> Result<ExtentNode> {
        ExtentNode::read_page(self, &self.lock_metadata_page(bid)?)
    }
}

/// Reads a stable on-disk extent tree without loading unrelated block groups.
pub(in ext4) struct OnDemandExtentReader<'a> {
    super_block: &'a SuperBlock,
    groups: RefCell<BTreeMap<usize, Arc<BlockGroup>>>,
    metadata_cache: Arc<PageCache>,
    // The page cache holds a weak reference to its backend.
    _backend: Arc<MetadataBackend>,
}

impl<'a> OnDemandExtentReader<'a> {
    pub(in ext4) fn new(
        super_block: &'a SuperBlock,
        device: Arc<dyn AnyBlockDevice>,
    ) -> Result<Self> {
        let backend = Arc::new(MetadataBackend::new(
            device,
            Arc::new(ErrorRecord::default()),
            super_block.total_blocks(),
        ));
        let metadata_cache = Arc::new(PageCache::new_with_backend(
            backend.size_bytes(),
            Arc::downgrade(&backend) as _,
        )?);

        Ok(Self {
            super_block,
            groups: RefCell::default(),
            metadata_cache,
            _backend: backend,
        })
    }
}

impl MetadataReader for OnDemandExtentReader<'_> {
    fn super_block(&self) -> &SuperBlock {
        self.super_block
    }

    fn read_group(&self, index: usize) -> Result<impl Deref<Target = BlockGroup>> {
        if let Some(group) = self.groups.borrow().get(&index) {
            return Ok(group.clone());
        }
        let group = Arc::new(BlockGroup::load(
            index,
            self.super_block,
            self.metadata_cache.clone(),
        )?);
        self.groups.borrow_mut().insert(index, group.clone());
        Ok(group)
    }
}

impl ExtentReader for OnDemandExtentReader<'_> {
    fn read_node(&self, bid: Ext4Bid) -> Result<ExtentNode> {
        // Release the node before validation can read a descriptor or bitmap.
        let node = {
            let page = self.metadata_cache.lock_page(bid as usize)?;
            ExtentNode::decode(page.reader())?
        };
        node.validate_addresses(self)?;
        Ok(node)
    }
}
