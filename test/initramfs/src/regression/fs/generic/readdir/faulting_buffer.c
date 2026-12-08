// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include "../../common/env.h"
#include <dirent.h>
#include <fcntl.h>
#include <limits.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#define TEST_DIR "./ramfs_readdir_test"
#define TEST_FILE TEST_DIR "/file"

#define PAGE_SIZE 4096
#define UNCACHED_FILE uncached_file
static char uncached_file[PATH_MAX];

FN_SETUP(prepare)
{
	const char *aux = getenv("FS_AUX_DIR");

	CHECK_WITH((aux != NULL && aux[0] == '/'), _ret);
	CHECK_WITH(snprintf(uncached_file, sizeof(uncached_file),
			    "%s/ramfs_readdir_uncached", aux),
		   _ret > 0 && (size_t)_ret < sizeof(uncached_file));
	fs_enter_test_dir();
}
END_SETUP()

FN_TEST(getdents_with_faulting_buffer)
{
	static char page[PAGE_SIZE] __attribute__((aligned(PAGE_SIZE)));

	/*
	 * The buffer faults on its first access and sleeps while reading the disk,
	 * because it maps a page of an ext2 file whose data is not in the page
	 * cache: `O_DIRECT` writes bypass the page cache.
	 */
	int buf_fd = TEST_SUCC(
		open(UNCACHED_FILE, O_RDWR | O_CREAT | O_DIRECT, 0644));
	TEST_RES(pwrite(buf_fd, page, PAGE_SIZE, 0), _ret == PAGE_SIZE);
	char *buf = TEST_SUCC(mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE,
				   MAP_SHARED, buf_fd, 0));
	TEST_SUCC(close(buf_fd));

	TEST_SUCC(mkdir(TEST_DIR, 0755));
	int dir_fd = TEST_SUCC(open(TEST_DIR, O_RDONLY | O_DIRECTORY));

	TEST_RES(syscall(SYS_getdents64, dir_fd, buf, PAGE_SIZE), _ret > 0);

	TEST_SUCC(close(dir_fd));
	TEST_SUCC(rmdir(TEST_DIR));

	TEST_SUCC(munmap(buf, PAGE_SIZE));
	TEST_SUCC(unlink(UNCACHED_FILE));
}
END_TEST()
