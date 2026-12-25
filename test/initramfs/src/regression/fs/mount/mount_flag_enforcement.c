// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

#define PAGE_SIZE 4096

#define NX_DIR "/tmp/mf_noexec"
#define ND_DIR "/tmp/mf_nodev"
#define NSF_DIR "/tmp/mf_nosymfollow"

static void copy_file(const char *src, const char *dst)
{
	int src_fd = ASSERT_SUCC(open(src, O_RDONLY));
	int dst_fd = ASSERT_SUCC(open(dst, O_WRONLY | O_CREAT | O_TRUNC, 0755));

	char buf[4096];
	ssize_t n;
	while ((n = read(src_fd, buf, sizeof(buf))) > 0) {
		ASSERT_RES(write(dst_fd, buf, (size_t)n), _ret == n);
	}

	ASSERT_SUCC(close(src_fd));
	ASSERT_SUCC(close(dst_fd));
}

// Checks the child's exec result against the expected errno.
static void exec_and_expect(const char *path, int want_errno)
{
	pid_t pid = ASSERT_SUCC(fork());

	if (pid == 0) {
		execl(path, "sh", "-c", "exit 0", (char *)NULL);
		_exit(errno);
	}

	int status = 0;
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == want_errno);
}

FN_BEFORE_ALL(mount_fixtures)
{
	ASSERT_SUCC(unshare(CLONE_NEWNS));
	ASSERT_SUCC(mount(NULL, "/", NULL, MS_PRIVATE | MS_REC, NULL));

	ASSERT_RES(mkdir(NX_DIR, 0755), _ret == 0 || errno == EEXIST);
	ASSERT_RES(mkdir(ND_DIR, 0755), _ret == 0 || errno == EEXIST);
	ASSERT_RES(mkdir(NSF_DIR, 0755), _ret == 0 || errno == EEXIST);

	ASSERT_SUCC(mount("tmpfs", NX_DIR, "tmpfs", MS_NOEXEC, NULL));
	ASSERT_SUCC(mount("tmpfs", ND_DIR, "tmpfs", MS_NODEV, NULL));
	ASSERT_SUCC(mount("tmpfs", NSF_DIR, "tmpfs", MS_NOSYMFOLLOW, NULL));

	ASSERT_RES(unlink("/tmp/mf_link_plain"), _ret == 0 || errno == ENOENT);
}

FN_TEST(noexec_blocks_exec)
{
	exec_and_expect("/bin/sh", 0);

	copy_file("/bin/sh", NX_DIR "/sh");
	ASSERT_SUCC(chmod(NX_DIR "/sh", 0755));
	exec_and_expect(NX_DIR "/sh", EACCES);
}

FN_TEST(nodev_blocks_device_open)
{
	int fd = ASSERT_SUCC(open("/dev/null", O_RDWR));
	ASSERT_SUCC(close(fd));

	ASSERT_SUCC(mknod(ND_DIR "/null", S_IFCHR | 0666, makedev(1, 3)));
	ASSERT_ERRNO(open(ND_DIR "/null", O_RDWR), EACCES);
}

FN_TEST(nosymfollow_blocks_traversal)
{
	ASSERT_SUCC(symlink("/dev/null", "/tmp/mf_link_plain"));
	int fd = ASSERT_SUCC(open("/tmp/mf_link_plain", O_RDONLY));
	ASSERT_SUCC(close(fd));

	ASSERT_SUCC(symlink("/dev/null", NSF_DIR "/link"));
	char target[4096];
	ASSERT_RES(readlink(NSF_DIR "/link", target, sizeof(target) - 1),
		   _ret == 9 && memcmp(target, "/dev/null", 9) == 0);
	ASSERT_ERRNO(open(NSF_DIR "/link", O_RDONLY), ELOOP);
}

FN_TEST(noexec_blocks_exec_mapping)
{
	int fd = ASSERT_SUCC(open(NX_DIR "/sh", O_RDONLY));

	ASSERT_ERRNO(mmap(NULL, PAGE_SIZE, PROT_READ | PROT_EXEC, MAP_PRIVATE,
			  fd, 0),
		     EPERM);

	// The same file maps without execute permission, but the mapping
	// cannot be made executable afterwards.
	void *addr = ASSERT_SUCC(
		mmap(NULL, PAGE_SIZE, PROT_READ, MAP_PRIVATE, fd, 0));
	ASSERT_ERRNO(mprotect(addr, PAGE_SIZE, PROT_READ | PROT_EXEC), EACCES);
	ASSERT_SUCC(munmap(addr, PAGE_SIZE));

	ASSERT_SUCC(close(fd));
}

FN_TEST(noexec_mapping_checks_access_first)
{
	static const struct {
		int open_flags;
		int prot;
		int map_flags;
		int expected_errno;
	} cases[] = {
		// O_PATH errors take precedence over noexec restrictions.
		{ O_PATH, PROT_NONE, MAP_PRIVATE, EBADF },
		{ O_PATH, PROT_EXEC, MAP_PRIVATE, EBADF },
		{ O_PATH, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_SHARED,
		  EBADF },
		{ O_PATH, PROT_READ | PROT_WRITE | PROT_EXEC,
		  MAP_SHARED_VALIDATE, EBADF },

		// The file must be opened readable in order to be mapped,
		// even with PROT_NONE.
		{ O_WRONLY, PROT_NONE, MAP_PRIVATE, EACCES },

		// The file must be opened readable in order to be mapped,
		// which takes precedence over the noexec restriction.
		{ O_WRONLY, PROT_EXEC, MAP_PRIVATE, EACCES },
		{ O_RDONLY, PROT_EXEC, MAP_PRIVATE, EPERM },

		// A shared PROT_WRITE mapping requires a writable file,
		// which takes precedence over the noexec restriction.
		{ O_RDONLY, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_SHARED,
		  EACCES },
		{ O_RDWR, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_SHARED,
		  EPERM },
		{ O_RDONLY, PROT_READ | PROT_WRITE | PROT_EXEC,
		  MAP_SHARED_VALIDATE, EACCES },
		{ O_RDWR, PROT_READ | PROT_WRITE | PROT_EXEC,
		  MAP_SHARED_VALIDATE, EPERM },
	};

	for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
		int fd = ASSERT_SUCC(open(NX_DIR "/sh", cases[i].open_flags));
		ASSERT_ERRNO(mmap(NULL, PAGE_SIZE, cases[i].prot,
				  cases[i].map_flags, fd, 0),
			     cases[i].expected_errno);
		ASSERT_SUCC(close(fd));
	}
}

FN_TEST(noexec_blocks_exec_access)
{
	ASSERT_ERRNO(access(NX_DIR "/sh", X_OK), EACCES);
	ASSERT_ERRNO(faccessat(AT_FDCWD, NX_DIR "/sh", X_OK, 0), EACCES);

	ASSERT_SUCC(access(NX_DIR "/sh", R_OK));
	ASSERT_SUCC(faccessat(AT_FDCWD, NX_DIR "/sh", R_OK, 0));
}

FN_AFTER_ALL(remove_fixtures)
{
	ASSERT_RES(unlink("/tmp/mf_link_plain"), _ret == 0 || errno == ENOENT);

	ASSERT_RES(umount2(NX_DIR, MNT_DETACH), _ret == 0 || errno == EINVAL);
	ASSERT_RES(umount2(ND_DIR, MNT_DETACH), _ret == 0 || errno == EINVAL);
	ASSERT_RES(umount2(NSF_DIR, MNT_DETACH), _ret == 0 || errno == EINVAL);

	ASSERT_RES(rmdir(NX_DIR), _ret == 0 || errno == ENOENT);
	ASSERT_RES(rmdir(ND_DIR), _ret == 0 || errno == ENOENT);
	ASSERT_RES(rmdir(NSF_DIR), _ret == 0 || errno == ENOENT);
}
