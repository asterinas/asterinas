# erofstest

This directory contains the Asterinas integration for the upstream
[erofs-utils](https://github.com/erofs/erofs-utils) test suite.
Because EROFS is a read-only filesystem whose upstream tests rely on host tools
(`mkfs.erofs` and `setfattr`),
each test runs in two phases:
the host prepares test images and reference data,
and the Asterinas guest mounts the images and verifies the results.

## Directory Structure

```
erofstest/
|-- Makefile            # Installs the packaged suite into /opt/erofstest
|-- build_config.mk     # Enables erofstest block device images in the build
|-- common.sh           # Shared environment and test selection logic
|-- phase.sh            # Two-phase helpers sourced by upstream tests/common/rc
|-- prepare.sh          # Host-side entry point that builds erofstest_materials.img
|-- run_erofstest.sh    # Guest-side runner that executes --check for each case
`-- run.list            # Enabled cases run by default; excluded and unsupported cases are commented out
```

The upstream `erofs-utils` source, tools, and adaptation patches are packaged by
[the Nix derivation](../../../nix/conformance/erofstest/default.nix).

## How the Suite Works

Each upstream test case (`tests/erofs/NNN`) is invoked twice
with a phase flag and a per-case materials directory:

1. **Host preparation (`--prepare`)**:
   `test/initramfs/Makefile` builds the host package (`conformance.erofstestHost`)
   and runs `prepare.sh`.
   For each selected case, `prepare.sh` runs `bash erofs/NNN --prepare <case_dir>`,
   collects the generated `image`, `prepare.full`,
   any case-specific reference files (`sum`, `md5`, `probe`, `files`, `xattrs`),
   and `prepare.notrun` for host-skipped cases,
   and archives them into `test/initramfs/build/erofstest_materials.img`.
2. **Guest verification (`--check`)**: QEMU attaches three virtio-blk drives to the guest:
   - `/dev/vde`: `erofstest_materials.img` (read-only tar archive of prepared materials)
   - `/dev/vdf`: `erofstest_scratch.img` (`SCRATCH_DEV`, primary test image device)
   - `/dev/vdg`: `erofstest_scratch2.img` (`SCRATCH2_DEV`, secondary scratch device for compression probes)

   Inside Asterinas, `/opt/erofstest/run_erofstest.sh` extracts `/dev/vde`
   and runs `bash erofs/NNN --check <case_dir>` for each selected case,
   writing each image to the scratch device,
   mounting it with Asterinas's EROFS driver,
   and running the upstream checks.

## Running Tests

Run these commands from the project root inside the Asterinas development container.

```bash
# Run all enabled cases
make run_kernel AUTO_TEST=conformance CONFORMANCE_TEST_SUITE=erofstest

# Run a single case
make run_kernel AUTO_TEST=conformance CONFORMANCE_TEST_SUITE=erofstest \
    CONFORMANCE_TEST_SELECTOR="erofs/002"

# Run multiple cases (short numeric IDs are also accepted)
make run_kernel AUTO_TEST=conformance CONFORMANCE_TEST_SUITE=erofstest \
    CONFORMANCE_TEST_SELECTOR="002,erofs/008"

# Override the scratch disk image size (defaults to 1G)
make run_kernel AUTO_TEST=conformance CONFORMANCE_TEST_SUITE=erofstest \
    EROFSTEST_DISK_SIZE=2G
```

## CI

The `erofstest` job in [the x86-64 workflow](../../../../../.github/workflows/test_x86.yml)
runs all enabled cases in `run.list` on pull requests, pushes to `main`,
and manual workflow runs.
Commented cases are excluded from this suite or do not yet have integration support.
Cases 013 and 014 primarily check mkfs source-inode handling.
Case 025 checks source files instead of files in the mounted image.
These three cases are excluded; 15 cases remain enabled.

To run locally with the same release and guest memory settings:

```bash
make run_kernel AUTO_TEST=conformance CONFORMANCE_TEST_SUITE=erofstest \
    RELEASE=1 MEM=12G
```

## Configuration

Common `Makefile` variables:

- `CONFORMANCE_TEST_SELECTOR`: Comma-separated list of case IDs
  (for example `erofs/002,008`).
  Both default runs and explicit selectors are restricted to uncommented cases in
  `run.list`.
  Excluded and unsupported cases are listed with a leading `#`.
- `CONFORMANCE_TEST_WORKDIR`: Guest working directory for extracted materials,
  mount points, and logs.
  Defaults to `/tmp`.
- `EROFSTEST_DISK_SIZE`: Size of `erofstest_scratch.img` and `erofstest_scratch2.img`.
  Defaults to `1G`.

Guest device paths (`/dev/vde`, `/dev/vdf`, `/dev/vdg`) are fixed in `run_erofstest.sh`,
so erofstest requires `INITRAMFS=on` (the default).

## Adding Tests

Upstream test bodies come from the Nix package:

1. Adapt the target `tests/erofs/NNN` script in
   `test/initramfs/nix/conformance/erofstest/host-prepare-phases.patch`
   to split preparation and verification using `_erofstest_phase_init`,
   `_erofstest_is_prepare`, `_erofstest_save_image_and_exit`, and `_erofstest_load_image`
   (and `_erofstest_save_checksum` / `_erofstest_check_checksum` for `fssum`-based cases).
2. Uncomment the case ID (such as `erofs/017`) in `run.list`.
   Add a new entry if the case is not listed yet.
3. Run the new case locally with `CONFORMANCE_TEST_SELECTOR` before submitting.
