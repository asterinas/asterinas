#!/bin/bash

# SPDX-License-Identifier: MPL-2.0

# Prints column `column` (a number or `NF`) of the nth line in `file` matching
# `pattern`. The pattern goes through the environment because `awk -v`
# escape-processes its value (gawk turns `\+` into `+`).
extract_result() {
    local file="$1" pattern="$2" column="$3" nth="$4"
    PATTERN="$pattern" awk -v column="$column" \
        '$0 ~ ENVIRON["PATTERN"] { if (column == "NF") print $NF; else print $column }' \
        "$file" | tr -d '\r' | sed 's/[^0-9.]*//g' | sed -n "${nth}p"
}

parse_raw_results() {
    local search_pattern="$1"
    local nth_occurrence="$2"
    local result_index="$3"
    local result_file="$4"
    local parser="$5"
    local direction="$6"

    local linux_result aster_result
    case "$parser" in
        text)
            linux_result=$(extract_result "$LINUX_OUTPUT" "$search_pattern" "$result_index" "$nth_occurrence")
            aster_result=$(extract_result "$ASTER_OUTPUT" "$search_pattern" "$result_index" "$nth_occurrence")
            ;;
        fio_json)
            source "${BENCHMARK_ROOT}/fio/common/parse_result.sh"
            linux_result=$(extract_fio_result "$LINUX_OUTPUT" "$direction")
            aster_result=$(extract_fio_result "$ASTER_OUTPUT" "$direction")
            ;;
        *)
            echo "Error: Unknown result parser '$parser'" >&2
            return 1
            ;;
    esac

    if [ -z "${linux_result}" ] || [ -z "${aster_result}" ]; then
        echo "Error: Failed to parse the results from the benchmark output" >&2
        exit 1
    fi

    yq --arg linux_result "${linux_result}" --arg aster_result "${aster_result}" \
        '(.[] | select(.extra == "linux_result") | .value) |= $linux_result |
         (.[] | select(.extra == "aster_result") | .value) |= $aster_result' \
        "${RESULT_TEMPLATE}" > "$work_dir/$result_file"
}

generate_template() {
    local unit="$1"
    local legend="$2"

    local linux_legend=${legend//"{system}"/"Linux"}
    local asterinas_legend=${legend//"{system}"/"Asterinas"}

    yq -n --arg linux "$linux_legend" --arg aster "$asterinas_legend" --arg unit "$unit" '[
        { "name": $linux, "unit": $unit, "value": 0, "extra": "linux_result" },
        { "name": $aster, "unit": $unit, "value": 0, "extra": "aster_result" }
    ]' > "${RESULT_TEMPLATE}"
}

extract_result_file() {
    local bench_result="$1"
    local relative_path="${bench_result#*/benchmark/}"
    local first_dir="${relative_path%%/*}"
    local filename=${bench_result##*/}

    # A single-result job takes its name from the job directory. For multiple
    # results the YAML filename distinguishes metrics from the same job.
    if [[ "$filename" == bench_* ]]; then
        local second_part
        second_part=$(dirname "$bench_result" | awk -F"/benchmark/$first_dir/" '{print $2}' | cut -d'/' -f1)
        echo "result_${first_dir}-${second_part}.json"
    else
        local result_file="result_${relative_path//\//-}"
        echo "${result_file/.yaml/.json}"
    fi
}

# QEMU connects to virtiofsd at startup. Check the process as well as
# the socket so a startup failure is not reported as a timeout.
start_linux_virtiofsd() {
    "${BENCHMARK_ROOT}/../../../../tools/run_virtiofsd.sh" \
        --cache-mode "$BENCH_VIRTIOFS_CACHE" \
        --work-dir "$work_dir/virtiofs" \
        &
    BENCH_LINUX_VIRTIOFSD_PID=$!
    local socket_wait_tries=100 # 10 s at 0.1 s per try
    local attempt
    for ((attempt = 0; attempt <= socket_wait_tries; attempt++)); do
        if ! kill -0 "$BENCH_LINUX_VIRTIOFSD_PID" 2>/dev/null; then
            local status=0
            wait "$BENCH_LINUX_VIRTIOFSD_PID" || status=$?
            BENCH_LINUX_VIRTIOFSD_PID=""
            echo "Error: virtiofsd exited before its socket was ready (status $status)" >&2
            return 1
        fi
        [[ -S "$work_dir/virtiofs/vfs.sock" ]] && return 0
        (( attempt == socket_wait_tries )) || sleep 0.1
    done
    echo "Error: virtiofsd did not create its socket within 10 s" >&2
    return 1
}

# Send `SIGHUP` to the guest group. GNU Make forwards `SIGTERM` to its child,
# so a group-wide `SIGTERM` could reach OSDK twice and interrupt cleanup.
# See `fatal_error_signal` in GNU Make 4.3, `src/commands.c`.
stop_job() {
    local pid=$1 signal=$2 attempt sent="" rc=0
    [[ -n "$pid" ]] || return 0

    # Cleanup can start before setsid creates the group. Give it time to
    # start, then stop the child directly if it still has no group.
    local retries=10
    for ((attempt = 0; ; attempt++)); do
        if ! kill -0 "$pid" 2>/dev/null; then
            kill -"$signal" -- "-$pid" 2>/dev/null || true
            break
        fi
        if kill -"$signal" -- "-$pid" 2>/dev/null; then
            sent=$signal
            break
        fi
        if (( attempt == retries )); then
            kill -"$signal" "$pid" 2>/dev/null && sent=$signal
        elif (( attempt == 2 * retries )); then
            kill -KILL "$pid" 2>/dev/null && sent=KILL
            break
        fi
        sleep 0.01
    done

    # A worker can outlive Make and receive the group signal even when
    # Make already failed. Only discount the signal we sent.
    wait "$pid" 2>/dev/null || rc=$?
    if [[ -n "$sent" ]] && (( rc == 128 + $(kill -l "$sent") )); then
        return 0
    fi
    return "$rc"
}

cleanup() {
    local status=$? log
    stop_job "$host_pid" TERM || true
    stop_job "$guest_pid" HUP || true
    if [[ -n "$BENCH_LINUX_VIRTIOFSD_PID" ]]; then
        kill "$BENCH_LINUX_VIRTIOFSD_PID" 2>/dev/null || true
        wait "$BENCH_LINUX_VIRTIOFSD_PID" 2>/dev/null || true
    fi
    if (( status != 0 )); then
        for log in "$work_dir"/*.log "$work_dir"/*.txt "$work_dir"/*/virtiofsd.log; do
            [[ ! -f "$log" ]] || cat "$log" >&2
        done
    fi
    rm -rf "$work_dir"
}

run_host() {
    local benchmark_path=$1 guest_log=$2 output=$3 rc=0
    local ready="The VM is ready for the benchmark."
    while ! grep -Fq "$ready" "$guest_log"; do
        if ! kill -0 "$guest_pid" 2>/dev/null; then
            echo "Guest exited before the benchmark was ready" >&2
            # Even a successful exit from Make is a failure if the guest never became ready.
            wait "$guest_pid" || rc=$?
            kill -HUP -- "-$guest_pid" 2>/dev/null || true
            guest_pid=""
            return "$((rc == 0 ? 1 : rc))"
        fi
        sleep 1
    done

    # The guest prints the message before running the server. Give the
    # server a chance to start listening before the client connects.
    sleep 1
    export GUEST_SERVER_IP_ADDRESS=10.0.2.15
    env --default-signal=TERM setsid bash "$benchmark_path/host.sh" > "$output" 2>&1 &
    host_pid=$!
    local finished
    wait -n -p finished "$guest_pid" "$host_pid" || rc=$?
    if [[ "${finished:-}" == "$guest_pid" ]]; then
        # One-shot servers may shut down before the client prints its results.
        kill -HUP -- "-$guest_pid" 2>/dev/null || true
        guest_pid=""
        (( rc == 0 )) || return "$rc"
        wait "$host_pid" || rc=$?
        kill -TERM -- "-$host_pid" 2>/dev/null || true
        host_pid=""
    elif [[ "${finished:-}" == "$host_pid" ]]; then
        kill -TERM -- "-$host_pid" 2>/dev/null || true
        host_pid=""
        (( rc == 0 )) || return "$rc"
        # The client succeeded. A server that keeps listening needs to be stopped.
        echo "Host workload finished. Stopping the guest..."
        stop_job "$guest_pid" HUP || rc=$?
        guest_pid=""
    fi
    return "$rc"
}

run_guest() {
    local benchmark=$1 mode=$2 output=$3
    shift 3
    local guest_log=$output rc=0
    if [[ "$mode" == "host_guest" ]]; then
        guest_log="$output.log"
    fi
    # Create the log before the host can poll it.
    : > "$guest_log"
    # With `setsid(1)`, the PID also identifies the group that `stop_job` signals.
    env --default-signal=HUP setsid make run_kernel "$@" > "$guest_log" 2>&1 &
    guest_pid=$!
    if [[ "$mode" == "host_guest" ]]; then
        run_host "$BENCHMARK_ROOT/$benchmark" "$guest_log" "$output" || return $?
        cat "$guest_log"
    else
        wait "$guest_pid" || rc=$?
        kill -HUP -- "-$guest_pid" 2>/dev/null || true
        guest_pid=""
        (( rc == 0 )) || return "$rc"
    fi
    cat "$output"
}

prepare_linux_guest() {
    local virtiofs=$1
    # Give Linux a fresh ext2 image with the same feature set as Asterinas.
    mke2fs -F -O ^ext_attr -O ^resize_inode -O ^dir_index "$BENCHMARK_ROOT/../../build/ext2.img"
    if [[ "$virtiofs" == "on" ]]; then
        start_linux_virtiofsd
    fi
}

run_benchmark() {
    local benchmark="$1" platform="$2" run_mode="$3"
    local runtime_configs_str="$4" # String with key=value pairs, one per line

    local smp_val=1
    local mem_val="8G"
    local aster_scheme="iommu"
    local virtiofs="off"

    while IFS='=' read -r key value; do
         if [[ -z "$key" ]]; then continue; fi # Skip empty lines/keys
         case "$key" in
             "smp")
                 smp_val="$value"
                 ;;
             "mem")
                 mem_val="$value"
                 ;;
             "aster_scheme")
                 aster_scheme="$value"
                 ;;
             "virtiofs")
                 virtiofs="$value"
                 ;;
             *)
                 echo "Warning: Unknown runtime configuration key '$key'" >&2
                 exit 1
                 ;;
         esac
     done <<< "$runtime_configs_str"

    local common=("BENCHMARK=$benchmark" "SMP=$smp_val" "MEM=$mem_val"
                  INITRAMFS=on NETDEV=tap VHOST=on "VIRTIOFS=$virtiofs")
    local asterinas=(RUN_LINUX_INSTEAD=0 RELEASE_LTO=1)
    local linux=(RUN_LINUX_INSTEAD=1)
    # Make otherwise inherits the caller's scheme or TDX setting when the job omits it.
    unset INTEL_TDX SCHEME
    if [[ "$platform" == "tdx" ]]; then
        common+=(INTEL_TDX=1)
    elif [[ "$aster_scheme" != "null" ]]; then
        asterinas+=("SCHEME=$aster_scheme")
    fi
    if [[ "$virtiofs" == "on" ]]; then
        asterinas+=("VIRTIOFS_CACHE=$BENCH_VIRTIOFS_CACHE" "VIRTIOFS_WORK_DIR=$work_dir/asterinas-virtiofs")
        linux+=("VIRTIOFS_WORK_DIR=$work_dir/virtiofs")
    fi

    echo "Running benchmark $benchmark on Asterinas..."
    run_guest "$benchmark" "$run_mode" "$ASTER_OUTPUT" "${common[@]}" "${asterinas[@]}"

    prepare_linux_guest "$virtiofs"
    echo "Running benchmark $benchmark on Linux..."
    run_guest "$benchmark" "$run_mode" "$LINUX_OUTPUT" "${common[@]}" "${linux[@]}"
}

parse_results() {
    local bench_result="$1"

    local search_pattern nth_occurrence result_index unit legend parser direction
    search_pattern=$(yq -r '.result_extraction.search_pattern // empty' "$bench_result")
    nth_occurrence=$(yq -r '.result_extraction.nth_occurrence // 1' "$bench_result")
    result_index=$(yq -r '.result_extraction.result_index // empty' "$bench_result")
    unit=$(yq -r '.chart.unit // empty' "$bench_result")
    legend=$(yq -r '.chart.legend // "{system}"' "$bench_result")
    parser=$(yq -r '.result_extraction.parser // "text"' "$bench_result")
    direction=$(yq -r '.result_extraction.direction // empty' "$bench_result")

    if [[ "$parser" == "fio_json" && "$unit" != "MB/s" ]]; then
        echo "Error: The fio_json parser produces results in MB/s." >&2
        return 1
    fi

    generate_template "$unit" "$legend"
    parse_raw_results "$search_pattern" "$nth_occurrence" "$result_index" "$(extract_result_file "$bench_result")" "$parser" "$direction"
}

main() {
    local benchmark="$1"
    local platform="$2"

    if [[ -z "$benchmark" ]]; then
        echo "Error: No benchmark specified" >&2
        exit 1
    fi
    echo "Running benchmark $benchmark..."

    local run_mode="guest_only"
    [[ -f "${BENCHMARK_ROOT}/${benchmark}/host.sh" ]] && run_mode="host_guest"

    local bench_result="${BENCHMARK_ROOT}/${benchmark}/bench_result.yaml"
    local runtime_configs_str=""

    # All metrics describe the same VM. For a multi-result job, use the first
    # file that specifies a runtime configuration.
    if [[ -f "$bench_result" ]]; then
        runtime_configs_str=$(yq -r '(.runtime_config // {}) | to_entries | .[] | .key + "=" + (.value | tostring)' "$bench_result")
    else
        for job_yaml in "${BENCHMARK_ROOT}/${benchmark}"/bench_results/*; do
            if [[ -f "$job_yaml" ]]; then
                echo "Reading runtime configurations from $job_yaml..."
                runtime_configs_str=$(yq -r '(.runtime_config // {}) | to_entries | .[] | .key + "=" + (.value | tostring)' "$job_yaml")
                if [[ -n "$runtime_configs_str" ]]; then
                    break # Found it, stop looking
                fi
            fi
        done
    fi

    run_benchmark "$benchmark" "$platform" "$run_mode" "$runtime_configs_str"

    if [[ -f "$bench_result" ]]; then
        parse_results "$bench_result"
    else
        for job in "${BENCHMARK_ROOT}/${benchmark}"/bench_results/*; do
            [[ -f "$job" ]] && parse_results "$job"
        done
    fi

    # A failed parse must not replace earlier results with a partial set.
    local result
    for result in "$work_dir"/result_*.json; do
        [[ -f "$result" ]] || continue
        mv -- "$result" .
        echo "Results written to ${result##*/}"
    done
    echo "Benchmark completed successfully."
}

# Sourcing the driver exposes the launch functions without starting a job.
[[ "${BASH_SOURCE[0]}" == "$0" ]] || return 0

set -e
set -o pipefail

if ! command -v yq >/dev/null 2>&1; then
    echo >&2 "Error: missing required tool: yq"
    exit 1
fi
if ! command -v jq >/dev/null 2>&1; then
    echo >&2 "Error: missing required tool: jq"
    exit 1
fi

# Keep logs and pending results private to this run. An old readiness
# message must never start a new host workload.
BENCHMARK_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" &>/dev/null && pwd)"
work_dir=$(mktemp -d)
RESULT_TEMPLATE="$work_dir/template.json"
LINUX_OUTPUT="$work_dir/linux_output.txt"
ASTER_OUTPUT="$work_dir/aster_output.txt"
guest_pid=""
host_pid=""
BENCH_LINUX_VIRTIOFSD_PID=""
BENCH_VIRTIOFS_CACHE="auto"

trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
main "$@"
