# SPDX-License-Identifier: MPL-2.0

EROFSTEST_DISK_SIZE ?= 1G

ifdef BUILD_DIR
EROFSTEST_HOST_TOOLS := $(BUILD_DIR)/erofstest-host-tools
EROFSTEST_PREPARE := $(EROFSTEST_HOST_TOOLS)/erofstest/prepare.sh
endif

ifeq ($(ENABLE_CONFORMANCE_TEST), true)
ifeq ($(CONFORMANCE_TEST_SUITE), erofstest)
EROFSTEST_NEEDS_BLOCK_DEVICES := true
endif
endif
