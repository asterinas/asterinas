# SPDX-License-Identifier: MPL-2.0

TARGET_ARCH ?= x86_64
SMP ?= 1
VERBOSE ?= 1
ENABLE_CONFORMANCE_TEST ?= false
CONFORMANCE_TEST_SUITE ?= ltp
CONFORMANCE_TEST_WORKDIR ?= /tmp
CONFORMANCE_TEST_SELECTOR ?=
ENABLE_REGRESSION_TEST ?= false
# Specify platform macros when building regression tests (supported: asterinas, linux).
# - asterinas: Define both `__asterinas__` and `__linux__`. Tests may fail in Linux.
# - linux: Define only `__linux__`. Tests may fail in Asterinas.
REGRESSION_TEST_PLATFORM ?= asterinas
DNS_SERVER ?= none
# Set Nix's cached tarballs to be live for a longer period of time (30 days) to avoid network traffics.
# Nix's default value is rather small (1 hour or 3600 seconds).
NIXPKGS_CACHE_TTL := 2592000 # In seconds
MKFILE_PATH := $(abspath $(lastword $(MAKEFILE_LIST)))
CUR_DIR := $(patsubst %/,%,$(dir $(MKFILE_PATH)))
BUILD_DIR := $(CUR_DIR)/build
# Directory for the result links of the prebuilt targets. The default is Nix's GC root directory,
# so that `make nix_gc` keeps the packages, but only root can write there. Other users, such as
# CI runners, set a writable directory instead. Nix then records each link as a GC root itself.
PREBUILT_ROOT ?= /nix/var/nix/gcroots/auto
# Make the Nix commands below use the Cachix caches from `nixConfig` in `flake.nix`. Nix reads
# `nixConfig` only for flake commands such as `nix develop`, so `make` and the Docker image build
# would otherwise compile packages that the caches already have. Skip this on hosts without Nix,
# so that targets such as `clean` still work.
ifneq ($(shell command -v nix-instantiate),)
FLAKE_NIX_SETTING = $(subst ",,$(shell nix-instantiate --eval -E \
	'toString (import $(CUR_DIR)/../../flake.nix).nixConfig.$(1)'))
define NIX_CONFIG :=
$(NIX_CONFIG)
extra-substituters = $(call FLAKE_NIX_SETTING,extra-substituters)
extra-trusted-public-keys = $(call FLAKE_NIX_SETTING,extra-trusted-public-keys)
endef
export NIX_CONFIG
endif
INITRAMFS_DIR := $(BUILD_DIR)/initramfs
ROOTFS_IMAGE := $(BUILD_DIR)/rootfs.img
INITRAMFS_SKIP_GZIP ?= 0
ifeq ($(INITRAMFS_SKIP_GZIP),1)
INITRAMFS_IMAGE := $(BUILD_DIR)/initramfs.cpio
INITRAMFS_COMPRESSED := false
else
INITRAMFS_IMAGE := $(BUILD_DIR)/initramfs.cpio.gz
INITRAMFS_COMPRESSED := true
endif

XFSTESTS_FS_TYPE ?= ext2
XFSTESTS_DISK_SIZE ?= 12G
include $(CUR_DIR)/ext4.mk
include $(CUR_DIR)/src/conformance/xfstests/build_config.mk
include $(CUR_DIR)/src/conformance/erofstest/build_config.mk

EXT2_IMAGE := $(BUILD_DIR)/ext2.img
EXT4_IMAGE := $(BUILD_DIR)/$(EXT4_IMAGE_NAME)
EXFAT_IMAGE := $(BUILD_DIR)/exfat.img
LTP_DEV_IMAGE := $(BUILD_DIR)/ltp_dev.img
SSD_IMAGE := $(BUILD_DIR)/nvme0n1.img
XFSTESTS_TEST_IMAGE := $(BUILD_DIR)/xfstests_test$(XFSTESTS_IMAGE_SUFFIX).img
XFSTESTS_SCRATCH_IMAGE := $(BUILD_DIR)/xfstests_scratch$(XFSTESTS_IMAGE_SUFFIX).img
EROFSTEST_SCRATCH_IMAGE := $(BUILD_DIR)/erofstest_scratch.img
EROFSTEST_SCRATCH2_IMAGE := $(BUILD_DIR)/erofstest_scratch2.img
EROFSTEST_MATERIALS_IMAGE := $(BUILD_DIR)/erofstest_materials.img

# Include benchmark, if BENCHMARK is set.
ifeq ($(BENCHMARK), none)
ENABLE_BENCHMARK_TEST = false
else
ENABLE_BENCHMARK_TEST = true
endif

# Decreases the level of verbosity of diagnostic messages from Nix.
ifeq ($(VERBOSE), 0)
NIX_QUIET = --quiet -Q
endif

BOOT_IMAGE_NIX_ARGS := \
	--tarball-ttl $(NIXPKGS_CACHE_TTL) \
	--argstr target $(TARGET_ARCH) \
	--arg enableBenchmarkTest $(ENABLE_BENCHMARK_TEST) \
	--arg enableConformanceTest $(ENABLE_CONFORMANCE_TEST) \
	--arg enableRegressionTest $(ENABLE_REGRESSION_TEST) \
	--argstr benchmarkName $(BENCHMARK) \
	--argstr conformanceTestSuite $(CONFORMANCE_TEST_SUITE) \
	--argstr conformanceTestWorkDir $(CONFORMANCE_TEST_WORKDIR) \
	--argstr conformanceTestSelector "$(CONFORMANCE_TEST_SELECTOR)" \
	--argstr regressionTestPlatform $(REGRESSION_TEST_PLATFORM) \
	--argstr dnsServer ${DNS_SERVER} \
	--arg smp $(SMP)

.PHONY: initramfs-boot-images
initramfs-boot-images: $(INITRAMFS_IMAGE) data-disk-images

.PHONY: data-disk-images
data-disk-images: $(EXT2_IMAGE) $(EXT4_IMAGE) $(EXFAT_IMAGE)

ifneq ($(TARGET_ARCH), loongarch64)
data-disk-images: $(LTP_DEV_IMAGE) $(SSD_IMAGE)

ifeq ($(XFSTESTS_NEEDS_BLOCK_DEVICES), true)
data-disk-images: $(XFSTESTS_TEST_IMAGE) $(XFSTESTS_SCRATCH_IMAGE)
else ifeq ($(EROFSTEST_NEEDS_BLOCK_DEVICES), true)
data-disk-images: $(EROFSTEST_MATERIALS_IMAGE) $(EROFSTEST_SCRATCH_IMAGE) $(EROFSTEST_SCRATCH2_IMAGE)
endif
endif

.PHONY: $(INITRAMFS_IMAGE)
$(INITRAMFS_IMAGE): $(INITRAMFS_DIR)
ifeq ($(TARGET_ARCH), loongarch64)
	@# Older LoongArch builds left an empty file where Nix now creates a symlink.
	@if [ -f "$@" ] && [ ! -L "$@" ] && [ ! -s "$@" ]; then \
		rm -f -- "$@"; \
	fi
endif
	@nix-build \
		$(BOOT_IMAGE_NIX_ARGS) \
		--arg initramfsCompressed $(INITRAMFS_COMPRESSED) \
		--out-link $@ \
		nix -A initramfs-image

.PHONY: $(INITRAMFS_DIR)
$(INITRAMFS_DIR):
	@nix-build \
		$(BOOT_IMAGE_NIX_ARGS) \
		--out-link $@ \
		nix -A initramfs

.PHONY: rootfs-image
rootfs-image: $(ROOTFS_IMAGE)

.PHONY: rootfs-boot-images
ifeq ($(TARGET_ARCH), loongarch64)
rootfs-boot-images:
	$(error Rootfs image is not supported for loongarch64)
else
rootfs-boot-images: rootfs-image data-disk-images
endif

.PHONY: $(ROOTFS_IMAGE)
$(ROOTFS_IMAGE):
	@nix-build \
		$(BOOT_IMAGE_NIX_ARGS) \
		--out-link $@ \
		nix -A rootfs-image

# Prebuild x86_64 packages
x86_64_pkgs:
	@nix-build \
		nix/default.nix \
		--tarball-ttl $(NIXPKGS_CACHE_TTL) \
		$(NIX_QUIET) \
		--argstr target x86_64 \
		--arg enableBenchmarkTest true \
		--arg enableConformanceTest true \
		--out-link $(PREBUILT_ROOT)/x86_64-pkgs \
		-A busybox \
		-A benchmark.fio \
		-A benchmark.hackbench \
		-A benchmark.iperf3 \
		-A benchmark.lmbench \
		-A benchmark.memcached \
		-A benchmark.nginx \
		-A benchmark.redis \
		-A benchmark.schbench \
		-A benchmark.sqlite-speedtest1 \
		-A benchmark.sysbench \
		-A conformance.erofstest \
		-A conformance.erofstestHost \
		-A conformance.gvisor \
		-A conformance.kselftest \
		-A conformance.ltp \
		-A conformance.pjdfstest \
		-A conformance.xfstests \
		-A regression.package

# Prebuild riscv64 packages
# Note: This may cause GitHub Runner ResourceExhausted errors when publish nix docker image.
# If such errors occur, try building each package individually and clear the build cache.
riscv64_pkgs:
	@nix-build \
		nix/default.nix \
		--tarball-ttl $(NIXPKGS_CACHE_TTL) \
		$(NIX_QUIET) \
		--argstr target riscv64 \
		--arg enableBenchmarkTest false \
		--arg enableConformanceTest true \
		--out-link $(PREBUILT_ROOT)/riscv64-pkgs \
		-A busybox \
		-A conformance.ltp \
		-A regression.package

# Prebuild aarch64 packages
# Note: This may cause GitHub Runner ResourceExhausted errors when publish nix docker image.
# If such errors occur, try building each package individually and clear the build cache.
aarch64_pkgs:
	@nix-build \
		nix/default.nix \
		--tarball-ttl $(NIXPKGS_CACHE_TTL) \
		$(NIX_QUIET) \
		--argstr target aarch64 \
		--arg enableBenchmarkTest false \
		--arg enableConformanceTest true \
		--out-link $(PREBUILT_ROOT)/aarch64-pkgs \
		-A busybox \
		-A conformance.ltp \
		-A regression.package

# Prebuild loongarch64 packages
loongarch64_pkgs:
	@nix-build \
		nix/default.nix \
		--tarball-ttl $(NIXPKGS_CACHE_TTL) \
		$(NIX_QUIET) \
		--argstr target loongarch64 \
		--out-link $(PREBUILT_ROOT)/loongarch64-pkgs \
		-A busybox

install_host_pkgs:
	@nix-env \
		--file nix/default.nix \
		--tarball-ttl $(NIXPKGS_CACHE_TTL) \
		--install \
		-A apacheHttpd \
		-A iperf3 \
		-A libmemcached \
		-A lmbench \
		-A redis

nix_gc:
	@nix-collect-garbage -d

# This target is used to accelerate CI workflows, e.g., `benchmark_x86` and `benchmark_x86_tdx`.
initramfs_pkgs:
	@nix-build \
		nix/default.nix \
		--tarball-ttl $(NIXPKGS_CACHE_TTL) \
		$(NIX_QUIET) \
		--argstr target x86_64 \
		--arg enableBenchmarkTest true \
		--out-link $(PREBUILT_ROOT)/x86_64-initramfs-with-benchmark \
		-A initramfs-image

$(EXT2_IMAGE):
	@mkdir -p $(BUILD_DIR)
	@truncate -s 2G $(EXT2_IMAGE)
	@mke2fs -t ext2 -F $(EXT2_IMAGE)

$(EXT4_IMAGE):
	@mkdir -p $(BUILD_DIR)
	@truncate -s 128M $@
	@mke2fs -q -F -t ext4 -b 4096 -I 256 \
		-O $(EXT4_SUPPORTED_FEATURES) $@

$(EXFAT_IMAGE):
	@mkdir -p $(BUILD_DIR)
	@truncate -s 512M $(EXFAT_IMAGE)
	@mkfs.exfat $(EXFAT_IMAGE)

$(LTP_DEV_IMAGE):
	@mkdir -p $(BUILD_DIR)
	@truncate -s 512M $(LTP_DEV_IMAGE)
	@mke2fs -t ext2 -F $(LTP_DEV_IMAGE)

$(SSD_IMAGE):
	@mkdir -p $(BUILD_DIR)
	@truncate -s 2G $(SSD_IMAGE)
	@mke2fs -t ext2 -F $(SSD_IMAGE)

$(XFSTESTS_TEST_IMAGE):
	@mkdir -p $(BUILD_DIR)
	@truncate -s $(XFSTESTS_DISK_SIZE) $@
	@$(XFSTESTS_MKFS) $@

$(XFSTESTS_SCRATCH_IMAGE):
	@mkdir -p $(BUILD_DIR)
	@truncate -s $(XFSTESTS_DISK_SIZE) $@
	@$(XFSTESTS_MKFS) $@

.PHONY: $(EROFSTEST_MATERIALS_IMAGE) $(EROFSTEST_SCRATCH_IMAGE) $(EROFSTEST_SCRATCH2_IMAGE)

$(EROFSTEST_MATERIALS_IMAGE):
	@mkdir -p $(BUILD_DIR)
	@nix-build \
		--tarball-ttl $(NIXPKGS_CACHE_TTL) \
		$(NIX_QUIET) \
		--out-link $(EROFSTEST_HOST_TOOLS) \
		nix -A conformance.erofstestHost
	@$(EROFSTEST_PREPARE) "$@" "$(CONFORMANCE_TEST_SELECTOR)"

$(EROFSTEST_SCRATCH_IMAGE):
	@mkdir -p $(BUILD_DIR)
	@truncate -s $(EROFSTEST_DISK_SIZE) $@

$(EROFSTEST_SCRATCH2_IMAGE):
	@mkdir -p $(BUILD_DIR)
	@truncate -s $(EROFSTEST_DISK_SIZE) $@

.PHONY: format
format:
	@$(MAKE) --no-print-directory -C src/regression format
	@../../tools/nixfmt.sh nix

.PHONY: check
check:
	@$(MAKE) --no-print-directory -C src/regression check
	@../../tools/nixfmt.sh --check nix

.PHONY: clean
clean:
	@rm -rf $(BUILD_DIR)
