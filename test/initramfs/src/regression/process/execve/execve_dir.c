// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/test.h"

FN_TEST(execve_on_directory)
{
	char *const argv[] = { "execve-dir", NULL };
	char *const envp[] = { NULL };

	TEST_SUCC(mkdir("/tmp/execve-dir", 0777));
	TEST_SUCC(symlink("/tmp/execve-dir", "/tmp/execve-dir-link"));

	TEST_ERRNO(execve("/", argv, envp), EACCES);
	TEST_ERRNO(execve("/tmp/execve-dir", argv, envp), EACCES);
	TEST_ERRNO(execve("/tmp/execve-dir-link", argv, envp), EACCES);

	int tmpfd = TEST_SUCC(open("/tmp", O_RDONLY | O_DIRECTORY));
	TEST_ERRNO(execveat(tmpfd, ".", argv, envp, 0), EACCES);
	TEST_ERRNO(execveat(tmpfd, "execve-dir", argv, envp, 0), EACCES);
	TEST_ERRNO(execveat(tmpfd, "execve-dir-link", argv, envp, 0), EACCES);
	TEST_SUCC(close(tmpfd));

	TEST_SUCC(unlink("/tmp/execve-dir-link"));
	TEST_SUCC(rmdir("/tmp/execve-dir"));
}
END_TEST()
