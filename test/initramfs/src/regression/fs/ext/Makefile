# SPDX-License-Identifier: MPL-2.0

include ../../common/Makefile

TEST_LISTS := tests.list blocklist.ext2 blocklist.ext4
TEST_LIST_OUTPUTS := $(addprefix $(OBJ_OUTPUT_DIR)/,$(TEST_LISTS))

$(TEST_LIST_OUTPUTS): $(OBJ_OUTPUT_DIR)/%: % | $(OBJ_OUTPUT_DIR)
	@cp $< $@

all: $(TEST_LIST_OUTPUTS)
