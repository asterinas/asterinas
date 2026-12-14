#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

# Shared environment and selection for the host and guest entry points.
export PATH=__RUNTIME_PATH__
export LC_ALL=C
umask 022

EROFSTEST_DIR=$(cd "$(dirname "$0")" && pwd)
CONFORMANCE_TEST_WORKDIR=${CONFORMANCE_TEST_WORKDIR:-/tmp}
CONFORMANCE_TEST_SELECTOR=${CONFORMANCE_TEST_SELECTOR:-}

# Upstream tests use exit status 77 for skipped cases.
SKIP_EXIT_STATUS=77

# Validate the work directory before creating it.
case "$CONFORMANCE_TEST_WORKDIR" in
    /*) ;;
    *)
        echo "erofstest work directory must be an absolute path: $CONFORMANCE_TEST_WORKDIR" >&2
        exit 2
        ;;
esac
CONFORMANCE_TEST_WORKDIR=$(realpath -m "$CONFORMANCE_TEST_WORKDIR")
# Upstream helpers interpolate these paths into eval commands.
case "$CONFORMANCE_TEST_WORKDIR" in
    *[!a-zA-Z0-9_./-]*)
        echo "erofstest work directory contains unsupported characters: $CONFORMANCE_TEST_WORKDIR" >&2
        exit 2
        ;;
esac
if [ "$CONFORMANCE_TEST_WORKDIR" = / ]; then
    echo "erofstest work directory must not be the root directory" >&2
    exit 2
fi
mkdir -p "$CONFORMANCE_TEST_WORKDIR"

# Configure the environment expected by the upstream tests.
export FSTYP=erofs
export EROFSTEST_PHASE_HELPER="$EROFSTEST_DIR/phase.sh"
export srcdir="$EROFSTEST_DIR/upstream/tests"
export MKFS_EROFS_PROG="$EROFSTEST_DIR/bin/mkfs.erofs"
export FSSUM_PROG="$EROFSTEST_DIR/bin/fssum"
export lz4_on=1 lz4hc_on=1 lzma_on=1 deflate_on=1 zstd_on=1

EROFSTEST_WORK_DIR=$(mktemp -d "$CONFORMANCE_TEST_WORKDIR/erofstest-run.XXXXXX")
export TMPDIR="$EROFSTEST_WORK_DIR"

# Resolve CONFORMANCE_TEST_SELECTOR against run.list.
# Write selected names to a file and set its path in global SELECTED_TESTS.
select_tests()
{
    requested_tests="$EROFSTEST_WORK_DIR/requested"
    SELECTED_TESTS="$EROFSTEST_WORK_DIR/selected"
    supported_tests="$EROFSTEST_WORK_DIR/supported"
    touch "$SELECTED_TESTS" "$supported_tests"

    # Read the supported test names from the run list.
    runlist_file="$EROFSTEST_DIR/run.list"
    while IFS= read -r test_name || [ -n "$test_name" ]; do
        test_name=${test_name%%#*}
        test_name=$(trim_whitespace "$test_name")
        [ -z "$test_name" ] && continue
        printf '%s\n' "$test_name" >>"$supported_tests"
    done <"$runlist_file"

    # Use the explicit selector, or select the full supported list.
    if [ -n "$CONFORMANCE_TEST_SELECTOR" ]; then
        printf '%s\n' "$CONFORMANCE_TEST_SELECTOR" | tr ',' '\n' >"$requested_tests"
    else
        cp "$supported_tests" "$requested_tests"
    fi

    # Validate each requested name before adding it to the selected list.
    selected_count=0
    has_invalid_selector=0
    while IFS= read -r test_name || [ -n "$test_name" ]; do
        test_name=$(trim_whitespace "$test_name")
        [ -z "$test_name" ] && continue
        case "$test_name" in
            [0-9][0-9][0-9]) test_name="erofs/$test_name" ;;
        esac
        case "$test_name" in
            erofs/[0-9][0-9][0-9]) ;;
            *)
                echo "invalid erofstest selector: $test_name" >&2
                has_invalid_selector=1
                continue
                ;;
        esac
        if [ ! -f "$EROFSTEST_DIR/upstream/tests/$test_name" ]; then
            echo "unknown erofstest case: $test_name" >&2
            has_invalid_selector=1
            continue
        fi
        if ! grep -Fxq "$test_name" "$supported_tests"; then
            echo "unsupported erofstest case (not enabled in run.list): $test_name" >&2
            has_invalid_selector=1
            continue
        fi
        printf '%s\n' "$test_name" >>"$SELECTED_TESTS"
        selected_count=$((selected_count + 1))
    done <"$requested_tests"

    if [ -n "$CONFORMANCE_TEST_SELECTOR" ]; then
        sort -u -o "$SELECTED_TESTS" "$SELECTED_TESTS"
    fi

    if [ "$selected_count" -eq 0 ] && [ "$has_invalid_selector" -eq 0 ]; then
        echo "erofstest selector contains no test names" >&2
    fi
    if [ "$selected_count" -eq 0 ] || [ "$has_invalid_selector" -ne 0 ]; then
        exit 2
    fi
}

# Print the argument with leading and trailing whitespace removed.
trim_whitespace()
{
    value=$1
    value=${value#"${value%%[![:space:]]*}"}
    printf '%s\n' "${value%"${value##*[![:space:]]}"}"
}
