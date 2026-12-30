# SPDX-License-Identifier: MPL-2.0

# =========================== Makefile options. ===============================

# Global build options.
TARGET_ARCH ?= x86_64
BENCHMARK ?= none
RUN_LINUX_INSTEAD ?= 0
BOOT_METHOD ?= grub-rescue-iso
BOOT_PROTOCOL ?= multiboot2
ENABLE_KVM ?= 1
INTEL_TDX ?= 0
ACCEPT_MEMORY_MODE ?= lazy
MEM ?= 8G
OVMF ?= on
RELEASE ?= 0
RELEASE_LTO ?= 0
LOG_LEVEL ?= error
SCHEME ?= ""
SMP ?= 1
OSTD_TASK_STACK_SIZE_IN_PAGES ?= 64
FEATURES ?=
NO_DEFAULT_FEATURES ?= 0
COVERAGE ?= 0
INITRAMFS ?= on
CMDLINE ?=

# Specify the primary system console (supported: tty0, ttyS0, hvc0).
# - tty0: The active virtual terminal (VT).
# - ttyS0: The serial (UART) terminal.
# - hvc0: The virtio-console terminal.
# Asterinas will automatically fall back to tty0 if hvc0 is not available.
# Note that currently the virtual terminal (tty0) can only work with
# linux-efi-handover64 and linux-efi-pe64 boot protocol.
ifeq ($(SCHEME), sifive_u)
CONSOLE ?= ttyS0
else
CONSOLE ?= hvc0
endif
# End of global build options.

# GDB debugging and profiling options.
GDB_TCP_PORT ?= 1234
GDB_PROFILE_FORMAT ?= flame-graph
GDB_PROFILE_COUNT ?= 200
GDB_PROFILE_INTERVAL ?= 0.1
# End of GDB options.

# The Makefile provides a way to run arbitrary tests in the kernel
# mode using the kernel command line.
# Here are the options for the auto test feature.
AUTO_TEST ?= none
# Specify whether to build conformance tests under `test/initramfs/src/conformance`.
ENABLE_CONFORMANCE_TEST ?= false
CONFORMANCE_TEST_SUITE ?= ltp
CONFORMANCE_TEST_WORKDIR ?= /tmp
# Comma-separated extra blocklists for conformance runners.
# - `gvisor` treats each entry as a directory relative to its runner directory,
#   and loads a per-test blocklist file from that directory.
# - `kselftest` treats each entry as a blocklist file relative to its runner
#   directory, and appends that file directly.
CONFORMANCE_TEST_EXTRA_BLOCKLISTS ?= ""
# Comma-separated tests to run within the selected conformance suite.
#
# This variable allows one to select one or multiple tests to run.
# When this environment variable is present,
# the blocklist of a conformance test will be ignored.
#
# - gvisor:    a test *binary* name, e.g. `epoll_test` (narrow the cases inside
#              it with `CONFORMANCE_TEST_GVISOR_FILTER`).
# - kselftest: a `<collection>:<case>` entry, e.g. `timers:posix_timers`.
# - ltp:       a syscall testcase id, e.g. `rename01`.
# - pjdfstest: a test case path, e.g. `rename/24.t`.
# - xfstests:  a test id, e.g. `generic/001`.
# - erofstest: a test id, e.g. `erofs/002`.
CONFORMANCE_TEST_SELECTOR ?= ""
# gVisor-only positive gtest filter, applied inside one selected gVisor test
# binary, e.g. `EpollTest.CloseFile:EpollTest.Oneshot`.
CONFORMANCE_TEST_GVISOR_FILTER ?= ""
# Parameters for xfstests.
XFSTESTS_FS_TYPE ?= ext2
XFSTESTS_RUNLIST ?= short.list
XFSTESTS_DISK_SIZE ?= 12G

# Parameters for pjdfstest. Supported value: 'ext2', 'ramfs'.
PJDFSTEST_FS_TYPE ?= ext2

# Specify whether to build regression tests under `test/initramfs/src/regression`.
ENABLE_REGRESSION_TEST ?= false
# End of auto test features.

# Network settings
# NETDEV possible values are user, tap, and none. SCHEME=microvm does not support none.
NETDEV ?= user
VHOST ?= off
# The name server listed by /etc/resolv.conf inside the Asterinas VM
DNS_SERVER ?= none
# End of network settings

# Virtio-fs settings. Set VIRTIOFS=on to attach a virtio-fs device. Set
# VIRTIOFS_SCRATCH=on to attach a second device (requires VIRTIOFS=on).
# VIRTIOFS_CACHE accepts auto, always, never, or metadata.
VIRTIOFS ?= off
VIRTIOFS_SCRATCH ?= off
VIRTIOFS_CACHE ?= auto
# End of Virtio-fs settings.

# NixOS settings
NIXOS_DISK_SIZE_IN_MB ?= 16384
NIXOS_DISABLE_SYSTEMD ?= false
# The following option is only effective when NIXOS_DISABLE_SYSTEMD is set to 'true'.
# Use a login shell to ensure that environment variables are initialized correctly.
NIXOS_STAGE_2_INIT ?= /bin/sh -l
# End of NixOS settings

# ISO installer settings
AUTO_INSTALL ?= true
# End of ISO installer settings

# Cachix binary cache settings
CACHIX_AUTH_TOKEN ?=
RELEASE_CACHIX_NAME ?= "aster-nixos-release"
RELEASE_SUBSTITUTER ?= https://aster-nixos-release.cachix.org
RELEASE_TRUSTED_PUBLIC_KEY ?= aster-nixos-release.cachix.org-1:xB6U/f5ck5vGDJZ04kPp3zGpZ4Nro9X4+TSSMAETVFE=
DEV_CACHIX_NAME ?= "aster-nixos-dev"
DEV_SUBSTITUTER ?= https://aster-nixos-dev.cachix.org
DEV_TRUSTED_PUBLIC_KEY ?= aster-nixos-dev.cachix.org-1:xrCbE2flfliFTQCY/2HeJoT2tCO+5kMTZeLIUH9lnIA=
# End of Cachix binary cache settings

# ========================= End of Makefile options. ==========================

export OSDK_TARGET_ARCH=$(TARGET_ARCH)

SHELL := /bin/bash

CARGO_OSDK := ~/.cargo/bin/cargo-osdk

# Common arguments for `cargo osdk` `build`, `run` and `test` commands.
CARGO_OSDK_COMMON_ARGS :=
CARGO_OSDK_KCMD_ARGS := --kcmd-args="console=$(CONSOLE)"
CARGO_OSDK_KCMD_ARGS += $(foreach arg,$(CMDLINE),--kcmd-args="$(arg)")
# The build arguments also apply to the `cargo osdk run` command.
CARGO_OSDK_BUILD_ARGS := --kcmd-args="loglevel=$(LOG_LEVEL)"
CARGO_OSDK_BUILD_ARGS += --kcmd-args="earlycon"
CARGO_OSDK_BUILD_ARGS += $(CARGO_OSDK_KCMD_ARGS)
CARGO_OSDK_TEST_ARGS :=

ifeq ($(AUTO_TEST), conformance)
ENABLE_CONFORMANCE_TEST := true
CARGO_OSDK_BUILD_ARGS += --kcmd-args="CONFORMANCE_TEST_SUITE=$(CONFORMANCE_TEST_SUITE)"
CARGO_OSDK_BUILD_ARGS += --kcmd-args="CONFORMANCE_TEST_WORKDIR=$(CONFORMANCE_TEST_WORKDIR)"
CARGO_OSDK_BUILD_ARGS += --kcmd-args="CONFORMANCE_TEST_EXTRA_BLOCKLISTS=$(CONFORMANCE_TEST_EXTRA_BLOCKLISTS)"
CARGO_OSDK_BUILD_ARGS += --kcmd-args="CONFORMANCE_TEST_SELECTOR=$(CONFORMANCE_TEST_SELECTOR)"
CARGO_OSDK_BUILD_ARGS += --kcmd-args="CONFORMANCE_TEST_GVISOR_FILTER=$(CONFORMANCE_TEST_GVISOR_FILTER)"
ifeq ($(CONFORMANCE_TEST_SUITE), xfstests)
include test/initramfs/src/conformance/xfstests/build_config.mk
CARGO_OSDK_BUILD_ARGS += --kcmd-args="XFSTESTS_FS_TYPE=$(XFSTESTS_FS_TYPE)"
CARGO_OSDK_BUILD_ARGS += --kcmd-args="XFSTESTS_RUNLIST=$(XFSTESTS_RUNLIST)"
CARGO_OSDK_BUILD_ARGS += --kcmd-args="XFSTESTS_TEST_DEV=$(XFSTESTS_TEST_DEV)"
CARGO_OSDK_BUILD_ARGS += --kcmd-args="XFSTESTS_SCRATCH_DEV=$(XFSTESTS_SCRATCH_DEV)"
else ifeq ($(CONFORMANCE_TEST_SUITE), erofstest)
include test/initramfs/src/conformance/erofstest/build_config.mk
endif
ifeq ($(CONFORMANCE_TEST_SUITE), pjdfstest)
CARGO_OSDK_BUILD_ARGS += --kcmd-args="PJDFSTEST_FS_TYPE=$(PJDFSTEST_FS_TYPE)"
endif
CARGO_OSDK_BUILD_ARGS += --init-args="/opt/run_conformance_test.sh"
else ifeq ($(AUTO_TEST), regression)
ENABLE_REGRESSION_TEST := true
CARGO_OSDK_BUILD_ARGS += --kcmd-args="INTEL_TDX=$(INTEL_TDX)"
CARGO_OSDK_BUILD_ARGS += --init-args="/test/run_regression_test.sh"
else ifeq ($(AUTO_TEST), boot)
CARGO_OSDK_BUILD_ARGS += --init-args="/test/boot_hello.sh"
else ifeq ($(AUTO_TEST), vsock)
ENABLE_REGRESSION_TEST := true
export VSOCK=on
CARGO_OSDK_BUILD_ARGS += --init-args="/test/run_vsock_test.sh"
endif

ifeq ($(RELEASE_LTO), 1)
CARGO_OSDK_COMMON_ARGS += --profile release-lto
OSTD_TASK_STACK_SIZE_IN_PAGES = 8
else ifeq ($(RELEASE), 1)
CARGO_OSDK_COMMON_ARGS += --release
	ifeq ($(TARGET_ARCH), riscv64)
	# FIXME: Unwinding in RISC-V seems to cost more stack space, so we increase
	# the stack size for it. This may need further investigation.
	# See https://github.com/asterinas/asterinas/pull/2383#discussion_r2307673156
	OSTD_TASK_STACK_SIZE_IN_PAGES = 16
	else
	OSTD_TASK_STACK_SIZE_IN_PAGES = 8
	endif
endif

ifneq ($(BENCHMARK), none)
ifeq ($(RUN_LINUX_INSTEAD), 1)
ifneq ($(INITRAMFS), on)
$(error Linux benchmarks require INITRAMFS=on)
endif
ifeq ($(NETDEV), none)
$(error Linux benchmarks require NETDEV=user or NETDEV=tap)
endif
endif
# The Asterinas init shell runs the benchmark script with these arguments.
CARGO_OSDK_BUILD_ARGS += --init-args="/benchmark/common/bench_runner.sh $(BENCHMARK) asterinas"
endif

ifeq ($(INTEL_TDX), 1)
	ifeq ($(filter $(ACCEPT_MEMORY_MODE),lazy eager),)
	$(error ACCEPT_MEMORY_MODE must be one of: lazy, eager)
	endif
BOOT_PROTOCOL = linux-efi-handover64
CARGO_OSDK_COMMON_ARGS += --scheme tdx
CARGO_OSDK_BUILD_ARGS += --kcmd-args="accept_memory=$(ACCEPT_MEMORY_MODE)"
CARGO_OSDK_TEST_ARGS += --kcmd-args="accept_memory=$(ACCEPT_MEMORY_MODE)"
endif

ifneq (,$(filter multiboot pvh,$(BOOT_PROTOCOL)))
BOOT_METHOD = vmm-direct
endif

ifeq ($(BOOT_PROTOCOL), pvh)
override FEATURES += pvh_boot
endif

ifeq ($(SCHEME), microvm)
BOOT_METHOD = vmm-direct
endif

ifeq ($(SCHEME), "")
	ifeq ($(TARGET_ARCH), riscv64)
	SCHEME = riscv
	else ifeq ($(TARGET_ARCH), loongarch64)
	SCHEME = loongarch
	else ifeq ($(TARGET_ARCH), aarch64)
	SCHEME = aarch64
	endif
endif

ifneq ($(SCHEME), "")
CARGO_OSDK_COMMON_ARGS += --scheme $(SCHEME)
else
CARGO_OSDK_COMMON_ARGS += --boot-method="$(BOOT_METHOD)"
endif

ifeq ($(COVERAGE), 1)
CARGO_OSDK_COMMON_ARGS += --coverage
endif

ifdef FEATURES
CARGO_OSDK_COMMON_ARGS += --features="$(FEATURES)"
endif
ifeq ($(NO_DEFAULT_FEATURES), 1)
CARGO_OSDK_COMMON_ARGS += --no-default-features
endif

# To test the linux-efi-handover64 boot protocol, we need to use Debian's
# GRUB release, which is installed in /usr/bin in our Docker image.
GRUB_MKRESCUE ?= /usr/bin/grub-mkrescue
ifeq ($(BOOT_PROTOCOL), linux-efi-handover64)
CARGO_OSDK_COMMON_ARGS += --grub-mkrescue="$(GRUB_MKRESCUE)" --grub-boot-protocol="linux"
else ifeq ($(BOOT_PROTOCOL), linux-efi-pe64)
CARGO_OSDK_COMMON_ARGS += --grub-boot-protocol="linux"
else ifeq ($(BOOT_PROTOCOL), linux-legacy32)
CARGO_OSDK_COMMON_ARGS += --linux-x86-legacy-boot --grub-boot-protocol="linux" --strip-elf
else ifeq ($(BOOT_PROTOCOL), pvh)
# PVH uses the vmm-direct boot method, so there is no GRUB boot protocol to pass.
else
CARGO_OSDK_COMMON_ARGS += --grub-boot-protocol=$(BOOT_PROTOCOL)
endif

# Share only the launch options that both commands accept.
# Passing all of `CARGO_OSDK_BUILD_ARGS` to `run-prebuilt` would also
# forward project build and GRUB flags, which it rejects.
KVM_AVAILABLE := $(shell [ -e /dev/kvm ] && [ "$$(uname -m)" = "$(TARGET_ARCH)" ] && echo yes)
CARGO_OSDK_RUN_ARGS :=
ifeq ($(ENABLE_KVM):$(KVM_AVAILABLE), 1:yes)
CARGO_OSDK_RUN_ARGS += --qemu-args="-accel kvm"
else ifneq ($(BENCHMARK), none)
# Benchmark results are comparable only if both guests use KVM.
# Check at launch so build targets still work without `/dev/kvm`.
ifneq ($(filter run_kernel,$(MAKECMDGOALS)),)
$(error Benchmarks require ENABLE_KVM=1, /dev/kvm and a matching host architecture)
endif
endif

# Skip GZIP to make encoding and decoding of initramfs faster
ifeq ($(INITRAMFS_SKIP_GZIP),1)
CARGO_OSDK_INITRAMFS_OPTION := --initramfs=$(abspath test/initramfs/build/initramfs.cpio)
else
CARGO_OSDK_INITRAMFS_OPTION := --initramfs=$(abspath test/initramfs/build/initramfs.cpio.gz)
endif

ifeq ($(INITRAMFS),on)
CARGO_OSDK_RUN_ARGS += $(CARGO_OSDK_INITRAMFS_OPTION)
endif

# The benchmark driver passes `VIRTIOFS_WORK_DIR` on the Make command line once
# the Linux benchmark's `virtiofsd` socket is ready.
# A stale environment variable must not suppress daemon startup.
BENCHMARK_VIRTIOFSD_DIR :=
ifeq ($(RUN_LINUX_INSTEAD):$(origin VIRTIOFS_WORK_DIR), 1:command line)
ifneq ($(BENCHMARK), none)
BENCHMARK_VIRTIOFSD_DIR := $(VIRTIOFS_WORK_DIR)
endif
endif
ifeq ($(BENCHMARK_VIRTIOFSD_DIR),)
CARGO_OSDK_VIRTIOFSD := ./tools/run_virtiofsd.sh --cache-mode $(VIRTIOFS_CACHE) --work-dir
ifeq ($(VIRTIOFS),on)
# The benchmark driver supplies and removes its own directory for Asterinas.
# Allocate a temporary directory only when the caller did not pass one.
ifneq ($(origin VIRTIOFS_WORK_DIR),command line)
VIRTIOFS_WORK_DIR := $(shell mktemp -d -p /tmp asterinas-virtiofs-XXXXXX)
endif
CARGO_OSDK_RUN_ARGS += --qemu-with-daemon="$(CARGO_OSDK_VIRTIOFSD) $(VIRTIOFS_WORK_DIR)"
endif
ifeq ($(VIRTIOFS_SCRATCH),on)
CARGO_OSDK_RUN_ARGS += --qemu-with-daemon="$(CARGO_OSDK_VIRTIOFSD) $(VIRTIOFS_WORK_DIR)/scratch"
endif
endif

CARGO_OSDK_COMMON_ARGS += $(CARGO_OSDK_RUN_ARGS)
CARGO_OSDK_BUILD_ARGS += $(CARGO_OSDK_COMMON_ARGS)
CARGO_OSDK_TEST_ARGS += $(CARGO_OSDK_COMMON_ARGS)

# Pass make variables to all subdirectory makes
export

# OSDK dependencies
OSDK_SRC_FILES := \
	$(shell find osdk/Cargo.toml osdk/Cargo.lock osdk/src -type f)

.PHONY: all
all: kernel

# Install or update OSDK from source
# To uninstall, do `cargo uninstall cargo-osdk`
.PHONY: install_osdk
install_osdk:
	@# The `OSDK_LOCAL_DEV` environment variable is used for local development
	@# without the need to publish the changes of OSDK's self-hosted
	@# dependencies to `crates.io`.
	@OSDK_LOCAL_DEV=1 cargo install cargo-osdk --path osdk

# This will install and update OSDK automatically
$(CARGO_OSDK): $(OSDK_SRC_FILES)
	@$(MAKE) --no-print-directory install_osdk

.PHONY: check_osdk
check_osdk:
	@./tools/clippy_check.sh osdk

.PHONY: test_osdk
test_osdk:
	@cd osdk && \
		OSDK_LOCAL_DEV=1 cargo build && \
		OSDK_LOCAL_DEV=1 cargo test

.PHONY: check_vdso
check_vdso:
	@# Checking `VDSO_LIBRARY_DIR` environment variable
	@if [ -z "$(VDSO_LIBRARY_DIR)" ]; then \
		echo "Error: the VDSO_LIBRARY_DIR environment variable must be given."; \
		echo "    This variable points to a directory that provides Linux's vDSO files,"; \
		echo "    which is required to build Asterinas. Search for VDSO_LIBRARY_DIR"; \
		echo "    in Asterinas's Dockerfile for more information."; \
		exit 1; \
	fi

.PHONY: initramfs
initramfs: check_vdso
	@$(MAKE) --no-print-directory -C test/initramfs initramfs-boot-images

.PHONY: rootfs
rootfs: check_vdso
	@$(MAKE) --no-print-directory -C test/initramfs rootfs-boot-images

# Build the kernel with an initramfs
.PHONY: kernel
kernel: $(CARGO_OSDK)
ifeq ($(INITRAMFS),on)
kernel: initramfs
else
kernel: rootfs
endif
kernel:
	@cd kernel && cargo osdk build $(CARGO_OSDK_BUILD_ARGS)

# Set `RUN_LINUX_INSTEAD=1` to boot Linux instead of the project kernel.
# Setting `LINUX_KERNEL` alone does not switch guests.
.PHONY: run_kernel
ifeq ($(RUN_LINUX_INSTEAD), 1)
# Never download over a caller's `LINUX_KERNEL`, even if it names the cache path.
ifeq ($(origin LINUX_KERNEL),undefined)
LINUX_KERNEL := /opt/linux_binary_cache/vmlinuz
run_kernel: $(LINUX_KERNEL)
$(LINUX_KERNEL):
	@mkdir -p "$(@D)"
	@./tools/atomic_wget.sh "$@" https://raw.githubusercontent.com/asterinas/linux_binary_cache/8e6e8ad382aac7e605d7a058811d09bce478cd7d/6.16.0/vmlinuz
endif

LINUX_RUN_ARGS := --manifest-path OSDK.toml --kernel "$$LINUX_KERNEL"
ifneq ($(BENCHMARK), none)
# Linux runs `bench_runner.sh` directly as init.
# Inheriting `sh -l` would put `sh` where the script expects the job name.
LINUX_RUN_ARGS += --scheme $(if $(filter 1,$(INTEL_TDX)),bench-linux-tdx,bench-linux) \
	--no-default-boot-args --kcmd-args="console=ttyS0" \
	--kcmd-args="rdinit=/benchmark/common/bench_runner.sh" \
	--kcmd-args="mitigations=off" --kcmd-args="hugepages=0" \
	--kcmd-args="transparent_hugepage=never" --kcmd-args="quiet" \
	--init-args="$(BENCHMARK)" --init-args="linux"
else
LINUX_RUN_ARGS += $(CARGO_OSDK_KCMD_ARGS)
ifeq ($(INTEL_TDX), 1)
LINUX_RUN_ARGS += --scheme tdx
else ifneq ($(SCHEME), "")
LINUX_RUN_ARGS += --scheme $(SCHEME)
endif
endif
endif

run_kernel: $(CARGO_OSDK)
ifeq ($(INITRAMFS),on)
run_kernel: initramfs
else
run_kernel: rootfs
endif
# Use `exec` so Make waits for OSDK to stop the VM and its daemons.
# The benchmark driver can reformat the disk as soon as Make returns.
# Linux needs an explicit `BOOT_METHOD` because `tools/qemu_args.sh` uses it
# to select firmware even though `run-prebuilt` ignores `boot.method`.
run_kernel:
ifeq ($(RUN_LINUX_INSTEAD), 1)
	@BOOT_METHOD=vmm-direct exec cargo osdk run-prebuilt $(LINUX_RUN_ARGS) $(CARGO_OSDK_RUN_ARGS)
else
	@cd kernel && exec cargo osdk run $(CARGO_OSDK_BUILD_ARGS)
# Check the running status of auto tests from the QEMU log
ifeq ($(AUTO_TEST), conformance)
	@tail --lines 100 qemu.log | grep -q "^All conformance tests passed." \
		|| (echo "Conformance test failed" && exit 1)
else ifeq ($(AUTO_TEST), regression)
	@tail --lines 100 qemu.log | grep -q "^All regression tests passed." \
		|| (echo "Regression test failed" && exit 1)
else ifeq ($(AUTO_TEST), boot)
	@tail --lines 100 qemu.log | grep -q "^Successfully booted." \
		|| (echo "Boot test failed" && exit 1)
else ifeq ($(AUTO_TEST), vsock)
	@tail --lines 100 qemu.log | grep -q "^Vsock test passed." \
		|| (echo "Vsock test failed" && exit 1)
endif
endif

# Build the Asterinas NixOS ISO installer image
.PHONY: iso
iso: BOOT_PROTOCOL = linux-efi-handover64
iso:
	@make kernel
	@if [ -n "$(NIXOS_TEST_SUITE)" ]; then \
		$(MAKE) --no-print-directory -C test/nixos iso; \
	else \
		./tools/nixos/build_iso.sh; \
	fi

# Build the Asterinas NixOS ISO installer image and then do installation
.PHONY: run_iso
run_iso: OVMF = off
run_iso:
	@./tools/nixos/run.sh iso

# Create an Asterinas NixOS installation on host
.PHONY: nixos
nixos: BOOT_PROTOCOL = linux-efi-handover64
nixos:
	@make kernel
	@if [ -n "$(NIXOS_TEST_SUITE)" ]; then \
		$(MAKE) --no-print-directory -C test/nixos nixos; \
	else \
		./tools/nixos/build_nixos.sh; \
	fi

# After creating a Asterinas NixOS installation (via either the `run_iso` or `nixos` target),
# run the NixOS
.PHONY: run_nixos
run_nixos: OVMF = off
run_nixos:
	@if [ -n "$(NIXOS_TEST_SUITE)" ]; then \
		$(MAKE) --no-print-directory -C test/nixos run_nixos; \
	else \
		./tools/nixos/run.sh nixos; \
	fi

# Build the Asterinas NixOS patched packages
.PHONY: cachix
cachix:
	@nix-build distro/cachix \
		--option extra-substituters "${RELEASE_SUBSTITUTER} ${DEV_SUBSTITUTER}" \
		--option extra-trusted-public-keys "${RELEASE_TRUSTED_PUBLIC_KEY} ${DEV_TRUSTED_PUBLIC_KEY}" \
		--out-link cachix.list

# Push the Asterinas NixOS patched packages to Cachix
.PHONY: push_cachix
push_cachix: USE_RELEASE_CACHE ?= 0
push_cachix: cachix
ifeq ($(USE_RELEASE_CACHE), 1)
	@cachix push $(RELEASE_CACHIX_NAME) < cachix.list
else
	@cachix push $(DEV_CACHIX_NAME) < cachix.list
endif

.PHONY: gdb_server
gdb_server: initramfs $(CARGO_OSDK)
	@cd kernel && cargo osdk run $(CARGO_OSDK_BUILD_ARGS) --gdb-server wait-client,vscode,addr=:$(GDB_TCP_PORT)

.PHONY: gdb_client
gdb_client: initramfs $(CARGO_OSDK)
	@cd kernel && cargo osdk debug $(CARGO_OSDK_BUILD_ARGS) --remote :$(GDB_TCP_PORT)

.PHONY: profile_server
profile_server: initramfs $(CARGO_OSDK)
	@cd kernel && cargo osdk run $(CARGO_OSDK_BUILD_ARGS) --gdb-server addr=:$(GDB_TCP_PORT)

.PHONY: profile_client
profile_client: initramfs $(CARGO_OSDK)
	@cd kernel && cargo osdk profile $(CARGO_OSDK_BUILD_ARGS) --remote :$(GDB_TCP_PORT) \
		--samples $(GDB_PROFILE_COUNT) --interval $(GDB_PROFILE_INTERVAL) --format $(GDB_PROFILE_FORMAT)

.PHONY: test
test: NON_DEFAULT_PACKAGE_NAMES = \
	$(shell ./tools/print_workspace_members.sh --non-default-ones --package-names)
test: TEST_PACKAGE_NAMES = \
	$(filter-out linux-bzimage-setup,$(NON_DEFAULT_PACKAGE_NAMES))
test:
	@if [ -n "$(TEST_PACKAGE_NAMES)" ]; then \
		cargo test $(addprefix -p ,$(TEST_PACKAGE_NAMES)); \
	fi
	@env -i PATH="$$PATH" ./test/test_run_kernel.sh

.PHONY: ktest
ktest: CONSOLE = ttyS0
ktest: initramfs $(CARGO_OSDK)
	@# cargo-osdk tests default workspace members.
	@# `linux-bzimage-setup` is left out of `default-members`
	@# because it is hard to unit test.
	@cargo osdk test $(CARGO_OSDK_TEST_ARGS)

.PHONY: docs
docs: private DEFAULT_PACKAGE_NAMES = \
	$(shell ./tools/print_workspace_members.sh --default-ones --package-names)
docs: private DEFAULT_NON_CORE_PACKAGE_NAMES = \
	$(filter-out aster-core,$(DEFAULT_PACKAGE_NAMES))
docs: private NON_DEFAULT_PACKAGE_NAMES = \
	$(shell ./tools/print_workspace_members.sh --non-default-ones --package-names)
docs: private DOC_NON_DEFAULT_PACKAGE_NAMES = \
	$(filter-out linux-bzimage-setup,$(NON_DEFAULT_PACKAGE_NAMES))
docs: $(CARGO_OSDK)
	@if [ -n "$(DEFAULT_NON_CORE_PACKAGE_NAMES)" ]; then \
		RUSTDOCFLAGS="-Dwarnings" cargo osdk doc $(addprefix -p ,$(DEFAULT_NON_CORE_PACKAGE_NAMES)) --no-deps; \
	fi
	@if [ -n "$(DOC_NON_DEFAULT_PACKAGE_NAMES)" ]; then \
		RUSTDOCFLAGS="-Dwarnings" cargo doc $(addprefix -p ,$(DOC_NON_DEFAULT_PACKAGE_NAMES)) --no-deps; \
	fi
	@# The aster-core crate is primarily composed of private items.
	@# Include --document-private-items to fully check internal documentation.
	@RUSTDOCFLAGS="-Dwarnings --document-private-items -Arustdoc::private_intra_doc_links" \
		cargo osdk doc -p aster-core --no-deps
	@if [ "$(TARGET_ARCH)" = "x86_64" ]; then \
		cd ostd/libs/linux-bzimage/setup && RUSTDOCFLAGS="-Dwarnings" cargo osdk doc --no-deps; \
	fi

.PHONY: format
format:
	@# Trim trailing whitespace from all git-tracked, non-patch files
	@# NOTE: `--git-dir` will suppress "detected dubious ownership in repository" errors
	@git --git-dir=$$PWD/.git ls-files --no-directory | \
		grep -v '[.]patch$$' | \
		grep -v '^.claude/skills/aster-code-review$$' `# This is a symbolic link` | \
		xargs sed -i 's/ *$$//'
	@
	@# Format the code using various tools
	@./tools/format_all.sh
	@./tools/nixfmt.sh flake.nix distro tools/dev_env/nix
	@$(MAKE) --no-print-directory -C test/initramfs format
	@$(MAKE) --no-print-directory -C test/nixos format

.PHONY: check
check: private WORKSPACE_MEMBER_DIRS = \
	$(shell ./tools/print_workspace_members.sh)
check: $(CARGO_OSDK)
	@# Check if any git-tracked, non-patch files contain trailing whitespace
	@# NOTE: `--git-dir` will suppress "detected dubious ownership in repository" errors
	@if git --git-dir=$$PWD/.git grep -n ' $$' -- ':!*.patch' ; then \
		echo "Error: Files (as listed above) contain trailing whitespaces"; \
		exit 1; \
	fi
	@
	@# Check if all workspace members enable workspace lints
	@for dir in $(WORKSPACE_MEMBER_DIRS); do \
		if [[ "$$(tail -2 $$dir/Cargo.toml)" != "[lints]"$$'\n'"workspace = true" ]]; then \
			echo "Error: Workspace lints in $$dir are not enabled"; \
			exit 1; \
		fi; \
	done
	@
	@# Check formatting issues of the Rust code
	@./tools/format_all.sh --check
	@
	@# Check compilation of the Rust code
	@./tools/clippy_check.sh workspace
	@
	@# Check Nix formatting
	@./tools/nixfmt.sh --check flake.nix distro tools/dev_env/nix
	@
	@# Check formatting issues of the C code and Nix files (regression tests)
	@$(MAKE) --no-print-directory -C test/initramfs check
	@
	@# Check formatting issues of the Rust code in NixOS tests
	@$(MAKE) --no-print-directory -C test/nixos check
	@
	@# Check typos
	@typos

.PHONY: clean
clean:
	@echo "Cleaning up Asterinas workspace target files"
	@cargo clean
	@echo "Cleaning up OSDK workspace target files"
	@cd osdk && cargo clean
	@echo "Cleaning up mdBook output files"
	@cd book && mdbook clean
	@echo "Cleaning up test target files"
	@$(MAKE) --no-print-directory -C test/initramfs clean
	@echo "Uninstalling OSDK"
	@rm -f $(CARGO_OSDK)
