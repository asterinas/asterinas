#!/bin/sh
# SPDX-License-Identifier: MPL-2.0

# A mountpoint directory may exist even when the expected filesystem was not
# mounted. Check the mount table before creating an invocation directory there.
fs_require_mount() {
    fs_mount_path=$1
    fs_mount_type=$2
    if [ ! -r /proc/mounts ] || ! awk -v path="$fs_mount_path" -v type="$fs_mount_type" '
        $2 == path && $3 == type { found = 1 }
        END { exit !found }
    ' /proc/mounts; then
        echo "ERROR: expected $fs_mount_type mounted at $fs_mount_path" >&2
        return 1
    fi
}

fs_allocate_test_dir() {
    fs_parent=$1
    FS_TEST_DIR=$(mktemp -d "$fs_parent/aster-fs-test.XXXXXXXX") || return 1
    export FS_TEST_DIR
    # Permission tests need unprivileged children to traverse the parent.
    if [ "$fs_parent" != /exfat ]; then
        chmod 755 "$FS_TEST_DIR" || return 1
    fi
    TEST_TMPDIR=$FS_TEST_DIR
    export TEST_TMPDIR
}

fs_remove_owned_dir() {
    fs_owned=$1
    [ -n "$fs_owned" ] || return 0
    case "$fs_owned" in
        */aster-fs-test.*|/tmp/aster-fs-scratch.*) ;;
        *)
            echo "ERROR: refusing to remove unrecognized directory: $fs_owned" >&2
            return 1
            ;;
    esac
    [ -d "$fs_owned" ] || return 0
    if [ ! -r /proc/mounts ]; then
        echo "ERROR: cannot verify mounts before removing $fs_owned" >&2
        return 1
    fi
    if awk -v path="$fs_owned" '
        $2 == path || index($2, path "/") == 1 { found = 1 }
        END { exit !found }
    ' /proc/mounts; then
        echo "ERROR: owned directory still contains a mount: $fs_owned" >&2
        return 1
    fi
    rm -rf "$fs_owned"
}
