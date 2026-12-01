// SPDX-License-Identifier: MPL-2.0

use core::ops::Range;

use align_ext::AlignExt;

use super::SyscallReturn;
use crate::{
    fs::file::SyncMode,
    prelude::*,
    vm::vmar::{VMAR_CAP_ADDR, Vmar},
};

pub(super) fn sys_msync(
    addr: Vaddr,
    len: usize,
    flag: i32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let flags = MsyncFlags::from_bits(flag).ok_or_else(|| errno!(EINVAL, "invalid flags"))?;
    debug!("addr = 0x{:x}, len = {}, flags = {:?}", addr, len, flags);

    if flags.contains(MsyncFlags::MS_ASYNC | MsyncFlags::MS_SYNC) {
        return Err(errno!(
            EINVAL,
            "MS_ASYNC and MS_SYNC cannot be specified together"
        ));
    }

    if !addr.is_multiple_of(PAGE_SIZE) {
        return Err(errno!(EINVAL, "the mapping address is not aligned"));
    }
    if len == 0 {
        return Ok(SyscallReturn::Return(0));
    }
    if VMAR_CAP_ADDR.checked_sub(addr).is_none_or(|gap| gap < len) {
        // FIXME: Linux returns `ENOMEM` if `(addr + len).align_up(PAGE_SIZE)` overflows. Here, we
        // perform a stricter validation.
        return Err(errno!(ENOMEM, "the mapping range is not in userspace"));
    }
    let addr_range = addr..(addr + len).align_up(PAGE_SIZE);

    let user_space = ctx.user_space();
    sync_mappings(user_space.vmar(), addr_range, flags)?;

    Ok(SyscallReturn::Return(0))
}

fn sync_mappings(vmar: &Vmar, addr_range: Range<Vaddr>, flags: MsyncFlags) -> Result<()> {
    let query_guard = vmar.query(addr_range);

    // Check if the range is fully mapped.
    if !query_guard.is_fully_mapped() {
        return Err(errno!(
            ENOMEM,
            "the range contains pages that are not mapped"
        ));
    }

    // Linux's MS_ASYNC (also the default) neither starts I/O nor consumes errors.
    // Reference: <https://github.com/torvalds/linux/blob/v6.12/mm/msync.c#L17-L30>.
    if !flags.contains(MsyncFlags::MS_SYNC) {
        return Ok(());
    }

    // Use the original open description so msync and fsync share error consumption.
    // Private mappings do not write back to their files.
    let files = query_guard
        .iter()
        .filter(|mapping| mapping.is_shared())
        .filter_map(|mapping| mapping.file().cloned())
        .collect::<Vec<_>>();
    // Keep the files alive without blocking concurrent mapping changes during I/O.
    drop(query_guard);

    for file in files {
        // TODO: Sync only the mapped range instead of the whole file.
        file.sync(SyncMode::Data)?;
    }

    Ok(())
}

bitflags! {
    /// Flags for `msync`.
    ///
    /// Reference: <https://elixir.bootlin.com/linux/v6.15.1/source/include/uapi/asm-generic/mman-common.h#L42>.
    #[derive(Clone, Copy, Debug)]
    struct MsyncFlags: i32 {
        /// Performs `msync` asynchronously.
        const MS_ASYNC      = 0x01;
        /// Invalidates cache so that other processes mapping the same file
        /// will immediately see the changes after this `msync` call.
        ///
        /// Should be a no-op since we use the same page cache for all processes.
        const MS_INVALIDATE = 0x02;
        /// Performs `msync` synchronously.
        const MS_SYNC       = 0x04;
    }
}
