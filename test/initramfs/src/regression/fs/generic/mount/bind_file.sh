#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
set -e

file_a="$FS_TEST_DIR/file_a.txt"
file_b="$FS_TEST_DIR/file_b.txt"
mounted=0

cleanup() {
    fs_exit_code=$?
    trap - 0
    if [ "$mounted" -eq 1 ]; then
        if ! umount "$file_b"; then
            echo "ERROR: failed to unmount $file_b" >&2
            exit 1
        fi
    fi
    rm -f "$file_a" "$file_b" || exit 1
    exit "$fs_exit_code"
}
trap cleanup 0
trap 'exit 130' INT
trap 'exit 143' TERM

echo "initial content for file A" > "$file_a"
touch "$file_b"
mount --bind "$file_a" "$file_b"
mounted=1
[ "$(cat "$file_b")" = "initial content for file A" ]
echo "new content written to file B" > "$file_b"
[ "$(cat "$file_a")" = "new content written to file B" ]
