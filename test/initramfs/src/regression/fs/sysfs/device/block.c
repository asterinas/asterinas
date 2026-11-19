// SPDX-License-Identifier: MPL-2.0

#include "../../../common/test.h"
#include "common.h"

static const struct device_attribute disk_attributes[] = {
	{ "dev", 0444 },
	{ "size", 0444 },
	{ NULL, 0 },
};

static const struct device_node vda_node = {
	.path = "/dev/vda",
	.mode = S_IFBLK | 0600,
};

static const struct device_node vdb_node = {
	.path = "/dev/vdb",
	.mode = S_IFBLK | 0600,
};

static const struct device_node vdc_node = {
	.path = "/dev/vdc",
	.mode = S_IFBLK | 0600,
};

static const struct device_node nvme0n1_node = {
	.path = "/dev/nvme0n1",
	.mode = S_IFBLK | 0600,
};

static const struct device_spec virtio_disks[] = {
	{
		.path = "/sys/devices/pci0000:00/0000:00:06.0/virtio[0-9]*/block/vda",
		.subsystem = "/sys/class/block",
		.device_link =
			"/sys/devices/pci0000:00/0000:00:06.0/virtio[0-9]*",
		.attributes = disk_attributes,
		.node = &vda_node,
	},
	{
		.path = "/sys/devices/pci0000:00/0000:00:07.0/virtio[0-9]*/block/vdb",
		.subsystem = "/sys/class/block",
		.device_link =
			"/sys/devices/pci0000:00/0000:00:07.0/virtio[0-9]*",
		.attributes = disk_attributes,
		.node = &vdb_node,
	},
	{
		.path = "/sys/devices/pci0000:00/0000:00:08.0/virtio[0-9]*/block/vdc",
		.subsystem = "/sys/class/block",
		.device_link =
			"/sys/devices/pci0000:00/0000:00:08.0/virtio[0-9]*",
		.attributes = disk_attributes,
		.node = &vdc_node,
	},
};

static const struct device_spec nvme_namespace = {
	.path = "/sys/devices/pci0000:00/0000:00:04.0/nvme/nvme0/nvme0n1",
	.subsystem = "/sys/class/block",
	.device_link = "/sys/devices/pci0000:00/0000:00:04.0/nvme/nvme0",
	.attributes = disk_attributes,
	.node = &nvme0n1_node,
};

FN_TEST(virtio_disks)
{
	for (size_t i = 0; i < ARRAY_SIZE(virtio_disks); i++)
		TEST_SUCC(check_device(&virtio_disks[i]));
}
END_TEST()

FN_TEST(nvme_namespace)
{
	/* The TDX Q35 configuration has no NVMe controller. */
	const char *intel_tdx = getenv("INTEL_TDX");
	SKIP_TEST_IF(intel_tdx && !strcmp(intel_tdx, "1"));

	TEST_SUCC(check_device(&nvme_namespace));
}
END_TEST()
