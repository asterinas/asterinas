#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
profile_setup() {
    fs_require_mount /exfat exfat || return 1
    fs_allocate_test_dir /exfat
}
profile_cleanup() {
    fs_remove_owned_dir "$FS_TEST_DIR"
}
