// SPDX-License-Identifier: MPL-2.0

#include "../../../../common/test.h"
#include "common.h"

static const struct device_attribute pci_attributes[] = {
	{ "vendor", 0444 },   { "device", 0444 }, { "class", 0444 },
	{ "revision", 0444 }, { NULL, 0 },
};

/* These devices are only configured by the normal Q35 configuration. */
static const struct device_spec normal_devices[] = {
	/* VGA controller, automatically assigned `00:01.0` in the default configuration. */
	{
		.path = "/sys/devices/pci0000:00/0000:00:01.0",
		.subsystem = "/sys/bus/pci",
		.attributes = pci_attributes,
	},
	/*
	 * NVMe controller backed by `nvme0n1.img` through `drive=nvme0n1`.
	 * `bus=pcie.0,addr=0x4` selects bus 0, device 4, with function 0 by default.
	 */
	{
		.path = "/sys/devices/pci0000:00/0000:00:04.0",
		.subsystem = "/sys/bus/pci",
		.driver = "/sys/bus/pci/drivers/nvme",
		.attributes = pci_attributes,
	},
};

FN_TEST(normal_devices)
{
	for (size_t i = 0; i < ARRAY_SIZE(normal_devices); i++)
		TEST_SUCC(check_device(&normal_devices[i]));
}
END_TEST()
