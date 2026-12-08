// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <unistd.h>

#include "../../common/test.h"

#define FILE_PATH "/tmp/ramfs_write_fault"

#define PAGE_SIZE 4096
#define FILE_LEN 100
#define FAR_PAST_EOF 100000
#define READABLE_LEN 64

static int fd;
static char *pages;
/* The first page of `pages` is filled with 'b'; the second is unreadable. */
static char *unreadable;
/* The last `READABLE_LEN` bytes before `unreadable`. */
static char *readable_tail;

static char data[FILE_LEN];
static char contents[2 * PAGE_SIZE];
static struct stat st;

FN_SETUP(create_file_and_buffer)
{
	fd = CHECK(open(FILE_PATH, O_RDWR | O_CREAT | O_TRUNC, 0644));

	pages = CHECK_WITH(mmap(NULL, 2 * PAGE_SIZE, PROT_READ | PROT_WRITE,
				MAP_PRIVATE | MAP_ANONYMOUS, -1, 0),
			   _ret != MAP_FAILED);
	memset(pages, 'b', PAGE_SIZE);
	unreadable = pages + PAGE_SIZE;
	CHECK(mprotect(unreadable, PAGE_SIZE, PROT_NONE));
	readable_tail = unreadable - READABLE_LEN;

	memset(data, 'a', FILE_LEN);
}
END_SETUP()

/* Makes the file `FILE_LEN` bytes of 'a', with the file offset at its end. */
static void reset_file(void)
{
	CHECK(ftruncate(fd, 0));
	CHECK_WITH(pwrite(fd, data, FILE_LEN, 0), _ret == FILE_LEN);
	CHECK_WITH(lseek(fd, FILE_LEN, SEEK_SET), _ret == FILE_LEN);
}

FN_TEST(failed_write_leaves_file_unchanged)
{
	reset_file();

	TEST_ERRNO(write(fd, unreadable, PAGE_SIZE), EFAULT);
	TEST_RES(fstat(fd, &st), st.st_size == FILE_LEN);

	TEST_ERRNO(pwrite(fd, unreadable, 16, FAR_PAST_EOF), EFAULT);
	TEST_RES(fstat(fd, &st), st.st_size == FILE_LEN);

	TEST_ERRNO(pwrite(fd, unreadable, 16, 10), EFAULT);
	TEST_RES(fstat(fd, &st), st.st_size == FILE_LEN);

	TEST_RES(pread(fd, contents, sizeof(contents), 0),
		 _ret == FILE_LEN && memcmp(contents, data, FILE_LEN) == 0);
	TEST_RES(lseek(fd, 0, SEEK_CUR), _ret == FILE_LEN);
}
END_TEST()

FN_TEST(writev_stops_at_unreadable_buffer)
{
	struct iovec iov[] = {
		{ .iov_base = pages, .iov_len = READABLE_LEN },
		{ .iov_base = unreadable, .iov_len = 16 },
	};

	reset_file();

	TEST_RES(writev(fd, iov, 2), _ret == READABLE_LEN);

	TEST_RES(fstat(fd, &st), st.st_size == FILE_LEN + READABLE_LEN);
	TEST_RES(pread(fd, contents, sizeof(contents), 0),
		 _ret == FILE_LEN + READABLE_LEN &&
			 memcmp(contents, data, FILE_LEN) == 0 &&
			 memcmp(contents + FILE_LEN, pages, READABLE_LEN) == 0);
	TEST_RES(lseek(fd, 0, SEEK_CUR), _ret == FILE_LEN + READABLE_LEN);
}
END_TEST()

/*
 * A write whose buffer becomes unreadable partway copies the readable part and
 * returns its length. The file grows only to cover the bytes copied.
 */

FN_TEST(partial_write_at_eof)
{
	reset_file();

	TEST_RES(write(fd, readable_tail, 2 * READABLE_LEN),
		 _ret == READABLE_LEN);

	TEST_RES(fstat(fd, &st), st.st_size == FILE_LEN + READABLE_LEN);
	TEST_RES(pread(fd, contents, sizeof(contents), 0),
		 _ret == FILE_LEN + READABLE_LEN &&
			 memcmp(contents, data, FILE_LEN) == 0 &&
			 memcmp(contents + FILE_LEN, readable_tail,
				READABLE_LEN) == 0);
	TEST_RES(lseek(fd, 0, SEEK_CUR), _ret == FILE_LEN + READABLE_LEN);
}
END_TEST()

FN_TEST(partial_write_past_eof)
{
	static char zeros[2 * PAGE_SIZE];
	/*
	 * The bytes copied end in the second page, while the full write would
	 * end in the third.
	 */
	off_t offset = 2 * PAGE_SIZE - READABLE_LEN - 10;

	reset_file();

	TEST_RES(pwrite(fd, readable_tail, 2 * READABLE_LEN, offset),
		 _ret == READABLE_LEN);

	TEST_RES(fstat(fd, &st), st.st_size == offset + READABLE_LEN);
	TEST_RES(pread(fd, contents, sizeof(contents), 0),
		 _ret == offset + READABLE_LEN &&
			 memcmp(contents, data, FILE_LEN) == 0 &&
			 memcmp(contents + FILE_LEN, zeros,
				offset - FILE_LEN) == 0 &&
			 memcmp(contents + offset, readable_tail,
				READABLE_LEN) == 0);
}
END_TEST()

FN_TEST(partial_write_across_eof)
{
	reset_file();

	/* The full write would end past EOF, but the bytes copied do not. */
	TEST_RES(pwrite(fd, readable_tail, 2 * READABLE_LEN, 0),
		 _ret == READABLE_LEN);

	TEST_RES(fstat(fd, &st), st.st_size == FILE_LEN);
	TEST_RES(pread(fd, contents, sizeof(contents), 0),
		 _ret == FILE_LEN &&
			 memcmp(contents, readable_tail, READABLE_LEN) == 0 &&
			 memcmp(contents + READABLE_LEN, data,
				FILE_LEN - READABLE_LEN) == 0);
}
END_TEST()

FN_TEST(partial_write_inside_file)
{
	reset_file();

	/* The full write would also end before EOF. */
	TEST_RES(pwrite(fd, readable_tail, READABLE_LEN + 16, 0),
		 _ret == READABLE_LEN);

	TEST_RES(fstat(fd, &st), st.st_size == FILE_LEN);
	TEST_RES(pread(fd, contents, sizeof(contents), 0),
		 _ret == FILE_LEN &&
			 memcmp(contents, readable_tail, READABLE_LEN) == 0 &&
			 memcmp(contents + READABLE_LEN, data,
				FILE_LEN - READABLE_LEN) == 0);
}
END_TEST()

FN_SETUP(cleanup)
{
	CHECK(munmap(pages, 2 * PAGE_SIZE));
	CHECK(close(fd));
	CHECK(unlink(FILE_PATH));
}
END_SETUP()
