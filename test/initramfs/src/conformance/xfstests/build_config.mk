# SPDX-License-Identifier: MPL-2.0

ifeq ($(ENABLE_CONFORMANCE_TEST), true)
ifeq ($(CONFORMANCE_TEST_SUITE), xfstests)
XFSTESTS_KCMD_ARGS :=
include $(dir $(lastword $(MAKEFILE_LIST)))$(XFSTESTS_FS_TYPE)/config/build_config.mk
XFSTESTS_TEST_DEV ?= /dev/vde
XFSTESTS_SCRATCH_DEV ?= /dev/vdf

# Only the top-level Makefile builds the OSDK command. The initramfs
# sub-make includes this file again with the command already in its environment.
ifeq ($(origin CARGO_OSDK_BUILD_ARGS),file)
CARGO_OSDK_BUILD_ARGS += $(foreach arg,$(XFSTESTS_KCMD_ARGS),--kcmd-args="$(arg)")
endif
endif
endif
