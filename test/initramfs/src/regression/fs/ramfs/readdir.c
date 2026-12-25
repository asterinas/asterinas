// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <dirent.h>
#include <fcntl.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#include "../../common/test.h"

#define TEST_DIR "/tmp/ramfs_readdir_test"
#define TEST_FILE TEST_DIR "/file"

#define PAGE_SIZE 4096
#define UNCACHED_FILE "/ext2/ramfs_readdir_uncached"

FN_TEST(seekdir_resumes_after_entry)
{
	const char *entries[] = { ".", "..", "file" };
	const size_t nr_entries = sizeof(entries) / sizeof(entries[0]);
	long offsets[nr_entries];

	ASSERT_SUCC(mkdir(TEST_DIR, 0755));
	int fd = ASSERT_SUCC(creat(TEST_FILE, 0644));
	ASSERT_SUCC(close(fd));

	DIR *dir = opendir(TEST_DIR);
	ASSERT(dir != NULL);
	for (size_t i = 0; i < nr_entries; ++i) {
		struct dirent *entry = readdir(dir);
		ASSERT(entry != NULL && strcmp(entry->d_name, entries[i]) == 0);
		offsets[i] = ASSERT_RES(telldir(dir), _ret >= 0);
	}

	for (size_t i = 0; i < nr_entries; ++i) {
		seekdir(dir, offsets[i]);
		errno = 0;
		struct dirent *entry = readdir(dir);
		ASSERT(i + 1 == nr_entries ?
			       entry == NULL && errno == 0 :
			       entry != NULL && strcmp(entry->d_name,
						       entries[i + 1]) == 0);
	}

	ASSERT_SUCC(closedir(dir));
	ASSERT_SUCC(unlink(TEST_FILE));
	ASSERT_SUCC(rmdir(TEST_DIR));
}

FN_TEST(getdents_with_faulting_buffer)
{
	static char page[PAGE_SIZE] __attribute__((aligned(PAGE_SIZE)));

	/*
	 * The buffer faults on its first access and sleeps while reading the disk,
	 * because it maps a page of an ext2 file whose data is not in the page
	 * cache: `O_DIRECT` writes bypass the page cache.
	 */
	int buf_fd = ASSERT_SUCC(
		open(UNCACHED_FILE, O_RDWR | O_CREAT | O_DIRECT, 0644));
	ASSERT_RES(pwrite(buf_fd, page, PAGE_SIZE, 0), _ret == PAGE_SIZE);
	char *buf = mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE, MAP_SHARED,
			 buf_fd, 0);
	ASSERT(buf != MAP_FAILED);
	ASSERT_SUCC(close(buf_fd));

	ASSERT_SUCC(mkdir(TEST_DIR, 0755));
	int dir_fd = ASSERT_SUCC(open(TEST_DIR, O_RDONLY | O_DIRECTORY));

	ASSERT_RES(syscall(SYS_getdents64, dir_fd, buf, PAGE_SIZE), _ret > 0);

	ASSERT_SUCC(close(dir_fd));
	ASSERT_SUCC(rmdir(TEST_DIR));

	ASSERT_SUCC(munmap(buf, PAGE_SIZE));
	ASSERT_SUCC(unlink(UNCACHED_FILE));
}
