// SPDX-License-Identifier: MPL-2.0

use ostd::prelude::*;

use super::{Errno, ProgramHeader64, check_program_header_alignment};

#[ktest]
fn program_header_table_alignment() {
    let alignment = align_of::<ProgramHeader64>();
    let storage = [0u8; 2 * align_of::<ProgramHeader64>()];
    let start = storage.as_ptr().align_offset(alignment);
    for offset in 0..alignment {
        let result = check_program_header_alignment(&storage[start + offset..]);
        if offset == 0 {
            assert!(result.is_ok());
        } else {
            assert_eq!(result.unwrap_err().error(), Errno::ENOEXEC);
        }
    }
}
