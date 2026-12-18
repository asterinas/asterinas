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

	ASSERT_SUCC(mkdir("/tmp/execve-dir", 0777));
	ASSERT_SUCC(symlink("/tmp/execve-dir", "/tmp/execve-dir-link"));

	ASSERT_ERRNO(execve("/", argv, envp), EACCES);
	ASSERT_ERRNO(execve("/tmp/execve-dir", argv, envp), EACCES);
	ASSERT_ERRNO(execve("/tmp/execve-dir-link", argv, envp), EACCES);

	int tmpfd = ASSERT_SUCC(open("/tmp", O_RDONLY | O_DIRECTORY));
	ASSERT_ERRNO(execveat(tmpfd, ".", argv, envp, 0), EACCES);
	ASSERT_ERRNO(execveat(tmpfd, "execve-dir", argv, envp, 0), EACCES);
	ASSERT_ERRNO(execveat(tmpfd, "execve-dir-link", argv, envp, 0), EACCES);
	ASSERT_SUCC(close(tmpfd));

	ASSERT_SUCC(unlink("/tmp/execve-dir-link"));
	ASSERT_SUCC(rmdir("/tmp/execve-dir"));
}
