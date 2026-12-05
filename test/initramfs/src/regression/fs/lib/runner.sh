#!/bin/sh
# SPDX-License-Identifier: MPL-2.0

. "$FS_SUITE_DIR/lib/profiles.sh"

fs_usage() {
    echo "usage: $0 [--list|--check] [--case GLOB] [--profile NAME]" >&2
}

fs_finish_invocation() {
    fs_status=$?
    trap - 0
    fs_cleanup_error=0
    if [ "$FS_PROFILE_LOADED" = 1 ]; then
        if ! profile_cleanup; then
            fs_cleanup_error=1
        fi
    fi
    if ! fs_remove_owned_dir "$FS_SCRATCH"; then
        fs_cleanup_error=1
    fi
    if [ "$fs_cleanup_error" -ne 0 ]; then
        echo "ERROR $FS_CASE_ID: cleanup failed (target status $fs_status)" >&2
        exit 1
    fi
    if [ "$fs_status" -eq 0 ]; then
        echo "PASS $FS_CASE_ID"
    elif [ "$FS_PHASE" = setup ]; then
        echo "ERROR $FS_CASE_ID: setup failed" >&2
    else
        echo "FAIL $FS_CASE_ID: status $fs_status" >&2
    fi
    exit "$fs_status"
}

fs_run_invocation() (
    FS_CASE_ID=$1
    FS_TARGET=$2
    FS_PROFILE=$3
    FS_VARIANT=$4
    FS_OPTIONS=$5
    unset FS_AUX_DIR TEST_TMPDIR TEST_DIRECT
    FS_TEST_DIR=
    FS_SCRATCH=
    FS_PROFILE_LOADED=0
    FS_PHASE=setup
    export FS_CASE_ID FS_PROFILE FS_TEST_DIR

    trap fs_finish_invocation 0
    trap 'exit 130' INT
    trap 'exit 143' TERM

    FS_SCRATCH=$(mktemp -d /tmp/aster-fs-scratch.XXXXXXXX) || exit 1
    export FS_SCRATCH
    chmod 755 "$FS_SCRATCH" || exit 1
    . "$FS_SUITE_DIR/profiles/$FS_PROFILE.sh" || exit 1
    FS_PROFILE_LOADED=1
    profile_setup || exit 1

    FS_PHASE=execute
    echo "RUN $FS_CASE_ID profile=$FS_PROFILE variant=$FS_VARIANT"
    if [ "$FS_VARIANT" = path-arg ]; then
        "$FS_SUITE_DIR/$FS_TARGET" "$FS_TEST_DIR"
    elif [ "$FS_OPTIONS" = - ]; then
        "$FS_SUITE_DIR/$FS_TARGET"
    else
        env "$FS_OPTIONS" "$FS_SUITE_DIR/$FS_TARGET"
    fi
)

fs_valid_row() {
    case "$fs_id" in
        ''|*[!A-Za-z0-9_-]*) echo "ERROR: invalid invocation id: $fs_id" >&2; return 1 ;;
    esac
    case "$fs_target" in
        ''|/*|*..*|*[!A-Za-z0-9_./-]*)
            echo "ERROR: invalid target: $fs_target" >&2
            return 1
            ;;
    esac
    case "$fs_profile" in
        system|ramfs|tmpfs|ext2|exfat|root|yama|tmp_ext2|ramfs_ext2) ;;
        *) echo "ERROR: unknown profile: $fs_profile" >&2; return 1 ;;
    esac
    case "$fs_variant" in
        default|buffered|direct|path-arg) ;;
        *) echo "ERROR: invalid variant: $fs_variant" >&2; return 1 ;;
    esac
    case "$fs_options" in
        -|TEST_DIRECT=0|TEST_DIRECT=1) ;;
        *) echo "ERROR: invalid options: $fs_options" >&2; return 1 ;;
    esac
    case "$fs_variant:$fs_options" in
        default:-|path-arg:-|buffered:TEST_DIRECT=0|direct:TEST_DIRECT=1) ;;
        *) echo "ERROR: incompatible variant/options: $fs_variant $fs_options" >&2; return 1 ;;
    esac
    [ "$fs_group" = default ] || {
        echo "ERROR: invalid group: $fs_group" >&2
        return 1
    }
    case "$fs_guard" in
        -|arch_x86_64|arch_x86_64_non_tdx|yama_not_3|cross_tmp_ext2) ;;
        *) echo "ERROR: invalid prerequisite: $fs_guard" >&2; return 1 ;;
    esac
    if [ -n "$fs_extra" ]; then
        echo "ERROR: too many fields for $fs_id" >&2
        return 1
    fi
}

fs_process_plan() {
    fs_action=$1
    fs_seen='|'
    fs_seen_combinations='|'
    fs_selected=0
    while IFS='|' read -r fs_id fs_target fs_profile fs_variant fs_options fs_group fs_guard fs_extra || [ -n "$fs_id" ]; do
        case "$fs_id" in ''|'#'*) continue ;; esac
        fs_valid_row || return 1
        case "$fs_seen" in
            *"|$fs_id|"*) echo "ERROR: duplicate id: $fs_id" >&2; return 1 ;;
        esac
        fs_seen="$fs_seen$fs_id|"
        fs_combination="$fs_target@$fs_profile@$fs_variant"
        case "$fs_seen_combinations" in
            *"|$fs_combination|"*)
                echo "ERROR: duplicate target/profile/variant: $fs_combination" >&2
                return 1
                ;;
        esac
        fs_seen_combinations="$fs_seen_combinations$fs_combination|"
        case "$fs_guard" in
            arch_x86_64|arch_x86_64_non_tdx)
                if [ "$(uname -m)" != x86_64 ]; then
                    continue
                fi
                ;;
        esac
        case "$fs_id" in $FS_CASE_FILTER) ;; *) continue ;; esac
        if [ -n "$FS_PROFILE_FILTER" ] && [ "$fs_profile" != "$FS_PROFILE_FILTER" ]; then
            continue
        fi
        fs_selected=$((fs_selected + 1))
        if [ "$fs_guard" = arch_x86_64_non_tdx ] && [ "$fs_action" = run ] && [ "$INTEL_TDX" = 1 ]; then
            if [ "$fs_action" = run ]; then
                echo "SKIP $fs_id: normal PCI devices are unavailable in TDX"
            fi
            continue
        fi
        if [ "$fs_guard" = cross_tmp_ext2 ] && [ "$fs_action" = run ]; then
            if "$FS_SUITE_DIR/lib/fs_type" /tmp different-device /ext2; then
                :
            else
                fs_guard_status=$?
                if [ "$fs_guard_status" -eq 77 ]; then
                    echo "SKIP $fs_id: cross-mount target is unavailable"
                    continue
                fi
                echo "ERROR: cross-mount fixture is unavailable for $fs_id" >&2
                return 1
            fi
        fi
        if [ "$fs_guard" = yama_not_3 ] && [ "$fs_action" = run ]; then
            if ! IFS= read -r fs_yama_scope < /proc/sys/kernel/yama/ptrace_scope; then
                echo "ERROR: cannot read Yama scope for $fs_id" >&2
                return 1
            fi
            if [ "$fs_yama_scope" = 3 ]; then
                echo "SKIP $fs_id: Yama does not permit attach"
                continue
            fi
        fi
        if [ "$fs_action" = validate ]; then
            if [ ! -x "$FS_SUITE_DIR/$fs_target" ]; then
                echo "ERROR: missing executable for $fs_id: $fs_target" >&2
                return 1
            fi
            if [ ! -f "$FS_SUITE_DIR/profiles/$fs_profile.sh" ]; then
                echo "ERROR: missing profile: $fs_profile" >&2
                return 1
            fi
        elif [ "$fs_action" = list ]; then
            echo "$fs_id | $fs_target | $fs_profile | $fs_variant | $fs_options | $fs_guard"
        else
            fs_run_invocation "$fs_id" "$fs_target" "$fs_profile" "$fs_variant" "$fs_options" || return 1
        fi
    done < "$FS_SUITE_DIR/tests.list"
    if [ "$fs_selected" -eq 0 ]; then
        echo "ERROR: no invocations selected" >&2
        return 1
    fi
}

# Installed targets need either a manifest entry or an explicit classification.
fs_validate_inventory() {
    find "$FS_SUITE_DIR/generic" "$FS_SUITE_DIR/specific" -type f -print |
    while IFS= read -r fs_built; do
        [ -x "$fs_built" ] || continue
        fs_built_target=${fs_built#"$FS_SUITE_DIR"/}
        # This target was built but not run by the previous filesystem suite.
        [ "$fs_built_target" != specific/procfs/meminfo ] || continue
        if ! awk -F '|' -v target="$fs_built_target" \
            '$1 !~ /^#/ && $2 == target { found = 1 } END { exit !found }' \
            "$FS_SUITE_DIR/tests.list"; then
            echo "ERROR: unclassified installed target: $fs_built_target" >&2
            exit 1
        fi
    done
}

fs_main() {
    FS_CASE_FILTER='*'
    FS_PROFILE_FILTER=
    FS_ACTION=run
    while [ "$#" -gt 0 ]; do
        case "$1" in
            --list)
                [ "$FS_ACTION" = run ] || { fs_usage; return 2; }
                FS_ACTION=list
                shift
                ;;
            --check)
                [ "$FS_ACTION" = run ] || { fs_usage; return 2; }
                FS_ACTION=check
                shift
                ;;
            --case)
                [ "$#" -ge 2 ] || { fs_usage; return 2; }
                FS_CASE_FILTER=$2
                shift 2
                ;;
            --profile)
                [ "$#" -ge 2 ] || { fs_usage; return 2; }
                FS_PROFILE_FILTER=$2
                shift 2
                ;;
            *) fs_usage; return 2 ;;
        esac
    done
    if [ ! -r "$FS_SUITE_DIR/tests.list" ]; then
        echo "ERROR: missing tests.list" >&2
        return 1
    fi
    if ! awk -F '|' '/^#/ || /^$/ { next } NF != 7 { exit 1 }' "$FS_SUITE_DIR/tests.list"; then
        echo "ERROR: each manifest row must have seven fields" >&2
        return 1
    fi
    fs_process_plan validate || return 1
    fs_validate_inventory || return 1
    case "$FS_ACTION" in
        check) echo "Manifest is valid." ;;
        list) fs_process_plan list ;;
        run) fs_process_plan run ;;
    esac
}
