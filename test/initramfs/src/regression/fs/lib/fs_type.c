/* SPDX-License-Identifier: MPL-2.0 */

#include <stdio.h>
#include <string.h>
#include <sys/vfs.h>
#include <sys/stat.h>

/* Values used by Linux and the corresponding Asterinas implementations. */
#define RAMFS_MAGIC 0x858458f6UL
#define TMPFS_MAGIC 0x01021994UL

int main(int argc, char **argv)
{
	struct statfs fs_info;
	unsigned long expected;

	if (argc == 4 && strcmp(argv[2], "different-device") == 0) {
		struct stat first, second;

		if (stat(argv[1], &first) == 0 && stat(argv[3], &second) == 0 &&
		    first.st_dev != second.st_dev)
			return 0;
#ifdef __asterinas__
		return 1;
#else
		return 77;
#endif
	}

	if (argc != 3) {
		fprintf(stderr, "usage: fs_type PATH ramfs|tmpfs\n");
		return 2;
	}
	if (strcmp(argv[2], "ramfs") == 0)
		expected = RAMFS_MAGIC;
	else if (strcmp(argv[2], "tmpfs") == 0)
		expected = TMPFS_MAGIC;
	else {
		fprintf(stderr, "unknown filesystem type: %s\n", argv[2]);
		return 2;
	}
	if (statfs(argv[1], &fs_info) < 0) {
		perror("statfs");
		return 1;
	}
	if ((unsigned long)fs_info.f_type != expected) {
		fprintf(stderr, "%s is not %s (statfs type %#lx)\n", argv[1],
			argv[2], (unsigned long)fs_info.f_type);
		return 1;
	}
	return 0;
}
