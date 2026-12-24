# cargo osdk run-prebuilt

## Overview

`cargo osdk run-prebuilt` boots a prebuilt kernel file directly with QEMU (`-kernel`),
without building a project or requiring Cargo or Rust.
To build and run a Cargo project, use [`cargo osdk run`](run.md).

```bash
cargo osdk run-prebuilt [OPTIONS] --kernel <PATH>
```

Without Cargo, invoke `cargo-osdk osdk run-prebuilt` with the same options.
When a manifest is present,
OSDK reuses its `run` boot and QEMU settings
and ignores `boot.method`, GRUB settings, and `qemu.log_file`.
Use only trusted manifests: OSDK evaluates `qemu.args` with Bash
and starts any configured host daemons.

## Options

- `--kernel <PATH>` (required):
  Prebuilt kernel file for QEMU `-kernel` (not a GRUB ISO or disk image).

- `--kcmd-args=<ARGS>`:
  Override or add a guest kernel argument.

- `--init-args=<ARGS>`:
  Append space-separated arguments for the guest init process.

- `--initramfs <PATH>`:
  Path to an initramfs image (overrides the manifest's initramfs).

- `--no-default-boot-args`:
  Ignore inherited kernel and init arguments from the manifest.

- `--no-initramfs`:
  Omit the manifest's initramfs (conflicts with `--initramfs`).

- `--manifest-path <PATH>`:
  Use a specific [manifest](../manifest.md);
  if omitted, OSDK checks only `./OSDK.toml` and boots without a manifest if absent.

- `--scheme <SCHEME>`:
  Select a [scheme](../manifest.md#scheme) from the manifest.

- `--target-arch <ARCH>`:
  Choose the default `qemu-system-<ARCH>` executable when neither `--qemu-exe` nor `qemu.path` is set
  (defaults to [`OSDK_TARGET_ARCH`](../environment-variables.md), then the architecture of the OSDK binary).

- `--qemu-exe <FILE>`:
  Path to the QEMU executable (overrides `qemu.path` and `--target-arch`).

- `--qemu-args=<ARGS>`:
  Add to or override [`qemu.args`](../manifest.md#configurations) (repeatable).
  QEMU must stay in the foreground, so OSDK rejects `-daemonize`.

- `--qemu-with-daemon=<COMMAND>`:
  Host daemon command (path and optional arguments) to run alongside QEMU;
  repeatable, replacing any manifest daemons.

QEMU and its daemons run in the manifest directory (or the invocation directory without a manifest).
Relative paths in `--kernel`, `--initramfs`, `--manifest-path`, and `--qemu-exe` resolve from the invocation directory;
manifest paths and `--qemu-with-daemon` executables resolve from QEMU's working directory.

## Exit status

Like `cargo osdk run`, once QEMU exits,
OSDK returns `0` on normal shutdown (`0`) or Asterinas `isa-debug-exit` success (`33`),
`1` on guest failure (`65`),
and `2` when QEMU exits with an unrecognized status or is terminated by a signal.
Configuration, launch, and supervision failures exit with other nonzero codes.

## Examples

In a directory without `OSDK.toml`, boot a Linux kernel with an initramfs:

```bash
cargo osdk run-prebuilt --kernel ./vmlinuz --initramfs ./initramfs.cpio.gz \
    --kcmd-args="console=ttyS0" --kcmd-args="rdinit=/init" \
    --qemu-args="-nographic"
```

If `OSDK.toml` already contains the boot and QEMU settings for your kernel:

```bash
cargo osdk run-prebuilt --kernel ./vmlinuz
```
