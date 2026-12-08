#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
profile_setup() {
    "$FS_SUITE_DIR/lib/fs_type" /dev/shm tmpfs || return 1
    fs_allocate_test_dir /dev/shm
}
profile_cleanup() {
    fs_remove_owned_dir "$FS_TEST_DIR"
}
