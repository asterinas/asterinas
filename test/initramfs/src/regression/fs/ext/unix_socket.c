// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/types.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/wait.h>
#include "../../common/test.h"
#include "fs_test.h"

#define SERVER_ADDRESS EXT_TEST_ROOT "/my_unix_server"

FN_TEST(ext2_unix_socket)
{
	int sk_server = ASSERT_SUCC(socket(AF_UNIX, SOCK_STREAM, 0));
	struct sockaddr_un server_addr;

	memset(&server_addr, 0, sizeof(server_addr));
	server_addr.sun_family = AF_UNIX;
	strncpy(server_addr.sun_path, SERVER_ADDRESS,
		sizeof(server_addr.sun_path) - 1);

	ASSERT_SUCC(bind(sk_server, (struct sockaddr *)&server_addr,
			 sizeof(server_addr)));
	ASSERT_SUCC(chmod(SERVER_ADDRESS, 0600));
	ASSERT_SUCC(listen(sk_server, 3));

	ASSERT_ERRNO(open(SERVER_ADDRESS, O_RDONLY), ENXIO);
	ASSERT_ERRNO(open(SERVER_ADDRESS, O_WRONLY), ENXIO);
	ASSERT_ERRNO(open(SERVER_ADDRESS, O_RDWR), ENXIO);
	ASSERT_ERRNO(open(SERVER_ADDRESS, O_WRONLY | O_NONBLOCK), ENXIO);
	ASSERT_ERRNO(open(SERVER_ADDRESS, O_RDWR | O_CREAT, 0600), ENXIO);
	ASSERT_ERRNO(open(SERVER_ADDRESS, O_RDWR | O_CREAT | O_EXCL, 0600),
		     EEXIST);
	ASSERT_ERRNO(open(SERVER_ADDRESS, O_PATH | O_DIRECTORY), ENOTDIR);

	int path_fd =
		ASSERT_SUCC(open(SERVER_ADDRESS, O_PATH | O_RDWR | O_TRUNC));
	struct stat st;
	ASSERT_RES(fstat(path_fd, &st), _ret == 0 && S_ISSOCK(st.st_mode));
	ASSERT_SUCC(close(path_fd));

	// Wait for the client to connect before calling `accept()`.
	// If the client dies first, the pipe reports EOF instead of blocking.
	int ready[2];
	ASSERT_SUCC(pipe(ready));
	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		ASSERT_SUCC(close(sk_server));
		ASSERT_SUCC(close(ready[0]));
		int sk_client = ASSERT_SUCC(socket(AF_UNIX, SOCK_STREAM, 0));
		ASSERT_SUCC(connect(sk_client, (struct sockaddr *)&server_addr,
				    sizeof(server_addr)));

		ASSERT_RES(write(ready[1], "R", 1), _ret == 1);
		ASSERT_SUCC(close(ready[1]));

		char buf[1];
		ASSERT_RES(read(sk_client, buf, sizeof(buf)),
			   _ret == 1 && buf[0] == 'a');
		buf[0] = 'b';
		ASSERT_RES(write(sk_client, buf, sizeof(buf)), _ret == 1);
		ASSERT_SUCC(close(sk_client));

		exit(EXIT_SUCCESS);
	}

	char connected;
	ASSERT_SUCC(close(ready[1]));
	ASSERT_RES(read(ready[0], &connected, 1), _ret == 1);
	ASSERT_SUCC(close(ready[0]));

	int sk_accepted = ASSERT_SUCC(accept(sk_server, NULL, NULL));
	char buf[1] = { 'a' };
	ASSERT_RES(write(sk_accepted, buf, sizeof(buf)), _ret == 1);
	ASSERT_RES(read(sk_accepted, buf, sizeof(buf)),
		   _ret == 1 && buf[0] == 'b');

	int status;
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == EXIT_SUCCESS);

	ASSERT_SUCC(close(sk_accepted));
	ASSERT_SUCC(close(sk_server));
	ASSERT_SUCC(unlink(SERVER_ADDRESS));
}
