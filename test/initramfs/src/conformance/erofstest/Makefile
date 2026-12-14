# SPDX-License-Identifier: MPL-2.0

MKFILE_PATH := $(abspath $(lastword $(MAKEFILE_LIST)))
CUR_DIR := $(patsubst %/,%,$(dir $(MKFILE_PATH)))
INITRAMFS ?= $(CUR_DIR)/../../../build/initramfs
EROFSTEST_PREBUILT_DIR ?= /tmp
EROFSTEST_DIR := $(INITRAMFS)/opt/erofstest

.PHONY: all
all: $(EROFSTEST_DIR)

$(EROFSTEST_DIR):
	@mkdir -p $@
	@cp -rL $(EROFSTEST_PREBUILT_DIR)/erofstest/* $@/

.PHONY: clean
clean:
	@rm -rf $(EROFSTEST_DIR)
