# Dynamic Debugging

Build the kernel with `make run_kernel FEATURES=dynamic_debug LOG_LEVEL=info`.
The existing `ostd::debug!` and `ostd::log!(Level::Debug, ...)` calls become
individually selectable at runtime.
With no matching rule, each call follows the global log level.
An explicit `+p` enables a call even at global `info` or `error` level.
An explicit `-p` disables it, including evaluation of its format arguments.

Root can read `/proc/sys/kernel/dynamic_debug` to inspect rules and call sites.
Each open file retains a snapshot for consistent partial reads.
Reopen it to observe subsequent updates.
The file is created with mode `0600`.

```sh
cat /proc/sys/kernel/dynamic_debug
echo 'file "*/syscall/getpid.rs" +p' > /proc/sys/kernel/dynamic_debug
echo 'module "aster_core::net*" -p' > /proc/sys/kernel/dynamic_debug
echo 'func "*::sys_getpid" +p' > /proc/sys/kernel/dynamic_debug
echo 'func "<module::Type as module::Trait>::method" +p' > /proc/sys/kernel/dynamic_debug
echo 'file "*/syscall/getpid.rs" line "8-12" +p' > /proc/sys/kernel/dynamic_debug
echo 'delete 1' > /proc/sys/kernel/dynamic_debug
echo clear > /proc/sys/kernel/dynamic_debug
```

Selectors `file`, `module`, `func` and `line` can be combined.
Every supplied selector must match.
String selectors support `*` for any sequence of bytes and `?` for one byte,
and match the entire value shown in the directory.
Line selectors accept a positive source line or an inclusive range.
Bare `+p` and `-p` select all registered calls.
The last matching rule determines a call's state.
Deleting a rule or clearing all rules recomputes the effective states.

A write can contain multiple commands separated by newlines or semicolons
outside double quotes. Every selector value must be enclosed in double quotes,
including values without whitespace. Within quotes, `\"`, `\\`, `\n`, `\r` and `\t` represent a quote,
backslash, newline, carriage return and tab. Other backslash sequences retain
the backslash. Unquoted backslashes are literal. Unterminated quotes and
trailing escapes inside quotes reject the entire write.
Displayed rules use normalized, replayable quoting and escaping.
The whole write is validated before its rules are committed.
Requests are limited to 4096 bytes and 1024 active rules.
Writes must begin at file offset zero.
Invalid input returns `EINVAL`, missing rule IDs return `ENOENT`, and size or
rule limits return `E2BIG`.
A build without the feature returns `EOPNOTSUPP` for control writes.

The OSTD directory is registered through the existing `inventory` constructors.
Each registration contains a descriptor slice whose length is determined at
compile time. Non-Debug calls and calls above the compile-time maximum submit
empty slices, so they have no Dynamic Debug descriptor. Their empty inventory
registration nodes may remain in the binary.
Initialization follows the existing `.init_array` loop.
Calls made before that initialization follow the early global level.
On x86-64, each machine-code instance has a retained branch record, including
instances generated through generic functions or inlining.
The disabled steady path contains a five-byte NOP and bypasses runtime level
and descriptor loads.
Other supported architectures use an atomic software check.

An x86 update prevalidates all selected slots, parks remote CPUs on a dedicated
IPI vector, writes the branches, and serializes instruction execution on every
CPU before publishing effective states.
A failed write is restored and synchronized before returning an error.
A CPU synchronization failure or failed restoration enters the platform's
fatal exit path, since execution cannot safely resume with an uncertain text
state.
NMI and machine-check handling also uses that fatal path during an active
transaction.
The update API requires task context with IRQs enabled.
`ostd::log::try_set_max_level()` reports failures while recomputing unmatched
calls, preserving explicit rules.

The feature controls first-party OSTD debug calls.
Messages forwarded from third-party `log` crates retain global filtering.
The `log_enabled!` query reports the global threshold and has no call-site
selector context.
A low compile-time maximum still removes debug code.
