// SPDX-License-Identifier: MPL-2.0

#include <errno.h>
#include <fcntl.h>
#include <sys/file.h>
#include <unistd.h>

#include "../../common/test.h"

#define FILENAME "/tmp/testfile_flock_mand"

/*
 * LOCK_MAND support has been removed from the kernel, but the legacy behavior
 * of silently ignoring flock(2) requests carrying this bit is preserved: Linux
 * returns 0 for them before the file descriptor is even resolved.  Such a
 * request must therefore neither fail with EINVAL nor take/drop any lock.
 */
#define LOCK_MAND 0x20

FN_SETUP(create)
{
	CHECK(creat(FILENAME, 0666));
}
END_SETUP()

FN_TEST(mand_is_silently_ignored)
{
	int fd = TEST_SUCC(open(FILENAME, O_RDWR));

	/* A bare LOCK_MAND request succeeds without taking any lock. */
	TEST_SUCC(flock(fd, LOCK_MAND));

	/* The bit is ignored when combined with a real command as well. */
	TEST_SUCC(flock(fd, LOCK_MAND | LOCK_SH));
	TEST_SUCC(flock(fd, LOCK_MAND | LOCK_EX));
	TEST_SUCC(flock(fd, LOCK_MAND | LOCK_NB));
	TEST_SUCC(flock(fd, LOCK_MAND | LOCK_SH | LOCK_NB));
	TEST_SUCC(flock(fd, LOCK_MAND | LOCK_EX | LOCK_NB));
	TEST_SUCC(flock(fd, LOCK_MAND | LOCK_UN));

	/* The bit is checked before the fd is resolved, so a bad fd is not
	 * reported either. */
	TEST_SUCC(flock(-1, LOCK_MAND));

	TEST_SUCC(close(fd));
}
END_TEST()

FN_TEST(mand_has_no_lock_side_effect)
{
	int fd1 = TEST_SUCC(open(FILENAME, O_RDWR));
	int fd2 = TEST_SUCC(open(FILENAME, O_RDWR));

	/* A request carrying LOCK_MAND must not acquire a lock... */
	TEST_SUCC(flock(fd1, LOCK_MAND | LOCK_EX));
	TEST_SUCC(flock(fd2, LOCK_EX | LOCK_NB));
	TEST_SUCC(flock(fd2, LOCK_UN));

	/* ...and must not release an existing one either. */
	TEST_SUCC(flock(fd1, LOCK_EX));
	TEST_ERRNO(flock(fd2, LOCK_EX | LOCK_NB), EAGAIN);
	TEST_SUCC(flock(fd1, LOCK_MAND | LOCK_UN));
	TEST_ERRNO(flock(fd2, LOCK_EX | LOCK_NB), EAGAIN);

	TEST_SUCC(close(fd2));
	TEST_SUCC(flock(fd1, LOCK_UN));
	TEST_SUCC(close(fd1));
}
END_TEST()

FN_SETUP(unlink)
{
	CHECK(unlink(FILENAME));
}
END_SETUP()
