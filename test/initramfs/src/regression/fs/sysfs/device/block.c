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
		.path = Q35_PCI_PATH(Q35_EXT2_SLOT) "/virtio[0-9]*/block/vda",
		.subsystem = "/sys/class/block",
		.device_link = Q35_PCI_PATH(Q35_EXT2_SLOT) "/virtio[0-9]*",
		.attributes = disk_attributes,
		.node = &vda_node,
	},
	{
		.path = Q35_PCI_PATH(Q35_EXFAT_SLOT) "/virtio[0-9]*/block/vdb",
		.subsystem = "/sys/class/block",
		.device_link = Q35_PCI_PATH(Q35_EXFAT_SLOT) "/virtio[0-9]*",
		.attributes = disk_attributes,
		.node = &vdb_node,
	},
	{
		.path = Q35_PCI_PATH(Q35_LTP_SLOT) "/virtio[0-9]*/block/vdc",
		.subsystem = "/sys/class/block",
		.device_link = Q35_PCI_PATH(Q35_LTP_SLOT) "/virtio[0-9]*",
		.attributes = disk_attributes,
		.node = &vdc_node,
	},
};

static const struct device_spec nvme_namespace = {
	.path = Q35_PCI_PATH(Q35_NVME_SLOT) "/nvme/nvme0/nvme0n1",
	.subsystem = "/sys/class/block",
	.device_link = Q35_PCI_PATH(Q35_NVME_SLOT) "/nvme/nvme0",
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
