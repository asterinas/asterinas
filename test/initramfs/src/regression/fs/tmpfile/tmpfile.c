/* SPDX-License-Identifier: MPL-2.0 */

#define _GNU_SOURCE

#include <dirent.h>
#include <fcntl.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

#include "../../common/test.h"

#define TEST_DIR "/tmp/aster_tmpfile_test"
#define CROSS_LINK_DIR "/ext2"
#define CROSS_LINK_NAME "cross_mount_tmpfile"
#define LINKED_NAME "linked_file"
#define LINKED_SECOND_NAME "linked_second_file"
#define LINKED_O_EXCL_NAME "linked_o_excl_file"
#define RELINKED_NAME "relinked_file"
#define SYMLINK_NAME "tmpfile_symlink"
#define DATA "hello from tmpfile"
#define DATA_LEN (sizeof(DATA) - 1)

#define RAW_O_TMPFILE (O_TMPFILE & ~O_DIRECTORY)

static void cleanup_test_files(void)
{
	unlink(TEST_DIR "/" LINKED_NAME);
	unlink(TEST_DIR "/" LINKED_SECOND_NAME);
	unlink(TEST_DIR "/" LINKED_O_EXCL_NAME);
	unlink(TEST_DIR "/" RELINKED_NAME);
	unlink(TEST_DIR "/" SYMLINK_NAME);
	unlink(CROSS_LINK_DIR "/" CROSS_LINK_NAME);
	rmdir(TEST_DIR);
}

static int timespec_equal(struct timespec left, struct timespec right)
{
	return left.tv_sec == right.tv_sec && left.tv_nsec == right.tv_nsec;
}

static int dir_is_unavailable_or_same_mount(const char *source_path,
					    const char *target_path)
{
	struct stat source_stat;
	struct stat target_stat;

	if (stat(source_path, &source_stat) < 0 ||
	    stat(target_path, &target_stat) < 0) {
		return 1;
	}

	return source_stat.st_dev == target_stat.st_dev;
}

FN_BEFORE_ALL(prepare)
{
	cleanup_test_files();
	ASSERT_SUCC(mkdir(TEST_DIR, 0755));
}

FN_TEST(tmpfile_open_succeeds)
{
	int fd;

	fd = ASSERT_SUCC(open(TEST_DIR, O_TMPFILE | O_RDWR, 0666));
	ASSERT_SUCC(close(fd));
}

FN_TEST(tmpfile_open_write_only_succeeds)
{
	int fd;

	fd = ASSERT_SUCC(open(TEST_DIR, O_TMPFILE | O_WRONLY, 0666));
	ASSERT_SUCC(close(fd));
}

FN_TEST(tmpfile_open_read_only_returns_einval)
{
	ASSERT_ERRNO(open(TEST_DIR, O_TMPFILE | O_RDONLY, 0666), EINVAL);
}

FN_TEST(tmpfile_open_without_o_directory_returns_einval)
{
	ASSERT_ERRNO(open(TEST_DIR, RAW_O_TMPFILE | O_RDWR, 0666), EINVAL);
}

FN_TEST(tmpfile_open_with_o_creat_returns_einval)
{
	ASSERT_ERRNO(open(TEST_DIR, O_TMPFILE | O_RDWR | O_CREAT, 0666),
		     EINVAL);
}

FN_TEST(tmpfile_open_with_o_path_yields_path_fd)
{
	int fd;
	char buf[1];

	fd = ASSERT_SUCC(open(TEST_DIR, O_TMPFILE | O_PATH | O_RDWR, 0666));
	ASSERT_ERRNO(read(fd, buf, sizeof(buf)), EBADF);
	ASSERT_SUCC(close(fd));
}

// FIXME: Add `O_TMPFILE` support for ext2.
#ifdef __asterinas__
FN_TEST(tmpfile_open_on_ext2_returns_eopnotsupp)
{
	ASSERT_ERRNO(open(CROSS_LINK_DIR, O_TMPFILE | O_RDWR, 0666),
		     EOPNOTSUPP);
}
#endif

FN_TEST(tmpfile_open_with_o_excl_succeeds)
{
	int fd;

	fd = ASSERT_SUCC(open(TEST_DIR, O_TMPFILE | O_RDWR | O_EXCL, 0666));
	ASSERT_SUCC(close(fd));
}

FN_TEST(tmpfile_open_symlink_with_o_nofollow_returns_enotdir)
{
	ASSERT_SUCC(symlink(TEST_DIR, TEST_DIR "/" SYMLINK_NAME));

	ASSERT_ERRNO(open(TEST_DIR "/" SYMLINK_NAME,
			  O_TMPFILE | O_RDWR | O_NOFOLLOW, 0666),
		     ENOTDIR);

	ASSERT_SUCC(unlink(TEST_DIR "/" SYMLINK_NAME));
}

FN_TEST(tmpfile_open_non_dir_returns_enotdir)
{
	ASSERT_ERRNO(open("/dev/null", O_TMPFILE | O_RDWR, 0666), ENOTDIR);
}

FN_TEST(tmpfile_open_does_not_update_parent_timestamps)
{
	struct stat before;
	struct stat after;
	int fd;

	ASSERT_SUCC(stat(TEST_DIR, &before));
	fd = ASSERT_SUCC(open(TEST_DIR, O_TMPFILE | O_RDWR, 0666));
	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(stat(TEST_DIR, &after));

	ASSERT_RES(timespec_equal(after.st_mtim, before.st_mtim), _ret);
	ASSERT_RES(timespec_equal(after.st_ctim, before.st_ctim), _ret);
}

FN_TEST(tmpfile_invisible_in_readdir)
{
	DIR *dir;
	int fd;
	int found;
	struct dirent *entry;

	fd = ASSERT_SUCC(open(TEST_DIR, O_TMPFILE | O_RDWR, 0666));

	dir = ASSERT_RES(opendir(TEST_DIR), _ret != NULL);

	found = 0;
	while ((entry = readdir(dir)) != NULL) {
		if (strcmp(entry->d_name, ".") != 0 &&
		    strcmp(entry->d_name, "..") != 0) {
			found++;
		}
	}
	ASSERT_RES(found, found == 0);

	ASSERT_SUCC(closedir(dir));
	ASSERT_SUCC(close(fd));
}

FN_TEST(tmpfile_write_and_linkat)
{
	DIR *dir;
	char buf[DATA_LEN];
	int dirfd;
	int fd;
	int found;
	int linked_fd;
	struct dirent *entry;
	struct stat stat_after_link;
	struct stat stat_after_second_link;

	fd = ASSERT_SUCC(open(TEST_DIR, O_TMPFILE | O_RDWR, 0666));

	ASSERT_RES(write(fd, DATA, DATA_LEN), _ret == DATA_LEN);

	ASSERT_RES(pread(fd, buf, sizeof(buf), 0), _ret == DATA_LEN);
	ASSERT_RES(memcmp(buf, DATA, DATA_LEN), _ret == 0);

	dirfd = ASSERT_SUCC(open(TEST_DIR, O_RDONLY | O_DIRECTORY));
	ASSERT_SUCC(linkat(fd, "", dirfd, LINKED_NAME, AT_EMPTY_PATH));

	ASSERT_RES(fstat(fd, &stat_after_link), stat_after_link.st_nlink == 1);

	dir = ASSERT_RES(opendir(TEST_DIR), _ret != NULL);
	found = 0;
	while ((entry = readdir(dir)) != NULL) {
		found += strcmp(entry->d_name, LINKED_NAME) == 0;
	}
	ASSERT_RES(found, found == 1);
	ASSERT_SUCC(closedir(dir));

	ASSERT_SUCC(link(TEST_DIR "/" LINKED_NAME,
			 TEST_DIR "/" LINKED_SECOND_NAME));
	ASSERT_RES(fstat(fd, &stat_after_second_link),
		   stat_after_second_link.st_nlink == 2);

	linked_fd = ASSERT_SUCC(open(TEST_DIR "/" LINKED_NAME, O_RDONLY));
	ASSERT_RES(pread(linked_fd, buf, sizeof(buf), 0), _ret == DATA_LEN);
	ASSERT_RES(memcmp(buf, DATA, DATA_LEN), _ret == 0);

	ASSERT_SUCC(close(linked_fd));
	ASSERT_SUCC(close(dirfd));
	ASSERT_SUCC(close(fd));
}

FN_TEST(tmpfile_open_with_o_excl_cannot_be_linked)
{
	int fd;
	int dirfd;

	fd = ASSERT_SUCC(open(TEST_DIR, O_TMPFILE | O_RDWR | O_EXCL, 0666));
	dirfd = ASSERT_SUCC(open(TEST_DIR, O_RDONLY | O_DIRECTORY));

	ASSERT_ERRNO(linkat(fd, "", dirfd, LINKED_O_EXCL_NAME, AT_EMPTY_PATH),
		     ENOENT);

	ASSERT_SUCC(close(dirfd));
	ASSERT_SUCC(close(fd));
}

FN_TEST(tmpfile_cannot_be_relinked_after_its_link_is_removed)
{
	int fd;
	int dirfd;
	struct stat st;

	fd = ASSERT_SUCC(open(TEST_DIR, O_TMPFILE | O_RDWR, 0666));
	dirfd = ASSERT_SUCC(open(TEST_DIR, O_RDONLY | O_DIRECTORY));

	ASSERT_SUCC(linkat(fd, "", dirfd, RELINKED_NAME, AT_EMPTY_PATH));
	ASSERT_SUCC(unlinkat(dirfd, RELINKED_NAME, 0));
	ASSERT_RES(fstat(fd, &st), st.st_nlink == 0);

	ASSERT_ERRNO(linkat(fd, "", dirfd, RELINKED_NAME, AT_EMPTY_PATH),
		     ENOENT);

	ASSERT_SUCC(close(dirfd));
	ASSERT_SUCC(close(fd));
}

FN_TEST(tmpfile_linkat_cross_mount_returns_exdev)
{
	int fd;
	int tmpfd;

#ifdef __asterinas__
	ASSERT_RES(dir_is_unavailable_or_same_mount(TEST_DIR, CROSS_LINK_DIR),
		   _ret == 0);
#else
	SKIP_TEST_IF(
		dir_is_unavailable_or_same_mount(TEST_DIR, CROSS_LINK_DIR));
#endif

	fd = ASSERT_SUCC(open(TEST_DIR, O_TMPFILE | O_RDWR, 0666));
	tmpfd = ASSERT_SUCC(open(CROSS_LINK_DIR, O_RDONLY | O_DIRECTORY));

	ASSERT_ERRNO(linkat(fd, "", tmpfd, CROSS_LINK_NAME, AT_EMPTY_PATH),
		     EXDEV);

	ASSERT_SUCC(close(tmpfd));
	ASSERT_SUCC(close(fd));
}

FN_AFTER_ALL(cleanup)
{
	cleanup_test_files();
}
