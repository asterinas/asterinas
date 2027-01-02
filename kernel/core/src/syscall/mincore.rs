// SPDX-License-Identifier: MPL-2.0

use ostd::mm::is_in_user_space;

use super::SyscallReturn;
use crate::prelude::*;

pub(super) fn sys_mincore(
    addr: Vaddr,
    length: usize,
    vec: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    debug!(
        "addr = 0x{:x}, length = {}, vec = 0x{:x}",
        addr, length, vec
    );

    // Reference: <https://man7.org/linux/man-pages/man2/mincore.2.html>.
    if !addr.is_multiple_of(PAGE_SIZE) {
        return Err(errno!(EINVAL, "the address is not page-aligned"));
    }
    if !is_in_user_space(addr, length) {
        return Err(errno!(ENOMEM, "the range is not in the user space"));
    }

    let pages = length.div_ceil(PAGE_SIZE);
    if !is_in_user_space(vec, pages) {
        return Err(errno!(EFAULT, "the vector is not in the user space"));
    }
    if pages == 0 {
        return Ok(SyscallReturn::Return(0));
    }

    let user_space = ctx.user_space();
    let is_fully_mapped = {
        let query = user_space.vmar().query(addr..addr + pages * PAGE_SIZE);
        query.is_fully_mapped()
    };
    if !is_fully_mapped {
        return Err(errno!(ENOMEM, "the range contains unmapped pages"));
    }

    // Asterinas does not swap out pages, so every mapped page is in core.
    let mut writer = user_space.writer(vec, pages)?;
    for _ in 0..pages {
        writer.write_val(&1u8)?;
    }

    Ok(SyscallReturn::Return(0))
}
