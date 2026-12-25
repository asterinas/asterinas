// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <linux/close_range.h>
#include <sys/inotify.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/test.h"

#define TEST_DIR "/tmp/inotify_close"
#define CLOSE_RANGE_FILE TEST_DIR "/close_range_file"
#define CLOSE_RANGE_NAME "close_range_file"
#define DUP2_FILE TEST_DIR "/dup2_file"
#define DUP2_NAME "dup2_file"

static int inotify_fd;

FN_BEFORE_ALL(init)
{
	ASSERT_SUCC(mkdir(TEST_DIR, 0700));
	inotify_fd = ASSERT_SUCC(inotify_init1(O_NONBLOCK));
	ASSERT_SUCC(inotify_add_watch(inotify_fd, TEST_DIR, IN_CLOSE_NOWRITE));
}

// Reads the next inotify event and accepts only the close event that the
// test expects
static int read_close_event(const char *name)
{
	char buf[sizeof(struct inotify_event) + 64]
		__attribute__((aligned(__alignof__(struct inotify_event))));
	struct inotify_event *event = (struct inotify_event *)buf;

	ssize_t len = read(inotify_fd, buf, sizeof(buf));
	if (len < (ssize_t)sizeof(*event)) {
		return -1;
	}

	if (event->mask != IN_CLOSE_NOWRITE) {
		return -1;
	}

	if (strcmp(event->name, name) != 0) {
		return -1;
	}

	return 0;
}

FN_TEST(close_range_reports_close)
{
	int fd = ASSERT_SUCC(open(CLOSE_RANGE_FILE, O_CREAT | O_RDONLY, 0600));

	ASSERT_SUCC(close_range(fd, fd, 0));
	ASSERT_RES(read_close_event(CLOSE_RANGE_NAME), _ret == 0);
}

FN_TEST(dup2_reports_replaced_fd_close)
{
	int old_fd = ASSERT_SUCC(open("/dev/null", O_RDONLY));
	int new_fd = ASSERT_SUCC(open(DUP2_FILE, O_CREAT | O_RDONLY, 0600));

	ASSERT_RES(dup2(old_fd, new_fd), _ret == new_fd);
	ASSERT_RES(read_close_event(DUP2_NAME), _ret == 0);
	ASSERT_SUCC(close(old_fd));
	ASSERT_SUCC(close(new_fd));
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(inotify_fd));
	ASSERT_SUCC(unlink(CLOSE_RANGE_FILE));
	ASSERT_SUCC(unlink(DUP2_FILE));
	ASSERT_SUCC(rmdir(TEST_DIR));
}
