// SPDX-License-Identifier: MPL-2.0

//! The shared securityfs mount instance.

use aster_systree::SysNode;
use spin::Once;

use super::{inode::SecurityFsInode, node::SecurityRootNode};
use crate::{
    fs::{
        pseudofs::AnonDeviceId,
        utils::{self, systree_inode::SysTreeInodeTy},
        vfs::{
            file_system::{FileSystem, FsEventSubscriberStats, SuperBlock},
            inode::Inode,
            registry::{FsCreationCtx, FsProperties, FsType},
        },
    },
    prelude::*,
};

/// The securityfs filesystem instance.
#[derive(Debug)]
pub(super) struct SecurityFs {
    _anon_device_id: AnonDeviceId,
    sb: SuperBlock,
    root: Arc<dyn Inode>,
    fs_event_subscriber_stats: FsEventSubscriberStats,
}

// Reference: <https://elixir.bootlin.com/linux/v6.16/source/include/uapi/linux/magic.h#L14>.
const MAGIC_NUMBER: u64 = 0x73636673;
const BLOCK_SIZE: usize = 4096;

impl SecurityFs {
    pub(super) fn singleton() -> &'static Arc<Self> {
        static SINGLETON: Once<Arc<SecurityFs>> = Once::new();

        SINGLETON.call_once(Self::new)
    }

    fn new() -> Arc<Self> {
        let anon_device_id = AnonDeviceId::acquire().unwrap();
        let sb = SuperBlock::new(
            MAGIC_NUMBER,
            BLOCK_SIZE,
            utils::NAME_MAX,
            anon_device_id.id(),
        );
        let root = SecurityFsInode::new_root(SecurityRootNode::singleton().clone(), &sb);

        Arc::new(Self {
            _anon_device_id: anon_device_id,
            sb,
            root,
            fs_event_subscriber_stats: FsEventSubscriberStats::new(),
        })
    }
}

impl FileSystem for SecurityFs {
    fn name(&self) -> &'static str {
        "securityfs"
    }

    fn sync(&self) -> Result<()> {
        Ok(())
    }

    fn root_inode(&self) -> Arc<dyn Inode> {
        self.root.clone()
    }

    fn sb(&self) -> SuperBlock {
        self.sb.clone()
    }

    fn max_name_len(&self) -> usize {
        self.sb.namelen
    }

    fn fs_event_subscriber_stats(&self) -> &FsEventSubscriberStats {
        &self.fs_event_subscriber_stats
    }
}

pub(super) struct SecurityFsType;

impl FsType for SecurityFsType {
    type Key = ();

    fn name(&self) -> &'static str {
        "securityfs"
    }

    fn properties(&self) -> FsProperties {
        FsProperties::empty()
    }

    fn create(&self, _fs_creation_ctx: &mut FsCreationCtx) -> Result<Arc<dyn FileSystem>> {
        // Like Linux securityfs, every mount shares the same global superblock and hierarchy.
        Ok(SecurityFs::singleton().clone())
    }

    fn sysnode(&self) -> Option<Arc<dyn SysNode>> {
        None
    }
}
