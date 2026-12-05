# SPDX-License-Identifier: MPL-2.0

SUBDIRS := generic lib profiles specific

include ../common/Makefile

all: $(OBJ_OUTPUT_DIR)/tests.list

$(OBJ_OUTPUT_DIR)/tests.list: tests.list | $(OBJ_OUTPUT_DIR)
	@cp $< $@
