#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

# Prepare erofstest materials on the host.
set -eu

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ] || [ -z "${1:-}" ]; then
    echo "Usage: $0 OUTPUT [SELECTOR]" >&2
    exit 2
fi
if [ "$#" -eq 2 ]; then
    CONFORMANCE_TEST_SELECTOR=$2
fi

# Keep host preparation separate from the guest work directory.
CONFORMANCE_TEST_WORKDIR=${TMPDIR:-/tmp}
. "$(dirname "$0")/common.sh"

may_have_mounts=0

# Clean up preparation files on exit.
# Keep the work directory for inspection if preparation fails after a test starts.
cleanup_prepare()
{
    result=$?
    trap - EXIT
    if [ "$result" -ne 0 ] && [ "$may_have_mounts" -ne 0 ]; then
        echo "erofstest preparation failed; retained work directory: $EROFSTEST_WORK_DIR" >&2
    else
        rm -rf "$EROFSTEST_WORK_DIR"
    fi
    exit "$result"
}
trap cleanup_prepare EXIT
trap 'exit 1' HUP INT QUIT TERM

output=$(realpath -m "$1")
if [ -d "$output" ]; then
    echo "erofstest output must be a file, not a directory: $output" >&2
    exit 2
fi
select_tests

export FSCK_EROFS_PROG="$EROFSTEST_DIR/bin/fsck.erofs"
export DUMP_EROFS_PROG="$EROFSTEST_DIR/bin/dump.erofs"
export MKFS_OPTIONS=-b4096

export RESULT_DIR="$EROFSTEST_WORK_DIR/results"
export SCRATCH_DEV="$EROFSTEST_WORK_DIR/scratch.img"
export SCRATCH2_DEV="$EROFSTEST_WORK_DIR/scratch2.img"
export SCRATCH_MNT="$EROFSTEST_WORK_DIR/scratch"
export SCRATCH2_MNT="$EROFSTEST_WORK_DIR/scratch2"
mkdir -p "$EROFSTEST_WORK_DIR/materials" "$RESULT_DIR/erofs" "$SCRATCH_MNT" "$SCRATCH2_MNT"

# Collect the materials each upstream test needs for its guest checks.
while IFS= read -r test_name; do
    seq=${test_name#erofs/}
    export EROFSTEST_TMP="$EROFSTEST_WORK_DIR/tmp-$seq"
    case_dir="$EROFSTEST_WORK_DIR/materials/$seq"
    echo "Preparing $test_name..."
    may_have_mounts=1
    set +e
    (cd "$srcdir" && bash "$test_name" --prepare "$case_dir")
    status=$?
    set -e
    if [ "$status" -eq "$SKIP_EXIT_STATUS" ]; then
        # Carry the upstream skip reason to the guest with this case's materials.
        cp "$RESULT_DIR/$test_name.notrun" "$case_dir/prepare.notrun"
    elif [ "$status" -ne 0 ]; then
        for suffix in full notrun; do
            failure_log="$RESULT_DIR/$test_name.$suffix"
            [ ! -s "$failure_log" ] || cat "$failure_log" >&2
        done
        exit "$status"
    fi
    cp "$RESULT_DIR/$test_name.full" "$case_dir/prepare.full"
done <"$SELECTED_TESTS"

# Package the prepared materials for the guest.
mkdir -p "$(dirname "$output")"
tar --format=gnu -cf "$output" -C "$EROFSTEST_WORK_DIR/materials" .
