// SPDX-License-Identifier: MPL-2.0

#include <dirent.h>
#include <sys/mount.h>
#include <unistd.h>

#include "common.h"

#define VIRTIO_FS_DEVICE_ID 26

static const struct device_attribute fs_attributes[] = {
	{ "device", 0444 },
	{ "vendor", 0444 },
	{ "status", 0444 },
	{ NULL, 0 },
};

/* Walk the canonical tree independently of the membership links being tested. */
static int check_tree(const char *directory, int *count)
{
	DIR *dir = opendir(directory);
	if (!dir)
		return device_error(directory, "cannot enumerate device tree");
	int result = 0;
	struct dirent *entry;
	for (;;) {
		errno = 0;
		entry = readdir(dir);
		if (!entry) {
			if (errno)
				result = device_error(directory,
						      "readdir failed");
			break;
		}
		if (!strcmp(entry->d_name, ".") || !strcmp(entry->d_name, ".."))
			continue;
		char path[PATH_MAX];
		struct stat st;
		if ((size_t)snprintf(path, sizeof(path), "%s/%s", directory,
				     entry->d_name) >= sizeof(path) ||
		    lstat(path, &st) < 0) {
			result = device_error(directory,
					      "cannot inspect tree entry");
			break;
		}
		if (!S_ISDIR(st.st_mode))
			continue;
		unsigned int index;
		char extra;
		if (sscanf(entry->d_name, "virtio%u%c", &index, &extra) == 1) {
			char attribute[PATH_MAX];
			unsigned int id;
			if ((size_t)snprintf(attribute, sizeof(attribute),
					     "%s/device",
					     path) >= sizeof(attribute)) {
				result = device_error(
					path, "attribute path too long");
				break;
			}
			FILE *file = fopen(attribute, "r");
			if (!file) {
				result =
					device_error(path, "missing device ID");
				break;
			}
			int fields = fscanf(file, "%x", &id);
			fclose(file);
			if (fields != 1) {
				result =
					device_error(path, "invalid device ID");
				break;
			}
			if (id == VIRTIO_FS_DEVICE_ID) {
				struct device_spec spec = {
					.path = path,
					.subsystem = "/sys/bus/virtio",
					.driver =
						"/sys/bus/virtio/drivers/virtiofs",
					.attributes = fs_attributes,
				};
				if (check_device(&spec) < 0) {
					result = -1;
					break;
				}
				++*count;
				printf("FS_DEVICE %s\n", path);
			}
		}
		if (check_tree(path, count) < 0) {
			result = -1;
			break;
		}
	}
	closedir(dir);
	return result;
}

static int check_filesystems(int require_two)
{
	struct stat bus;
	if (stat("/sys/bus/virtio/devices", &bus) < 0 || !S_ISDIR(bus.st_mode))
		return device_error("virtio", "device bus is not available");
	int count = 0;
	if (check_tree("/sys/devices", &count) < 0)
		return -1;
	glob_t members = { 0 };
	int result =
		glob("/sys/bus/virtio/devices/virtio[0-9]*", 0, NULL, &members);
	int bus_count = 0;
	if (result && result != GLOB_NOMATCH) {
		globfree(&members);
		return device_error("virtio", "cannot enumerate bus members");
	}
	for (size_t i = 0; i < members.gl_pathc; ++i) {
		char attribute[PATH_MAX];
		unsigned int id;
		snprintf(attribute, sizeof(attribute), "%s/device",
			 members.gl_pathv[i]);
		FILE *file = fopen(attribute, "r");
		int fields = file ? fscanf(file, "%x", &id) : 0;
		if (file)
			fclose(file);
		if (fields != 1) {
			globfree(&members);
			return device_error(attribute, "invalid bus member");
		}
		if (id == VIRTIO_FS_DEVICE_ID)
			++bus_count;
	}
	globfree(&members);
	if (bus_count != count)
		return device_error("virtio",
				    "device tree and bus membership differ");
	if (require_two && count != 2)
		return device_error("virtiofs", "expected 2 devices, got %d",
				    count);
	printf("FS_COUNT %d\n", count);
	return 0;
}

static int check_share(const char *tag, const char *expected,
		       const char *directory)
{
	char path[PATH_MAX], marker[128] = { 0 };
	if (mkdir(directory, 0700) < 0)
		return device_error(directory, "mkdir failed: %s",
				    strerror(errno));
	int result = -1;
	if (mount(tag, directory, "virtiofs", 0, NULL) < 0) {
		device_error(tag, "mount failed: %s", strerror(errno));
		goto remove_directory;
	}
	snprintf(path, sizeof(path), "%s/marker", directory);
	FILE *file = fopen(path, "r");
	if (file) {
		size_t length = fread(marker, 1, sizeof(marker) - 1, file);
		if (!ferror(file) && feof(file) && length == strlen(expected) &&
		    !memcmp(marker, expected, length)) {
			printf("FS_MARKER %s %s", tag, marker);
			result = 0;
		} else {
			device_error(path, "unexpected marker: %s", marker);
		}
		fclose(file);
	} else {
		device_error(path, "cannot open marker");
	}
	if (umount(directory) < 0)
		result = device_error(directory, "umount failed");
remove_directory:
	if (rmdir(directory) < 0)
		result = device_error(directory, "rmdir failed");
	return result;
}

int main(int argc, char **argv)
{
	int two = argc == 2 && !strcmp(argv[1], "--two-shares");
	if (argc != 1 && !two) {
		fprintf(stderr, "usage: %s [--two-shares]\n", argv[0]);
		return 2;
	}
	if (check_filesystems(two) < 0)
		return 1;
	if (two) {
		/* Keep tag order fixed even when the host swaps the PCI slots. */
		if (check_share("fs-alpha", "alpha-marker\n", "/mnt/fs-alpha") <
			    0 ||
		    check_share("fs-beta", "beta-marker\n", "/mnt/fs-beta") < 0)
			return 1;
	}
	puts("FS_PASS");
	return 0;
}
