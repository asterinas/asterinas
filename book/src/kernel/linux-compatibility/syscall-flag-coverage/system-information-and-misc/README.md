# System Information & Misc.

<!--
Put system calls such as
uname, getrlimit, reboot, setrlimit, sysinfo, times, gettimeofday, clock_gettime,
clock_settime, getrusage, getdents, getdents64, personality, syslog,
arch_prctl, set_tid_address, and getrandom
under this category.
-->

### `arch_prctl`

Supported functionality in SCML:

```c
{{#include arch_prctl.scml}}
```

Unsupported codes:
* `ARCH_GET_CPUID` and `ARCH_SET_CPUID`

For more information,
see [the man page](https://man7.org/linux/man-pages/man2/arch_prctl.2.html).

### `getrusage`

Supported functionality in SCML:

```c
{{#include getrusage.scml}}
```

Unsupported `who` flags:
* `RUSAGE_CHILDREN`

For more information,
see [the man page](https://man7.org/linux/man-pages/man2/getrusage.2.html).

### `getrandom`

Supported functionality in SCML:

```c
{{#include getrandom.scml}}
```

Silently-ignored flags:
* `GRND_NONBLOCK` because the underlying operation never blocks

For more information,
see [the man page](https://man7.org/linux/man-pages/man2/getrandom.2.html).

### `reboot`

Supported functionality in SCML:

```c
{{#include reboot.scml}}
```

Unsupported `op` flags:
* `LINUX_REBOOT_CMD_CAD_OFF`
* `LINUX_REBOOT_CMD_CAD_ON`
* `LINUX_REBOOT_CMD_KEXEC`
* `LINUX_REBOOT_CMD_RESTART2`
* `LINUX_REBOOT_CMD_SW_SUSPEND`

For more information,
see [the man page](https://man7.org/linux/man-pages/man2/reboot.2.html).

### `sysinfo`

Supported functionality in SCML:

```c
{{#include sysinfo.scml}}
```

Supported returned fields:
* `uptime`, rounded up to seconds when it has a fractional part
* `loads`, containing the 1-, 5-, and 15-minute load averages as fixed-point values scaled by `1 << SI_LOAD_SHIFT`
* `totalram`, `freeram`, `procs`, and `mem_unit`

The `sharedram`, `bufferram`, `totalhigh`, and `freehigh` fields are reported as zero.
The `totalswap` and `freeswap` fields are reported as zero because swap is not supported.

For more information,
see [the man page](https://man7.org/linux/man-pages/man2/sysinfo.2.html).

### `perf_event_open`

Supported functionality in SCML:

```c
{{#include perf_event_open.scml}}
```

On x86-64 with a supported Intel or AMD PMU,
a thread can have one event for CPU cycles and one for retired instructions.

Supported counting arguments:
* `pid = 0` for the calling thread or a positive thread ID to select a thread explicitly.
* `cpu = -1` to follow the target thread on any CPU, or an explicit logical CPU ID to filter its execution.
* `group_fd = -1` for a standalone event.
* `flags = 0` or `PERF_FLAG_FD_CLOEXEC`.

Supported attributes:
* Version 0 (`size = 0` or `PERF_ATTR_SIZE_VER0`) or a larger layout up to one page with zero extension bytes
* `disabled`, `enable_on_exec`, `exclude_user`, and `exclude_kernel`,
  with at least one privilege level included

Silently-ignored flags:
* `exclude_hv`, `exclude_idle`, and `exclude_guest`

Reading the descriptor returns the count and any fields selected in `read_format`.
The `u64` fields are ordered as count, enabled time, running time, and event ID.
Times are in nanoseconds.

Opening, reading, or controlling a perf event for another process requires
`CAP_PERFMON` or `CAP_SYS_ADMIN` in the initial user namespace.
This rule also applies to inherited or transferred descriptors.
Changes to the target thread's credentials do not stop an open event.

Unsupported functionality:
* Sampling, counting events inherited by child tasks, event groups, and system-wide counting

For more information,
see [the man page](https://man7.org/linux/man-pages/man2/perf_event_open.2.html).

## POSIX clocks

### `clock_gettime`

Supported functionality in SCML:

```c
{{#include clock_gettime.scml}}
```

Unsupported predefined clock IDs:
* `CLOCK_REALTIME_ALARM`
* `CLOCK_BOOTTIME_ALARM`
* `CLOCK_TAI`

For more information,
see [the man page](https://man7.org/linux/man-pages/man2/clock_gettime.2.html).

### `clock_nanosleep`

Supported functionality in SCML:

```c
{{#include clock_nanosleep.scml}}
```

Unsupported clock IDs:
* `CLOCK_TAI`

For more information,
see [the man page](https://man7.org/linux/man-pages/man2/clock_nanosleep.2.html).
