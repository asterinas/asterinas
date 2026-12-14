// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#define BASE_DIR "/ovl_sparse_copyup_test"

#include "ovl_common.h"

#define HOLE_SIZE (1 << 20)
#define WINDOW_SIZE (64 * 1024)
#define WINDOW_OFFSET 4096
#define TAIL "tail-bytes"
#define TAIL_LEN 10

static void setup_overlay_tree(void)
{
	create_overlay_dirs();

	int fd = ASSERT_SUCC(
		open(LOWER_DIR "/sparse", O_WRONLY | O_CREAT, 0644));
	ASSERT_SUCC(lseek(fd, HOLE_SIZE, SEEK_SET));
	ASSERT_SUCC(write(fd, TAIL, TAIL_LEN));
	ASSERT_SUCC(close(fd));
}

static void cleanup_overlay_tree(void)
{
	ASSERT_SUCC(unlink(UPPER_DIR "/sparse"));
	ASSERT_SUCC(unlink(LOWER_DIR "/sparse"));

	remove_overlay_dirs();
	ASSERT_SUCC(rmdir(LOWER_DIR));
	ASSERT_SUCC(rmdir(BASE_DIR));
}

FN_BEFORE_ALL(init)
{
	setup_overlay_tree();
	mount_overlay();
}

FN_TEST(sparse_hole_and_tail_read_through)
{
	char buf[WINDOW_SIZE];
	struct stat st;

	int fd = ASSERT_SUCC(open(MERGED_DIR "/sparse", O_RDONLY));

	ASSERT_RES(fstat(fd, &st),
		   _ret == 0 && st.st_size == HOLE_SIZE + TAIL_LEN);

	ASSERT_RES(pread(fd, buf, sizeof(buf), WINDOW_OFFSET),
		   _ret == WINDOW_SIZE);
	long nonzero = 0;
	for (int i = 0; i < WINDOW_SIZE; i++)
		nonzero += buf[i] != 0;
	ASSERT_RES(nonzero, _ret == 0);

	ASSERT_RES(pread(fd, buf, TAIL_LEN, HOLE_SIZE), _ret == TAIL_LEN);
	ASSERT_RES(memcmp(buf, TAIL, TAIL_LEN), _ret == 0);

	ASSERT_SUCC(close(fd));
}

FN_TEST(copyup_preserves_sparse_content)
{
	char buf[WINDOW_SIZE];
	struct stat st;

	int fd = ASSERT_SUCC(open(MERGED_DIR "/sparse", O_WRONLY));
	ASSERT_SUCC(lseek(fd, 0, SEEK_SET));
	ASSERT_RES(write(fd, "H", 1), _ret == 1);
	ASSERT_SUCC(close(fd));

	fd = ASSERT_SUCC(open(MERGED_DIR "/sparse", O_RDONLY));
	ASSERT_RES(fstat(fd, &st),
		   _ret == 0 && st.st_size == HOLE_SIZE + TAIL_LEN);
	ASSERT_RES(pread(fd, buf, 1, 0), _ret == 1 && buf[0] == 'H');
	ASSERT_RES(pread(fd, buf, sizeof(buf), WINDOW_OFFSET),
		   _ret == WINDOW_SIZE);
	long nonzero = 0;
	for (int i = 0; i < WINDOW_SIZE; i++)
		nonzero += buf[i] != 0;
	ASSERT_RES(nonzero, _ret == 0);
	ASSERT_RES(pread(fd, buf, TAIL_LEN, HOLE_SIZE), _ret == TAIL_LEN);
	ASSERT_RES(memcmp(buf, TAIL, TAIL_LEN), _ret == 0);
	ASSERT_SUCC(close(fd));

	ASSERT_RES(stat(LOWER_DIR "/sparse", &st),
		   _ret == 0 && st.st_size == HOLE_SIZE + TAIL_LEN);
	fd = ASSERT_SUCC(open(LOWER_DIR "/sparse", O_RDONLY));
	ASSERT_RES(pread(fd, buf, 1, 0), _ret == 1 && buf[0] == '\0');
	ASSERT_RES(pread(fd, buf, TAIL_LEN, HOLE_SIZE), _ret == TAIL_LEN);
	ASSERT_RES(memcmp(buf, TAIL, TAIL_LEN), _ret == 0);
	ASSERT_SUCC(close(fd));
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(umount(MERGED_DIR));
	cleanup_overlay_tree();
}
