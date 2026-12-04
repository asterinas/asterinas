# SPDX-License-Identifier: MPL-2.0

APPARMOR_PREBUILT_DIR ?= /opt/apparmor
MKFILE_PATH := $(abspath $(lastword $(MAKEFILE_LIST)))
CUR_DIR := $(patsubst %/,%,$(dir $(MKFILE_PATH)))
INITRAMFS ?= $(CUR_DIR)/../../../build/initramfs
TARGET_DIR := $(INITRAMFS)/opt/apparmor

.PHONY: all
all: $(TARGET_DIR)

$(TARGET_DIR):
	@mkdir -p $@
	@cp -r $(APPARMOR_PREBUILT_DIR)/. $@/

.PHONY: clean
clean:
	@rm -rf $(TARGET_DIR)
