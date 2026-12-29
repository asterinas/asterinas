#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e

test_fdatasync_other_filesystems() {
    SYNC_TEST_ROOT=/ ./fdatasync/fdatasync
    SYNC_TEST_ROOT=/exfat ./fdatasync/fdatasync
}

test_mount_bind_file() {
    local file_a="/file_a.txt"
    local file_b="/file_b.txt"
    local content_a="initial content for file A"
    local content_b_new="new content written to file B"

    echo "$content_a" > "$file_a"
    touch "$file_b"

    mount --bind "$file_a" "$file_b"

    # Read from file_b and check if it matches file_a's content
    if [ "$(cat "$file_b")" != "$content_a" ]; then
        echo "Error: Read from bind-mounted file failed. Content mismatch."
        umount "$file_b"
        rm -f "$file_a" "$file_b"
        return 1
    fi

    echo "$content_b_new" > "$file_b"

    # Check if file_a's content is updated
    if [ "$(cat "$file_a")" != "$content_b_new" ]; then
        echo "Error: Write to bind-mounted file did not affect the source file."
        umount "$file_b"
        rm -f "$file_a" "$file_b"
        return 1
    fi

    umount "$file_b"
    rm -f "$file_a" "$file_b"
}

./ext/run_test.sh

echo "Start fdatasync test......"
test_fdatasync_other_filesystems
echo "All fdatasync test passed."

echo "Start mount bind file test......"
test_mount_bind_file
echo "All mount bind file test passed."

TEST_TMPDIR=/tmp TEST_DIRECT=0 ./empty_write/empty_write
TEST_TMPDIR=/exfat TEST_DIRECT=0 ./empty_write/empty_write
TEST_TMPDIR=/exfat TEST_DIRECT=1 ./empty_write/empty_write
TEST_TMPDIR=/ext2 TEST_DIRECT=0 ./empty_write/empty_write
TEST_TMPDIR=/ext2 TEST_DIRECT=1 ./empty_write/empty_write

./exfat/file_io
./exfat/namei
./exfat/permissions
./exfat/read_eof
./exfat/utimensat

./getcwd/getcwd

./inotify/inotify_align
./inotify/inotify_close
./inotify/inotify_o_path
./inotify/inotify_poll
./inotify/inotify_unlink

./isolation/chroot
./isolation/pivot_root

TEST_TMPDIR=/tmp ./link/link_unlinked
TEST_TMPDIR=/ext2 ./link/link_unlinked

./mount/anonymous_bind
./mount/listmount
./mount/mount_api
./mount/mount_capability
./mount/mount_flag_enforcement
./mount/mount_move
./mount/mount_propagation
./mount/mount_readonly

TEST_TMPDIR=/tmp ./name_max/name_max
TEST_TMPDIR=/ext2 ./name_max/name_max

./overlayfs/lchown_lower_symlink
./overlayfs/link_lower_file
./overlayfs/mknod_whiteout_rejected
./overlayfs/nested_metacopy_redirect
./overlayfs/opaque_redirect
./overlayfs/ovl_test
./overlayfs/readdir_small_buffer
./overlayfs/redirect_metacopy
./overlayfs/rmdir_lower_only_nonempty
./overlayfs/sparse_copyup_consistency
./overlayfs/xino_dino_identity

./procfs/dentry_cache
./procfs/fd
./procfs/getdents
./procfs/mounts
./procfs/mountstats
./procfs/pid_mem
./procfs/proc_fd_open_fifo_after_setid
./procfs/proc_sys_kernel
./procfs/tid

./pseudofs/fallocate
./pseudofs/memfd_access_err
./pseudofs/memfd_create
./pseudofs/pseudo_dentry
./pseudofs/pseudo_dev_id
./pseudofs/pseudo_inode
./pseudofs/pseudo_mount

./ramfs/fallocate
./ramfs/read_eof
./ramfs/read_truncate_race
./ramfs/readdir

./rename/permission
./rename/same_inode
TEST_TMPDIR=/tmp ./rename/replaced_link_count
TEST_TMPDIR=/ext2 ./rename/replaced_link_count

./statx/btime

./symlink/symlink

./sync/sync

if [ "$(uname -m)" = "x86_64" ]; then
    ./sysfs/device/run_test.sh
fi

./tmpfile/tmpfile

./utimensat/utimensat
