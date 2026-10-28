# SPDX-License-Identifier: MPL-2.0

include ../../../common/Makefile

# Pass the same quoted slot numbers that `tools/qemu_args.sh` uses to the C tests.
Q35_PCI_SLOTS := $(shell grep '^Q35_' "$(Q35_DEVICES_CONFIG)")
C_FLAGS += $(foreach slot,$(Q35_PCI_SLOTS),-D'$(slot)')

$(C_OBJS): $(Q35_DEVICES_CONFIG)
