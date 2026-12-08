#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
profile_setup() {
    fs_require_mount /ext2 ext2 || return 1
    fs_allocate_test_dir /ext2
}
profile_cleanup() {
    fs_remove_owned_dir "$FS_TEST_DIR"
}
