#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
profile_setup() {
    FS_YAMA_SAVED=
    if ! IFS= read -r fs_yama_value < /proc/sys/kernel/yama/ptrace_scope; then
        echo "ERROR: cannot read Yama scope" >&2
        return 1
    fi
    case "$fs_yama_value" in
        0|1|2) ;;
        *) echo "ERROR: Yama scope cannot be restored: $fs_yama_value" >&2; return 1 ;;
    esac
    FS_YAMA_SAVED=$fs_yama_value
}
profile_cleanup() {
    [ -n "$FS_YAMA_SAVED" ] || return 0
    if ! printf '%s\n' "$FS_YAMA_SAVED" > /proc/sys/kernel/yama/ptrace_scope; then
        echo "ERROR: cannot restore Yama scope" >&2
        return 1
    fi
}
