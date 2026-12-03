// SPDX-License-Identifier: MPL-2.0

#include <stdlib.h>
#include <string.h>

#include "../../../common/test.h"
#include "common.h"

/* The reference Q35 guest's VGA controller provides the boot framebuffer. */
#define SIMPLEFB_DEVICE_PATH \
	"/sys/devices/pci0000:00/0000:00:01.0/simple-framebuffer.0"

static const struct device_attribute fb_attributes[] = {
	{ "stride", 0444 },
	{ NULL, 0 },
};

static const struct device_node fb_node = { "/dev/fb0", S_IFCHR | 0600 };
static const struct device_node drm_node = { "/dev/dri/card0", S_IFCHR | 0600 };

static const struct device_spec display_devices[] = {
	{
		.path = SIMPLEFB_DEVICE_PATH,
		.subsystem = "/sys/bus/platform",
		.driver = "/sys/bus/platform/drivers/simple-framebuffer",
	},
	{
		.path = SIMPLEFB_DEVICE_PATH "/graphics/fb0",
		.subsystem = "/sys/class/graphics",
		.device_link = SIMPLEFB_DEVICE_PATH,
		.attributes = fb_attributes,
		.node = &fb_node,
	},
	{
		.path = SIMPLEFB_DEVICE_PATH "/drm/card0",
		.subsystem = "/sys/class/drm",
		.device_link = SIMPLEFB_DEVICE_PATH,
		.node = &drm_node,
	},
};

FN_TEST(simpledrm_devices)
{
	const char *expected = getenv("EXPECT_BOOT_FRAMEBUFFER");
	SKIP_TEST_IF(expected && !strcmp(expected, "0"));

	for (size_t i = 0; i < ARRAY_SIZE(display_devices); i++)
		TEST_SUCC(check_device(&display_devices[i]));
}
END_TEST()
