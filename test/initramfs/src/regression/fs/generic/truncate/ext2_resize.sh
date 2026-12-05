#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
set -e

test_file="$FS_TEST_DIR/test_file.txt"
trap 'rm -f "$test_file"' 0

for i in $(seq 1 10); do
    truncate -s 500M "$test_file"
    actual_size=$(du -b "$test_file" | cut -f1)
    [ "$actual_size" -eq $((500 * 1024 * 1024)) ]
    truncate -s 2K "$test_file"
    actual_size=$(du -b "$test_file" | cut -f1)
    [ "$actual_size" -eq $((2 * 1024)) ]
done
sync
