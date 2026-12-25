# SPDX-License-Identifier: MPL-2.0

# Enable journaling by default only for EXT4 xfstests.
ifeq ($(ENABLE_CONFORMANCE_TEST):$(CONFORMANCE_TEST_SUITE):$(XFSTESTS_FS_TYPE),true:xfstests:ext4)
EXT4_JOURNAL ?= true
else
EXT4_JOURNAL ?= false
endif

EXT4_BASE_FEATURES := extent,filetype,^metadata_csum,^64bit,^flex_bg,^inline_data,^resize_inode,^dir_index,^huge_file,^dir_nlink,^extra_isize

ifeq ($(EXT4_JOURNAL),true)
EXT4_IMAGE_NAME := ext4-journal.img
# Use the traditional orphan list until the driver supports orphan_file.
EXT4_SUPPORTED_FEATURES := $(EXT4_BASE_FEATURES),has_journal,^orphan_file
else ifeq ($(EXT4_JOURNAL),false)
EXT4_IMAGE_NAME := ext4-nojournal.img
EXT4_SUPPORTED_FEATURES := $(EXT4_BASE_FEATURES),^has_journal
else
$(error EXT4_JOURNAL must be true or false)
endif
