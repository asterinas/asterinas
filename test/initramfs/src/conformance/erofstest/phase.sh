#!/bin/bash

# SPDX-License-Identifier: MPL-2.0

# Phase helpers loaded by the numbered tests through upstream tests/common/rc.
# Host preparation saves materials that the guest checks consume.

# Initialize the requested phase and material directory.
# Register exit cleanup before preparing mounts and logs.
_erofstest_phase_init()
{
    [ "$#" -eq 2 ] || _fail "invalid phase arguments"
    case "$1" in
        --prepare) _erofstest_phase=prepare ;;
        --check) _erofstest_phase=check ;;
        *) _fail "invalid phase" ;;
    esac
    materials=$2

    # Let tests and phase helpers handle command failures explicitly.
    set +e
    trap '_erofstest_phase_exit $?' EXIT
    trap 'exit 1' HUP INT QUIT TERM

    _scratch_unmount || _fail "failed to clean scratch mount"
    _scratch2_unmount || _fail "failed to clean scratch2 mount"
    if _erofstest_is_prepare; then
        mkdir -p "$materials" || _fail "failed to create materials directory"
    else
        cp "$materials/prepare.full" "$seqres.full" || _fail "missing preparation log"
    fi
}

# Return success when the current phase prepares materials on the host.
_erofstest_is_prepare()
{
    [ "$_erofstest_phase" = prepare ]
}

# Save the prepared image and exit the host phase.
# Exiting also runs the registered phase cleanup.
_erofstest_save_image_and_exit()
{
    cp "$SCRATCH_DEV" "$materials/image" || _fail "failed to save image"
    exit 0
}

# Write the prepared image to the guest scratch block device.
_erofstest_load_image()
{
    [ -b "$SCRATCH_DEV" ] || _fail "scratch block device missing"
    dd if="$materials/image" of="$SCRATCH_DEV" bs=1M >>"$seqres.full" 2>&1 ||
        _fail "failed to load image"
}

# Save the checksum of directory $1 to $materials/sum.
_erofstest_save_checksum()
{
    local source_dir="$1" source_sum
    source_sum=$("$FSSUM_PROG" $FSSUM_OPTS "$source_dir")
    echo "$source_dir checksum is $source_sum" >>"$seqres.full"
    printf '%s\n' "$source_sum" >"$materials/sum" || _fail "failed to save checksum"
}

# Compare directory $1 with the checksum saved during preparation.
_erofstest_check_checksum()
{
    local image_dir="$1" source_sum image_sum
    source_sum=$(cat "$materials/sum") || _fail "missing source checksum"
    image_sum=$("$FSSUM_PROG" $FSSUM_OPTS "$image_dir")
    echo "$image_dir checksum is $image_sum" >>"$seqres.full"
    [ "x$source_sum" = "x$image_sum" ] || _fail "-->checkMD5 FAILED"
}

# Print relative paths and their xattrs for entries listed in $materials/files.
_erofstest_collect_xattrs()
{
    local entry
    while IFS= read -r entry; do
        printf '%s\n' "$entry" || return 1
        getfattr --absolute-names -d "$1/$entry" >"$tmp/xattr" || return 1
        # Omit the absolute-path header so host and guest dumps can be compared.
        tail -n+2 "$tmp/xattr" || return 1
    done <"$materials/files"
}

# Check guest output and clean up mounts and temporary files before exiting.
# Preserve the phase result unless a check or cleanup fails.
_erofstest_phase_exit()
{
    local result=$1 clean_result=0
    trap - EXIT
    set +e

    if ! _erofstest_is_prepare; then
        _check_results || result=1
    fi

    _scratch_unmount >>"$seqres.full" 2>&1 || clean_result=1
    _scratch2_unmount >>"$seqres.full" 2>&1 || clean_result=1
    # Keep mounted contents intact if unmounting fails.
    if [ "$clean_result" -eq 0 ]; then
        cleanup >>"$seqres.full" 2>&1 || clean_result=1
    fi
    if [ "$clean_result" -eq 0 ]; then
        rm -rf "$tmp/" || clean_result=1
    fi
    [ "$clean_result" -eq 0 ] || result=1
    exit "$result"
}
