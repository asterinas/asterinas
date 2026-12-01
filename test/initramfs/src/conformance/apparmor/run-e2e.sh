#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0

set -euo pipefail

upstream_dir=/opt/apparmor/upstream
sys_profiles=/sys/kernel/security/apparmor/profiles
parser_conf=/etc/apparmor/parser.conf
empty_md5=d41d8cd98f00b204e9800998ecf8427e

fail()
{
    echo "APPARMOR_TEST_ERROR: $*" >&2
    exit 1
}

check_dummy_absent()
{
    local profiles
    local grep_status

    profiles=$(cat "$sys_profiles") ||
        fail "cannot read $sys_profiles"

    if grep -Eq '^dummy_test \([^)]+\)$' <<< "$profiles"; then
        fail "dummy_test is still present in profiles"
    else
        # Exit 1 means no match; other nonzero statuses are errors.
        grep_status=$?
        [ "$grep_status" -eq 1 ] ||
            fail "cannot check profiles"
    fi
}

for tool in awk bash cat cp env grep hexdump md5sum mktemp sed setpriv tail wc zstdcat; do
    command -v "$tool" >/dev/null ||
        fail "required tool was not found: $tool"
done

[ -r "$sys_profiles" ] ||
    fail "profiles is not readable: $sys_profiles"

[ -r "$parser_conf" ] ||
    fail "parser.conf is not readable: $parser_conf"

[ -x /bin/true ] ||
    fail "/bin/true is not executable"

[ -x /bin/pwd ] ||
    fail "/bin/pwd is not executable"

[ -x /usr/bin/perl ] ||
    fail "/usr/bin/perl is not executable"

parser=$(command -v apparmor_parser) ||
    fail "apparmor_parser was not found"

[ -x "$parser" ] ||
    fail "apparmor_parser is not executable: $parser"

# Avoid removing a profile that existed before this test.
check_dummy_absent

# Verify that DAC privileges alone do not authorize access to the policy tree.
policy_profiles=/sys/kernel/security/apparmor/policy/profiles
/usr/bin/perl -MErrno=EACCES -MPOSIX=setuid -e '
    opendir(my $dir, $ARGV[0]) or die "privileged opendir: $!";
    my $child = fork();
    defined($child) or die "fork: $!";
    if ($child == 0) {
        setuid(65534) == 0 or die "setuid: $!";
        $! = 0;
        !defined(readdir($dir)) && $! == EACCES or die "expected EACCES from readdir";
        exit 0;
    }
    waitpid($child, 0) == $child && $? == 0 or die "directory handle check failed";
' "$policy_profiles"
setpriv --bounding-set=-mac_admin --inh-caps=-mac_admin --ambient-caps=-mac_admin \
    /usr/bin/perl -MErrno=EACCES -e '
    my ($dir) = @ARGV;
    !opendir(my $handle, $dir) && $! == EACCES or die "expected EACCES from opendir";
    !stat("$dir/missing") && $! == EACCES or die "expected EACCES from lookup";
' "$policy_profiles" || fail "CAP_MAC_ADMIN policy-tree checks failed"
echo "APPARMOR_POLICY_TREE_PERMISSIONS_OK"

aa_tests=$(mktemp -d) ||
    fail "cannot create temporary directory"

test_profile_loaded=0
cleanup()
{
    if [ "$test_profile_loaded" -eq 1 ]; then
        printf dummy_test > /sys/kernel/security/apparmor/.remove || true
    fi
    rm -rf "$aa_tests"
}
trap cleanup EXIT

cp -R "$upstream_dir/." "$aa_tests/" ||
    fail "cannot copy upstream regression files"

cd "$aa_tests" ||
    fail "cannot enter temporary directory"

# These variables cover e2e.sh; other upstream tests may need more.
printf 'subdomain=%q\nparser_config=%q\ntmpdir=%q\nsys_profiles=%q\n' \
    "$parser" \
    "--config-file=$parser_conf" \
    "/tmp/apparmor-upstream-e2e" \
    "$sys_profiles" \
    > uservars.inc

echo "APPARMOR_PRECHECK_OK"

run_round()
{
    local round=$1
    local trace_file="$aa_tests/round${round}.trace"
    local effective_cache="$aa_tests/round${round}.cache"

    local cache_dir cache_file magic cache_bytes
    local cache_hash_line cache_hash traced_kernel_hash

    # Stabilize the trace and avoid inheriting exported shell options.
    if env -u SHELLOPTS PS4='+ ' bash -x ./e2e.sh 2>"$trace_file"; then
        cat "$trace_file"
    else
        cat "$trace_file" >&2
        fail "round $round: upstream e2e failed"
    fi

    echo "APPARMOR_ROUND${round}_UPSTREAM_OK"

    check_dummy_absent
    echo "APPARMOR_ROUND${round}_LIST_CLEAR_OK"

    cache_dir=$("$parser" --print-cache-dir) ||
        fail "round $round: cannot locate parser cache"
    cache_file="$cache_dir/profile"

    [ -r "$cache_file" ] ||
        fail "round $round: cache file is not readable: $cache_file"

    # Match e2e.sh's cache decoding before checking its bytes and hash.
    magic=$(hexdump -s 8 -n 4 --format '"%x"' "$cache_file") ||
        fail "round $round: cannot inspect cache header"

    if [ "$magic" = "fd2fb528" ]; then
        tail -c +9 "$cache_file" | zstdcat > "$effective_cache" ||
            fail "round $round: cannot decompress cache"
    else
        cp "$cache_file" "$effective_cache" ||
            fail "round $round: cannot copy cache"
    fi

    cache_bytes=$(wc -c < "$effective_cache") ||
        fail "round $round: cannot count cache bytes"
    [ "$cache_bytes" -gt 0 ] ||
        fail "round $round: effective cache is empty"

    cache_hash_line=$(md5sum "$effective_cache") ||
        fail "round $round: cannot hash effective cache"
    cache_hash=${cache_hash_line%% *}

    traced_kernel_hash=$(
        sed -n 's/^+ kernel_md5=//p' "$trace_file" | tail -n 1
    )

    [[ "$traced_kernel_hash" =~ ^[0-9a-f]{32}$ ]] ||
        fail "round $round: kernel hash missing or unexpected in trace"
    [ "$cache_hash" = "$traced_kernel_hash" ] ||
        fail "round $round: effective cache and kernel raw_data hashes differ"
    [ "$traced_kernel_hash" != "$empty_md5" ] ||
        fail "round $round: kernel raw_data appears empty"

    echo "APPARMOR_ROUND${round}_CACHE_BYTES=$cache_bytes"
    echo "APPARMOR_ROUND${round}_CACHE_MD5=$cache_hash"
    echo "APPARMOR_ROUND${round}_RAW_DATA_MD5=$traced_kernel_hash"
    echo "APPARMOR_ROUND${round}_DATA_OK"
}

run_round 1
run_round 2

# Cached nodes must preserve modes, watches, and already open policy files.
test_profile_loaded=1
printf 'profile dummy_test {}\n' | "$parser" --config-file="$parser_conf" -q
/usr/bin/perl -MErrno=EACCES,ENOENT,ESPIPE -MFcntl=O_NONBLOCK,SEEK_SET,SEEK_CUR,SEEK_END -MPOSIX=uname,setuid,access,R_OK -e '
    my ($base) = @ARGV;
    sub check_raw_data_end {
        my ($handle, $bytes) = @_;
        my $size = length($bytes);
        sysseek($handle, 0, SEEK_END) == $size or die "raw_data SEEK_END lost its length";
        sysread($handle, my $tail, 1) == 0 or die "raw_data is not at EOF after SEEK_END";
        sysseek($handle, -1, SEEK_END) == $size - 1 or die "raw_data negative end seek failed";
        sysread($handle, $tail, 1) == 1 && $tail eq substr($bytes, -1)
            or die "raw_data end-relative read differs";
    }
    my @dirs = glob("$base/policy/profiles/dummy_test.*");
    @dirs == 1 or die "expected one profile directory";
    my $dir = $dirs[0];
    my $raw = "$dir/raw_data";
    chmod(0500, $dir) == 1 or die "chmod directory: $!";
    chmod(0400, $raw) == 1 or die "chmod raw_data: $!";
    ((stat($dir))[2] & 0777) == 0500 or die "directory mode was lost";
    ((stat($raw))[2] & 0777) == 0400 or die "raw_data mode was lost";

    my $machine = (uname())[4];
    my ($inotify_init1, $inotify_add_watch, $inotify_rm_watch, $pwrite64) =
        $machine eq "x86_64" ? (294, 254, 255, 18) : (26, 27, 28, 68);
    my $in_open = 0x20;
    my $fd = syscall($inotify_init1, O_NONBLOCK);
    $fd >= 0 or die "inotify_init1: $!";
    open(my $events, "<&=", $fd) or die "inotify fd: $!";
    my $wd = syscall($inotify_add_watch, $fd, $raw, $in_open);
    $wd >= 0 or die "inotify_add_watch: $!";
    syscall($inotify_add_watch, $fd, $raw, $in_open) == $wd or die "watch identity was lost";
    open(my $data, "<", $raw) or die "open raw_data: $!";
    my $count = sysread($events, my $event, 4096);
    defined($count) && $count >= 16 or die "raw_data open event was lost: $!";
    my ($event_wd, $mask) = unpack("lL", $event);
    $event_wd == $wd && ($mask & $in_open) or die "unexpected inotify event";
    # These operations follow a procfs magic link without searching the profile tree.
    # Permit DAC reads so only the module-specific capability check can deny them.
    chmod(0444, $raw) == 1 or die "chmod for capability test: $!";
    use constant O_PATH => 0x200000;
    sysopen(my $path_handle, $raw, O_PATH) or die "open raw_data O_PATH: $!";
    my $child = fork();
    defined($child) or die "fork: $!";
    if ($child == 0) {
        setuid(65534) == 0 or die "setuid: $!";
        for my $handle ($data, $path_handle) {
            my $path = "/proc/self/fd/" . fileno($handle);
            $! = 0;
            !defined(access($path, R_OK)) && $! == EACCES
                or die "expected EACCES from attribute access";
            $! = 0;
            syscall($inotify_add_watch, $fd, $path, $in_open) == -1 && $! == EACCES
                or die "expected EACCES from attribute watch";
        }
        exit 0;
    }
    waitpid($child, 0) == $child && $? == 0 or die "attribute capability check failed";
    close($path_handle) or die "close O_PATH handle: $!";
    syscall($inotify_rm_watch, $fd, $wd) == 0 or die "inotify_rm_watch: $!";
    close($events) or die "close inotify: $!";

    opendir(my $profile_dir, $dir) or die "open profile directory: $!";
    my $relative_raw = "/proc/self/fd/" . fileno($profile_dir) . "/raw_data";
    stat($relative_raw) or die "prime cached raw_data lookup: $!";
    my $before;
    sysread($data, $before, 1048576) > 0 or die "read policy: $!";
    check_raw_data_end($data, $before);
    open(my $remove, ">", "$base/.remove") or die "open .remove: $!";
    syswrite($remove, "dummy_test") == 10 or die "remove profile: $!";
    rewinddir($profile_dir);
    !grep { $_ eq "raw_data" } readdir($profile_dir)
        or die "removed raw_data still enumerated through directory fd";
    !stat($relative_raw) && $! == ENOENT
        or die "removed raw_data still found through directory fd";
    !open(my $new_data, "<", $raw) && $! == ENOENT
        or die "removed raw_data could be opened again";
    sysseek($data, 0, SEEK_SET) == 0 or die "seek raw_data: $!";
    my $after;
    sysread($data, $after, 1048576) == length($before) && $after eq $before
        or die "open raw_data changed after removal";
    check_raw_data_end($data, $before);
    # Each write is a complete transaction. Preserve explicit seek/pwrite offsets.
    sysseek($remove, 0, SEEK_CUR) == 0 or die ".remove advanced its offset";
    open(my $load, ">", "$base/.load") or die "open .load: $!";
    for (1 .. 2) {
        syswrite($load, $before) == length($before) or die "repeated .load: $!";
        sysseek($load, 0, SEEK_CUR) == 0 or die ".load advanced its offset";
        !stat($relative_raw) && $! == ENOENT
            or die "old directory resolved a reloaded profile";
        syswrite($remove, "dummy_test") == 10 or die "repeated .remove: $!";
    }
    $! = 0;
    syscall($pwrite64, fileno($load), $before, length($before), 1) == -1 && $! == ESPIPE
        or die "nonzero policy pwrite was accepted";
    sysseek($load, 1, SEEK_SET) == 1 or die "seek .load: $!";
    syscall($pwrite64, fileno($load), $before, length($before), 0) == length($before)
        or die "zero-offset policy pwrite failed: $!";
    sysseek($load, 0, SEEK_CUR) == 1 or die "pwrite changed .load offset";
    $! = 0;
    !defined(syswrite($load, $before)) && $! == ESPIPE
        or die "nonzero .load write was accepted";
    sysseek($load, 0, SEEK_END) == 0 or die "seek .load end: $!";
    sysseek($remove, 1, SEEK_SET) == 1 or die "seek .remove: $!";
    my $name = "dummy_test";
    syscall($pwrite64, fileno($remove), $name, length($name), 0) == length($name)
        or die "zero-offset .remove pwrite failed: $!";
    sysseek($remove, 0, SEEK_CUR) == 1 or die "pwrite changed .remove offset";
    $! = 0;
    !defined(syswrite($remove, $name)) && $! == ESPIPE
        or die "nonzero .remove write was accepted";
    close($load) or die "close .load: $!";
    close($remove) or die "close .remove: $!";
    closedir($profile_dir) or die "close profile directory: $!";
    close($data) or die "close raw_data: $!";
' /sys/kernel/security/apparmor || fail "policy file lifetime checks failed"
check_dummy_absent
test_profile_loaded=0
echo "APPARMOR_POLICY_FILE_LIFETIME_OK"

echo "APPARMOR_UPSTREAM_CONTROL_PLANE_OK"
