#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e

check_file_size() {
    local file_name="$1"
    local expected_size="$2"

    if [ ! -f "$file_name" ]; then
        echo "Error: File does not exist."
        return 1
    fi

    actual_size=$(du -b "$file_name" | cut -f1)

    if [ "$actual_size" -eq "$expected_size" ]; then
        return 0
    else
        echo "Error: File size is incorrect: expected ${expected_size}, but got ${actual_size}."
        return 1
    fi
}

test_ext2() {
    local ext2_dir="$1"
    local test_file="$2"

    cd ${ext2_dir}

    # Test case for the big file feature
    for i in $(seq 1 10); do
        truncate -s 500M ${test_file}
        check_file_size ${test_file} $((500 * 1024 * 1024))
        truncate -s 2K ${test_file}
        check_file_size ${test_file} $((2 * 1024))
    done

    # Clean up
    rm -f ${test_file}
    sync
    cd -
}

test_fdatasync() {
    ./fdatasync/fdatasync /
    rm -f /test_fdatasync.txt
    ./fdatasync/fdatasync /ext2
    rm -f /ext2/test_fdatasync.txt
    ./fdatasync/fdatasync /exfat
    rm -f /exfat/test_fdatasync.txt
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

echo "Start ext2 fs test......"
test_ext2 "/ext2" "test_file.txt"
./ext2/fallocate
./ext2/file_io
./ext2/mknod
./ext2/namei
./ext2/open_dir
./ext2/open_unlink
./ext2/permissions
./ext2/preadv_short_read
./ext2/readdir
./ext2/rename
./ext2/rmdir
./ext2/shared_block_device
./ext2/short_rw
./ext2/sparse
./ext2/sticky
./ext2/symlink
./ext2/unix_socket
./ext2/xattr
echo "All ext2 fs test passed."

echo "Start fdatasync test......"
test_fdatasync
echo "All fdatasync test passed."

echo "Start mount bind file test......"
test_mount_bind_file
echo "All mount bind file test passed."

TEST_TMPDIR=/tmp TEST_DIRECT=0 ./empty_write/empty_write
TEST_TMPDIR=/exfat TEST_DIRECT=0 ./empty_write/empty_write
TEST_TMPDIR=/exfat TEST_DIRECT=1 ./empty_write/empty_write
TEST_TMPDIR=/ext2 TEST_DIRECT=0 ./empty_write/empty_write
TEST_TMPDIR=/ext2 TEST_DIRECT=1 ./empty_write/empty_write

./exfat/read_eof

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

if [ "$(uname -m)" = "x86_64" ]; then
    echo "Start squashfs fs test......"
    ./squashfs/sqfs_read
    ./squashfs/sqfs_extended
fi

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
