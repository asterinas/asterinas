// SPDX-License-Identifier: MPL-2.0

/*
 * The socket file created by bind() on a UNIX pathname socket gets
 * mode 0777 minus the umask, as documented in unix(7). It used to be
 * hard-coded to 0600, which made daemons unreachable for other users
 * when they relied on the umask to open up their socket.
 */

#include <stdbool.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>
#include "../common/test.h"

static struct sockaddr_un addr = { .sun_family = AF_UNIX,
				   .sun_path = "/tmp/unix_socket_umask" };

/* Binds a socket with the given umask and returns the file mode. */
static mode_t bind_and_stat_mode(mode_t mask)
{
	int fd;
	struct stat st;

	unlink(addr.sun_path);
	umask(mask);

	fd = socket(AF_UNIX, SOCK_STREAM, 0);
	if (fd < 0)
		return -1;
	if (bind(fd, (struct sockaddr *)&addr, sizeof(addr)) < 0 ||
	    stat(addr.sun_path, &st) < 0) {
		close(fd);
		unlink(addr.sun_path);
		return -1;
	}

	close(fd);
	unlink(addr.sun_path);
	errno = 0;
	return st.st_mode;
}

/* Checks that binding under the given umask yields the expected mode. */
static bool check_mode(mode_t mask, mode_t expected)
{
	mode_t mode = bind_and_stat_mode(mask);

	/* Let the boolean result, not errno, decide the test outcome. */
	errno = 0;
	return mode != (mode_t)-1 && S_ISSOCK(mode) &&
	       (mode & 07777) == expected;
}

FN_TEST(socket_file_mode_honors_umask)
{
	mode_t old_mask = umask(0);

	TEST_RES(check_mode(0000, 0777), _ret);
	TEST_RES(check_mode(0022, 0755), _ret);
	TEST_RES(check_mode(0077, 0700), _ret);
	TEST_RES(check_mode(0777, 0000), _ret);

	umask(old_mask);
}
END_TEST()
