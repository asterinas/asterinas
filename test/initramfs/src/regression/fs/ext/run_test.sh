#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e
# Keep the same relative binary paths when invoked by fs/run_test.sh or alone.
cd "$(dirname "$0")/.."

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

test_truncate_large() {
    local test_dir="$1"
    local test_file="$2"

    cd "$test_dir"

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

run_test_list() {
    local blocklist="./ext/blocklist.$1"
    test -r "$blocklist"

    while read -r test_name; do
        case "$test_name" in ''|'#'*) continue ;; esac
        if grep -Fqx -- "$test_name" "$blocklist"; then
            continue
        fi
        "./ext/$test_name"
    done < ./ext/tests.list
}

run_ext_suite() {
    local suite_name="$1"
    local source="$2"
    local device="$3"
    local compat has_journal

    mkdir -p /ext-test
    mount --bind "$source" /ext-test

    # HAS_JOURNAL is bit 2 of s_feature_compat at offset 0x5c in the
    # superblock. Read the low byte so this also works on big-endian hosts.
    compat=$(od -An -tu1 -j $((1024 + 0x5c)) -N1 "$device")
    test -n "$compat"
    has_journal=$(((compat >> 2) & 1))
    echo "Start $suite_name EXT tests (journal=$has_journal)......"
    test_truncate_large /ext-test matrix_big_file.txt
    EXT_HAS_JOURNAL=$has_journal run_test_list "$suite_name"
    SYNC_TEST_ROOT=/ext-test ./fdatasync/fdatasync
    EXT_REMOUNT_PHASE=prepare ./ext/remount
    umount /ext-test
    sync
    umount "$source"
    mount -t "$suite_name" "$device" "$source"
    mount --bind "$source" /ext-test
    EXT_REMOUNT_PHASE=verify ./ext/remount
    umount /ext-test
    echo "All $suite_name EXT tests and remount passed."
}

run_ext_suite ext2 /ext2 /dev/vda
./ext/shared_block_device

mkdir -p /ext4
mount -t ext4 /dev/vdd /ext4
run_ext_suite ext4 /ext4 /dev/vdd
umount /ext4
echo "All EXT regression tests passed."
