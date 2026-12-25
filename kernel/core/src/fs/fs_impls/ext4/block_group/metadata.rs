// SPDX-License-Identifier: MPL-2.0

#![short_vis_path::add(ext4)]

use super::descriptor::{BlockGroupDesc, RawBlockGroup};
use crate::{
    fs::{
        ext4::{journal::MetadataUpdate, prelude::*},
        utils::{BitmapState, IdBitmap},
    },
    vm::page_cache::LockedCachePage,
};

/// Allocation state protected by the group lock.
///
/// Each bitmap keeps its search state here and its bits in a metadata page.
/// The descriptor counts include pending frees, so the free count can exceed
/// the number of blocks available to a new allocation.
#[derive(Debug)]
pub(in ext4) struct BlockGroupMetadata {
    pub(in ext4) desc: Dirty<BlockGroupDesc>,
    pub(super) block_bitmap: Dirty<BitmapState>,
    pub(super) inode_bitmap: Dirty<BitmapState>,
    /// Disjoint ranges of clear bits awaiting journal commit or cache invalidation.
    /// Each key is the first group-relative bit and its value is the exclusive end.
    pub(super) pending_frees: BTreeMap<u16, u16>,
}

impl BlockGroupMetadata {
    /// Stages the allocation counts for `group_idx` in the primary descriptor table.
    ///
    /// The counts must join the transaction that changed the bitmaps. Without
    /// a journal, the bitmaps must reach disk first and the descriptor stays
    /// dirty until the primary table write succeeds.
    pub(super) fn stage(
        &mut self,
        update: &mut MetadataUpdate<'_>,
        group_idx: usize,
    ) -> Result<()> {
        if !self.desc.is_dirty() {
            return Ok(());
        }
        let desc = *self.desc;
        if !update.is_journaled() {
            self.block_bitmap.sync(update, desc.block_bitmap_bid)?;
            self.inode_bitmap.sync(update, desc.inode_bitmap_bid)?;
        }

        // Preserve unmodeled flags and reserved fields in the descriptor.
        let byte = group_idx * size_of::<RawBlockGroup>();
        let gdt = update.fs.super_block().group_descriptors_bid(0);
        let counts = core::mem::offset_of!(RawBlockGroup, free_blocks_count)
            ..core::mem::offset_of!(RawBlockGroup, pad);
        update.write_bytes(
            gdt + (byte / BLOCK_SIZE) as u32,
            byte % BLOCK_SIZE + counts.start,
            &RawBlockGroup::from(desc).as_bytes()[counts],
        )?;
        if update.is_journaled() {
            self.desc.clear_dirty();
        }
        Ok(())
    }
}

impl Dirty<BitmapState> {
    /// Grants write access before changing either the bitmap or its search state.
    pub(super) fn edit<R>(
        &mut self,
        update: &mut MetadataUpdate<'_>,
        page: &LockedCachePage,
        edit_fn: impl FnOnce(&mut IdBitmap<'_, &mut BitmapState>) -> R,
    ) -> Result<R> {
        let journaled = update.is_journaled();
        update.edit(page, |page| {
            let result = edit_fn(&mut self.bitmap_mut(page));
            // Only unjournaled bitmaps need explicit writeback at group sync.
            if journaled {
                self.clear_dirty();
            } else {
                page.set_managed_dirty();
            }
            result
        })
    }

    fn sync(&mut self, update: &MetadataUpdate<'_>, bid: Ext4Bid) -> Result<()> {
        if self.is_dirty() {
            update.fs.write_metadata_pages(core::iter::once(bid))?;
            self.clear_dirty();
        }
        Ok(())
    }
}
