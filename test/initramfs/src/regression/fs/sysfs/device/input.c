// SPDX-License-Identifier: MPL-2.0

#include <unistd.h>

#include "../../../common/test.h"
#include "common.h"

static const struct device_attribute input_attributes[] = {
	{ "name", 0444 },
	{ "phys", 0444 },
	{ "uniq", 0444 },
	{ NULL, 0 },
};

static const struct device_spec i8042 = {
	.path = "/sys/devices/platform/i8042",
	.subsystem = "/sys/bus/platform",
	.driver = "/sys/bus/platform/drivers/i8042",
};

static const struct device_spec keyboard_port = {
	.path = "/sys/devices/platform/i8042/serio0",
	.subsystem = "/sys/bus/serio",
	.driver = "/sys/bus/serio/drivers/atkbd",
};

static const struct device_spec mouse_port = {
	.path = "/sys/devices/platform/i8042/serio1",
	.subsystem = "/sys/bus/serio",
	.driver = "/sys/bus/serio/drivers/psmouse",
};

static const struct device_spec virtio_keyboard = {
	.path = "/sys/devices/pci0000:00/0000:00:0d.0/virtio[0-9]*",
	.subsystem = "/sys/bus/virtio",
	.driver = "/sys/bus/virtio/drivers/virtio_input",
};

/* Each QEMU keyboard or mouse has one input source. */
static int check_input(const char *parent)
{
	char pattern[PATH_MAX];
	snprintf(pattern, sizeof(pattern), "%s/input/input[0-9]*", parent);

	const struct device_spec input = {
		.path = pattern,
		.subsystem = "/sys/class/input",
		.device_link = parent,
		.attributes = input_attributes,
	};
	return check_device(&input);
}

FN_TEST(ps2_keyboard)
{
	TEST_SUCC(check_device(&i8042));
	TEST_SUCC(check_device(&keyboard_port));
	TEST_SUCC(check_input(keyboard_port.path));
}
END_TEST()

FN_TEST(ps2_mouse)
{
#ifndef __asterinas__
	/*
	 * FIXME: Remove this skip once the packaged Linux kernel uses
	 * `CONFIG_MOUSE_PS2=y` to include `psmouse` as a built-in driver.
	 * It currently builds `psmouse` as a module (`CONFIG_MOUSE_PS2=m`).
	 * Our test initramfs lacks `psmouse.ko`, so `serio1` remains unbound.
	 */
	SKIP_TEST_IF(access(mouse_port.driver, F_OK) < 0 && errno == ENOENT);
#endif

	TEST_SUCC(check_device(&mouse_port));
	TEST_SUCC(check_input(mouse_port.path));
}
END_TEST()

FN_TEST(virtio_keyboard)
{
	TEST_SUCC(check_device(&virtio_keyboard));
	TEST_SUCC(check_input(virtio_keyboard.path));
}
END_TEST()
