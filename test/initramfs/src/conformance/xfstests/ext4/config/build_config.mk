# SPDX-License-Identifier: MPL-2.0

XFSTESTS_NEEDS_BLOCK_DEVICES := true
# Keep separate test and scratch images for each journal mode.
XFSTESTS_IMAGE_SUFFIX := -$(basename $(EXT4_IMAGE_NAME))

# Keep the host images and the guest's scratch reformats in sync.
XFSTESTS_MKFS := mkfs.ext4 -F -b 4096 -I 256 -O $(EXT4_SUPPORTED_FEATURES)
XFSTESTS_KCMD_ARGS += XFSTESTS_EXT4_FEATURES=$(EXT4_SUPPORTED_FEATURES)
