# SPDX-License-Identifier: MPL-2.0

# Set to false to disable journaling on the ext4 data disk and on the
# test and scratch devices used by ext4 xfstests.
EXT4_JOURNAL ?= true

EXT4_BASE_FEATURES := extent,filetype,^metadata_csum,^64bit,^flex_bg,^inline_data,^resize_inode,^dir_index,^huge_file,^dir_nlink,^extra_isize
# Use the traditional orphan list until the driver supports orphan_file.
EXT4_JOURNALED_FEATURES := $(EXT4_BASE_FEATURES),^orphan_file,has_journal

ifeq ($(EXT4_JOURNAL),true)
EXT4_IMAGE_NAME := ext4-journal.img
EXT4_SUPPORTED_FEATURES := $(EXT4_JOURNALED_FEATURES)
else ifeq ($(EXT4_JOURNAL),false)
EXT4_IMAGE_NAME := ext4-nojournal.img
EXT4_SUPPORTED_FEATURES := $(EXT4_BASE_FEATURES),^has_journal
else
$(error EXT4_JOURNAL must be true or false)
endif
