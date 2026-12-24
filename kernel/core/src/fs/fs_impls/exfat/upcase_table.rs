// SPDX-License-Identifier: MPL-2.0

#![expect(dead_code)]

use align_ext::AlignExt;

use super::{
    constants::UNICODE_SIZE,
    dentry::{ExfatUpcaseDentry, UTF16Char},
    fat::ExfatChain,
    fs::ExfatFs,
    utils::calc_checksum_32,
};
use crate::{fs::exfat::fat::FatChainFlags, prelude::*};

const UPCASE_MANDATORY_SIZE: usize = 128;

// Each of the 65,536 UTF-16 code units has one two-byte mapping.
fn valid_upcase_size(size: u64) -> bool {
    let min = (UPCASE_MANDATORY_SIZE * UNICODE_SIZE) as u64;
    let max = (u16::MAX as u64 + 1) * UNICODE_SIZE as u64;
    (min..=max).contains(&size) && size.is_multiple_of(UNICODE_SIZE as u64)
}

#[derive(Debug)]
pub(super) struct ExfatUpcaseTable {
    upcase_table: [u16; UPCASE_MANDATORY_SIZE],
    fs: Weak<ExfatFs>,
}

impl ExfatUpcaseTable {
    pub(super) fn empty() -> Self {
        Self {
            upcase_table: [0; UPCASE_MANDATORY_SIZE],
            fs: Weak::default(),
        }
    }

    pub(super) fn load_table_from_dentry(
        fs_weak: Weak<ExfatFs>,
        dentry: &ExfatUpcaseDentry,
    ) -> Result<Self> {
        if !valid_upcase_size(dentry.size) {
            return Err(errno!(EINVAL, "invalid upcase table size"));
        }

        let fs = fs_weak.upgrade().unwrap();
        let num_clusters = (dentry.size as usize).align_up(fs.cluster_size()) / fs.cluster_size();
        let chain = ExfatChain::new(
            fs_weak.clone(),
            dentry.start_cluster,
            Some(num_clusters as u32),
            FatChainFlags::ALLOC_POSSIBLE,
        )?;

        let mut buf = vec![0; dentry.size as usize];
        fs.read_meta_at(chain.physical_cluster_start_offset(), &mut buf)?;

        if dentry.checksum != calc_checksum_32(&buf) {
            return Err(errno!(EINVAL, "invalid checksum"));
        }

        let mut res = ExfatUpcaseTable {
            upcase_table: [0; UPCASE_MANDATORY_SIZE],
            fs: fs_weak,
        };

        for i in 0..UPCASE_MANDATORY_SIZE {
            res.upcase_table[i] = (buf[2 * i] as u16) | ((buf[2 * i + 1] as u16) << 8);
        }

        Ok(res)
    }

    pub(super) fn str_to_upcase(&self, value: &str) -> Result<String> {
        // TODO: use upcase table
        Ok(value.to_uppercase())
    }

    pub(super) fn slice_to_upcase(&self, buf: &mut [UTF16Char]) -> Result<()> {
        for value in buf {
            *value = self.char_to_upcase(*value)?;
        }
        Ok(())
    }

    pub(super) fn char_to_upcase(&self, value: UTF16Char) -> Result<UTF16Char> {
        if (value as usize) < UPCASE_MANDATORY_SIZE {
            Ok(self.upcase_table[value as usize])
        } else {
            Ok(value)
        }
    }
}
