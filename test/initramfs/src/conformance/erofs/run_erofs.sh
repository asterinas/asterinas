#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

# Run EROFS conformance checks in the guest using prepared materials.
set -eu

if [ "$#" -ne 0 ]; then
    echo "Usage: $0" >&2
    exit 2
fi
. "$(dirname "$0")/common.sh"

# Use the guest work directory for upstream logs and mount points.
export RESULT_DIR="$CONFORMANCE_TEST_WORKDIR/erofs-results"
export SCRATCH_MNT="$CONFORMANCE_TEST_WORKDIR/erofstest/scratch"
export SCRATCH2_MNT="$CONFORMANCE_TEST_WORKDIR/erofstest/scratch2"

# QEMU provides a materials disk and two writable scratch disks.
EROFS_MATERIALS_DEV=/dev/vde
EROFS_SCRATCH_DEV=/dev/vdf
EROFS_SCRATCH2_DEV=/dev/vdg
export SCRATCH_DEV="$EROFS_SCRATCH_DEV"
export SCRATCH2_DEV="$EROFS_SCRATCH2_DEV"
EROFS_MATERIALS="$EROFS_WORK_DIR/materials"

# Check whether $1 names a block device; exit with status 2 otherwise.
require_erofs_device()
{
    if [ ! -b "$1" ]; then
        echo "EROFS test device is missing: $1" >&2
        exit 2
    fi
}

# Return 0 for a mounted scratch directory and 1 for an unmounted directory.
# Query errors end the runner with exit status 1.
is_scratch_mounted()
{
    mount_status=0
    mountpoint -q "$1" || mount_status=$?
    # mountpoint(1) returns 32 for a path that is not a mount point.
    case "$mount_status" in
        0) return 0 ;;
        32) return 1 ;;
        *)
            echo "EROFS scratch mount query failed: $1 (exit $mount_status)" >&2
            exit 1
            ;;
    esac
}

# Remove per-run materials and temporary files on exit.
cleanup_runner()
{
    result=$?
    trap - EXIT
    rm -rf "$EROFS_WORK_DIR"
    exit "$result"
}
trap cleanup_runner EXIT
trap 'exit 1' HUP INT QUIT TERM

# Resolve the selector into the case list at $SELECTED_TESTS.
select_erofs_tests

# Unpack the host archive into per-case material directories.
require_erofs_device "$EROFS_MATERIALS_DEV"
mkdir -p "$EROFS_MATERIALS"
tar -xf "$EROFS_MATERIALS_DEV" -C "$EROFS_MATERIALS"

rm -rf "$RESULT_DIR"
mkdir -p "$RESULT_DIR/erofs" "$SCRATCH_MNT" "$SCRATCH2_MNT"

# Unmount scratch directories before the first case.
for mount_dir in "$SCRATCH_MNT" "$SCRATCH2_MNT"; do
    if is_scratch_mounted "$mount_dir"; then
        umount "$mount_dir"
    fi
done

require_erofs_device "$EROFS_SCRATCH_DEV"

failed_count=0
passed_count=0
skipped_count=0
while IFS= read -r test_name; do
    export EROFS_TEST_TMP="$EROFS_WORK_DIR/tmp-${test_name#erofs/}"
    case_dir="$EROFS_MATERIALS/${test_name#erofs/}"
    echo "Running $test_name..."
    if [ -f "$case_dir/prepare.notrun" ]; then
        # Report host skips through the same results and logs as guest skips.
        cp "$case_dir/prepare.notrun" "$RESULT_DIR/$test_name.notrun"
        cp "$case_dir/prepare.full" "$RESULT_DIR/$test_name.full"
        status=$SKIP_EXIT_STATUS
    else
        # Run from the upstream tests directory and collect the case's exit status.
        set +e
        (cd "$srcdir" && bash "$test_name" --check "$case_dir")
        status=$?
        set -e
    fi
    case "$status" in
        0)
            echo "PASS: $test_name"
            passed_count=$((passed_count + 1))
            ;;
        "$SKIP_EXIT_STATUS")
            echo "SKIP: $test_name"
            skipped_count=$((skipped_count + 1))
            ;;
        *)
            echo "FAIL: $test_name (exit $status)" >&2
            failed_count=$((failed_count + 1))
            ;;
    esac

    # Print the upstream skip, execution, and output comparison logs.
    for suffix in notrun full out.bad; do
        log="$RESULT_DIR/$test_name.$suffix"
        if [ -s "$log" ]; then
            echo "--- $test_name.$suffix ---"
            cat "$log"
        fi
    done

    # Check mounts after printing logs so cleanup errors remain visible.
    for mount_dir in "$SCRATCH_MNT" "$SCRATCH2_MNT"; do
        if is_scratch_mounted "$mount_dir"; then
            echo "EROFS scratch cleanup failed: $mount_dir" >&2
            exit 1
        fi
    done
done <"$SELECTED_TESTS"

# Match upstream: skipped cases do not count as failures.
echo "EROFS results: $passed_count passed, $skipped_count skipped, $failed_count failed."
[ "$failed_count" -eq 0 ]
