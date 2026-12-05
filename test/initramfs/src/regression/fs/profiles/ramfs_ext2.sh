#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
profile_setup() {
    FS_AUX_DIR=
    "$FS_SUITE_DIR/lib/fs_type" /tmp ramfs || return 1
    fs_require_mount /ext2 ext2 || return 1
    fs_allocate_test_dir /tmp || return 1
    FS_AUX_DIR=$(mktemp -d /ext2/aster-fs-test.XXXXXXXX) || return 1
    export FS_AUX_DIR
    chmod 755 "$FS_AUX_DIR"
}
profile_cleanup() {
    fs_result=0
    fs_remove_owned_dir "$FS_AUX_DIR" || fs_result=1
    fs_remove_owned_dir "$FS_TEST_DIR" || fs_result=1
    return "$fs_result"
}
