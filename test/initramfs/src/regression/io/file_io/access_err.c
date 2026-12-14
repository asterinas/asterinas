// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <sys/file.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/by_subsystem/capability.h"
#include "../../common/test.h"

#define FILENAME "/tmp/testfile"
#define DIRNAME "/tmp"
#define PAGE_SIZE 4096

static struct flock f_rdlck = {
	.l_type = F_RDLCK,
	.l_whence = SEEK_SET,
	.l_start = 0,
	.l_len = 1024,
};
static struct flock f_wrlck = {
	.l_type = F_WRLCK,
	.l_whence = SEEK_SET,
	.l_start = 0,
	.l_len = 1024,
};
static struct flock f_unlck = {
	.l_type = F_UNLCK,
	.l_whence = SEEK_SET,
	.l_start = 0,
	.l_len = 1024,
};

FN_BEFORE_ALL(create)
{
	ASSERT_SUCC(creat(FILENAME, 0666));
}

FN_TEST(access_mode)
{
	ASSERT_ERRNO(access(FILENAME, 0x10000), EINVAL);
	ASSERT_ERRNO(access(FILENAME, -1), EINVAL);
	ASSERT_ERRNO(faccessat(AT_FDCWD, FILENAME, 0x10000, 0), EINVAL);
	ASSERT_ERRNO(syscall(SYS_faccessat2, AT_FDCWD, FILENAME, 0x10000, 0),
		     EINVAL);
}

FN_TEST(readable)
{
	int fd;
	char buf[1];
	void *addr;
	struct pollfd pfd;

	// Test 1: Normal file

	fd = ASSERT_SUCC(open(FILENAME, O_RDONLY));

	ASSERT_SUCC(read(fd, buf, sizeof(buf)));
	ASSERT_ERRNO(write(fd, buf, sizeof(buf)), EBADF);
	ASSERT_SUCC(lseek(fd, 0, SEEK_SET));
	ASSERT_SUCC(lseek(fd, 0, SEEK_END));
	ASSERT_ERRNO(ioctl(fd, TCGETS), ENOTTY);
	ASSERT_ERRNO(ftruncate(fd, 1), EINVAL);
	ASSERT_ERRNO(fallocate(fd, FALLOC_FL_KEEP_SIZE, 0, 1), EBADF);

	addr = mmap(NULL, PAGE_SIZE, PROT_READ, MAP_SHARED, fd, 0);
	ASSERT(addr != MAP_FAILED);
	ASSERT_SUCC(munmap(addr, PAGE_SIZE));
	errno = 0;
	ASSERT(mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE, MAP_SHARED, fd,
		    0) == MAP_FAILED &&
	       errno == EACCES);

	ASSERT_SUCC(flock(fd, LOCK_SH));
	ASSERT_SUCC(flock(fd, LOCK_UN));
	ASSERT_SUCC(flock(fd, LOCK_EX));
	ASSERT_SUCC(flock(fd, LOCK_UN));

	ASSERT_SUCC(fcntl(fd, F_SETLK, &f_rdlck));
	ASSERT_SUCC(fcntl(fd, F_SETLK, &f_unlck));
	ASSERT_ERRNO(fcntl(fd, F_SETLK, &f_wrlck), EBADF);
	ASSERT_SUCC(fcntl(fd, F_SETLK, &f_unlck));

	ASSERT_RES(fcntl(fd, F_GETLK, &f_rdlck), f_rdlck.l_type == F_UNLCK);
	ASSERT_RES(fcntl(fd, F_GETLK, &f_wrlck), f_wrlck.l_type == F_UNLCK);
	f_rdlck.l_type = F_RDLCK;
	f_wrlck.l_type = F_WRLCK;

	pfd.fd = fd;
	pfd.events = POLLIN | POLLOUT;
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLIN | POLLOUT));

	ASSERT_SUCC(close(fd));

	// Test 2: Directory

	fd = ASSERT_SUCC(open(DIRNAME, O_RDONLY));

	ASSERT_ERRNO(read(fd, buf, sizeof(buf)), EISDIR);
	ASSERT_ERRNO(write(fd, buf, sizeof(buf)), EBADF);
	ASSERT_SUCC(lseek(fd, 0, SEEK_SET));
	ASSERT_ERRNO(lseek(fd, 0, SEEK_END), EINVAL);
	ASSERT_ERRNO(ioctl(fd, TCGETS), ENOTTY);
	ASSERT_ERRNO(ftruncate(fd, 1), EINVAL);
	ASSERT_ERRNO(fallocate(fd, FALLOC_FL_KEEP_SIZE, 0, 1), EBADF);

	errno = 0;
	ASSERT(mmap(NULL, PAGE_SIZE, PROT_READ, MAP_SHARED, fd, 0) ==
		       MAP_FAILED &&
	       errno == ENODEV);
	errno = 0;
	ASSERT(mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE, MAP_SHARED, fd,
		    0) == MAP_FAILED &&
	       errno == EACCES);

	ASSERT_SUCC(flock(fd, LOCK_SH));
	ASSERT_SUCC(flock(fd, LOCK_UN));
	ASSERT_SUCC(flock(fd, LOCK_EX));
	ASSERT_SUCC(flock(fd, LOCK_UN));

	ASSERT_SUCC(fcntl(fd, F_SETLK, &f_rdlck));
	ASSERT_SUCC(fcntl(fd, F_SETLK, &f_unlck));
	ASSERT_ERRNO(fcntl(fd, F_SETLK, &f_wrlck), EBADF);
	ASSERT_SUCC(fcntl(fd, F_SETLK, &f_unlck));

	ASSERT_RES(fcntl(fd, F_GETLK, &f_rdlck), f_rdlck.l_type == F_UNLCK);
	ASSERT_RES(fcntl(fd, F_GETLK, &f_wrlck), f_wrlck.l_type == F_UNLCK);
	f_rdlck.l_type = F_RDLCK;
	f_wrlck.l_type = F_WRLCK;

	ASSERT_SUCC(close(fd));
}

FN_TEST(writeable)
{
	int fd;
	char buf[1];
	struct pollfd pfd;

	// Test 1: Normal file

	fd = ASSERT_SUCC(open(FILENAME, O_WRONLY));

	ASSERT_ERRNO(read(fd, buf, sizeof(buf)), EBADF);
	ASSERT_SUCC(write(fd, buf, sizeof(buf)));
	ASSERT_SUCC(lseek(fd, 0, SEEK_SET));
	ASSERT_SUCC(lseek(fd, 0, SEEK_END));
	ASSERT_ERRNO(ioctl(fd, TCGETS), ENOTTY);
	ASSERT_SUCC(ftruncate(fd, 1));
	ASSERT_SUCC(fallocate(fd, FALLOC_FL_KEEP_SIZE, 0, 1));

	errno = 0;
	ASSERT(mmap(NULL, PAGE_SIZE, PROT_READ, MAP_SHARED, fd, 0) ==
		       MAP_FAILED &&
	       errno == EACCES);
	errno = 0;
	ASSERT(mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE, MAP_SHARED, fd,
		    0) == MAP_FAILED &&
	       errno == EACCES);

	ASSERT_SUCC(flock(fd, LOCK_SH));
	ASSERT_SUCC(flock(fd, LOCK_UN));
	ASSERT_SUCC(flock(fd, LOCK_EX));
	ASSERT_SUCC(flock(fd, LOCK_UN));

	ASSERT_ERRNO(fcntl(fd, F_SETLK, &f_rdlck), EBADF);
	ASSERT_SUCC(fcntl(fd, F_SETLK, &f_unlck));
	ASSERT_SUCC(fcntl(fd, F_SETLK, &f_wrlck));
	ASSERT_SUCC(fcntl(fd, F_SETLK, &f_unlck));

	ASSERT_RES(fcntl(fd, F_GETLK, &f_rdlck), f_rdlck.l_type == F_UNLCK);
	ASSERT_RES(fcntl(fd, F_GETLK, &f_wrlck), f_wrlck.l_type == F_UNLCK);
	f_rdlck.l_type = F_RDLCK;
	f_wrlck.l_type = F_WRLCK;

	pfd.fd = fd;
	pfd.events = POLLIN | POLLOUT;
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLIN | POLLOUT));

	ASSERT_SUCC(close(fd));

	// Test 2: Directory

	ASSERT_ERRNO(open(DIRNAME, O_WRONLY), EISDIR);
	ASSERT_ERRNO(open(DIRNAME, O_RDWR), EISDIR);
}

FN_TEST(path)
{
	int fd;
	char buf[1];
	struct iovec empty_iov = {
		.iov_base = buf,
		.iov_len = 0,
	};
	struct iovec single_byte_iov = {
		.iov_base = buf,
		.iov_len = 1,
	};
	struct pollfd pfd;

	// Test 1: Normal file

	fd = ASSERT_SUCC(open(FILENAME, O_RDWR | O_PATH));

	ASSERT_ERRNO(read(fd, buf, sizeof(buf)), EBADF);
	ASSERT_ERRNO(write(fd, buf, sizeof(buf)), EBADF);
	ASSERT_ERRNO(lseek(fd, 0, SEEK_SET), EBADF);
	ASSERT_ERRNO(lseek(fd, 0, SEEK_END), EBADF);
	ASSERT_ERRNO(ioctl(fd, TCGETS), EBADF);
	ASSERT_ERRNO(ftruncate(fd, 1), EBADF);
	ASSERT_ERRNO(fallocate(fd, FALLOC_FL_KEEP_SIZE, 0, 1), EBADF);

	/*
	 * Regression coverage for `O_PATH` positional I/O. This complements
	 * the existing `lseek` checks so that zero-length and nonzero-length
	 * `pread`/`pwrite`/`preadv`/`pwritev` all keep returning `EBADF`
	 * like Linux.
	 */
	ASSERT_ERRNO(pread(fd, buf, 0, 0), EBADF);
	ASSERT_ERRNO(pread(fd, buf, 1, 0), EBADF);
	ASSERT_ERRNO(pwrite(fd, buf, 0, 0), EBADF);
	ASSERT_ERRNO(pwrite(fd, buf, 1, 0), EBADF);
	ASSERT_ERRNO(syscall(SYS_preadv, fd, NULL, 0, 0, 0), EBADF);
	ASSERT_ERRNO(syscall(SYS_pwritev, fd, NULL, 0, 0, 0), EBADF);
	ASSERT_ERRNO(syscall(SYS_preadv, fd, &empty_iov, 1, 0, 0), EBADF);
	ASSERT_ERRNO(syscall(SYS_pwritev, fd, &empty_iov, 1, 0, 0), EBADF);
	ASSERT_ERRNO(syscall(SYS_preadv, fd, &single_byte_iov, 1, 0, 0), EBADF);
	ASSERT_ERRNO(syscall(SYS_pwritev, fd, &single_byte_iov, 1, 0, 0),
		     EBADF);

	errno = 0;
	ASSERT(mmap(NULL, PAGE_SIZE, PROT_READ, MAP_SHARED, fd, 0) ==
		       MAP_FAILED &&
	       errno == EBADF);
	errno = 0;
	ASSERT(mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE, MAP_SHARED, fd,
		    0) == MAP_FAILED &&
	       errno == EBADF);

	ASSERT_ERRNO(flock(fd, LOCK_SH), EBADF);
	ASSERT_ERRNO(flock(fd, LOCK_UN), EBADF);
	ASSERT_ERRNO(flock(fd, LOCK_EX), EBADF);
	ASSERT_ERRNO(flock(fd, LOCK_UN), EBADF);

	ASSERT_ERRNO(fcntl(fd, F_SETLK, &f_rdlck), EBADF);
	ASSERT_ERRNO(fcntl(fd, F_SETLK, &f_unlck), EBADF);
	ASSERT_ERRNO(fcntl(fd, F_SETLK, &f_wrlck), EBADF);
	ASSERT_ERRNO(fcntl(fd, F_SETLK, &f_unlck), EBADF);

	ASSERT_ERRNO(fcntl(fd, F_GETLK, &f_rdlck), EBADF);
	ASSERT_ERRNO(fcntl(fd, F_GETLK, &f_wrlck), EBADF);

	pfd.fd = fd;
	pfd.events = POLLIN | POLLOUT;
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == POLLNVAL);

	ASSERT_SUCC(close(fd));

	// Test 2: Directory

	fd = ASSERT_SUCC(open(DIRNAME, O_RDWR | O_PATH));

	ASSERT_ERRNO(read(fd, buf, sizeof(buf)), EBADF);
	ASSERT_ERRNO(write(fd, buf, sizeof(buf)), EBADF);
	ASSERT_ERRNO(lseek(fd, 0, SEEK_SET), EBADF);
	ASSERT_ERRNO(lseek(fd, 0, SEEK_END), EBADF);
	ASSERT_ERRNO(ioctl(fd, TCGETS), EBADF);
	ASSERT_ERRNO(ftruncate(fd, 1), EBADF);
	ASSERT_ERRNO(fallocate(fd, FALLOC_FL_KEEP_SIZE, 0, 1), EBADF);

	/*
	 * Regression coverage for `O_PATH` positional I/O. For details, see
	 * comments above in "Test 1: Normal file".
	 */
	ASSERT_ERRNO(pread(fd, buf, 0, 0), EBADF);
	ASSERT_ERRNO(pread(fd, buf, 1, 0), EBADF);
	ASSERT_ERRNO(pwrite(fd, buf, 0, 0), EBADF);
	ASSERT_ERRNO(pwrite(fd, buf, 1, 0), EBADF);
	ASSERT_ERRNO(syscall(SYS_preadv, fd, NULL, 0, 0, 0), EBADF);
	ASSERT_ERRNO(syscall(SYS_pwritev, fd, NULL, 0, 0, 0), EBADF);
	ASSERT_ERRNO(syscall(SYS_preadv, fd, &empty_iov, 1, 0, 0), EBADF);
	ASSERT_ERRNO(syscall(SYS_pwritev, fd, &empty_iov, 1, 0, 0), EBADF);
	ASSERT_ERRNO(syscall(SYS_preadv, fd, &single_byte_iov, 1, 0, 0), EBADF);
	ASSERT_ERRNO(syscall(SYS_pwritev, fd, &single_byte_iov, 1, 0, 0),
		     EBADF);

	errno = 0;
	ASSERT(mmap(NULL, PAGE_SIZE, PROT_READ, MAP_SHARED, fd, 0) ==
		       MAP_FAILED &&
	       errno == EBADF);
	errno = 0;
	ASSERT(mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE, MAP_SHARED, fd,
		    0) == MAP_FAILED &&
	       errno == EBADF);

	ASSERT_ERRNO(flock(fd, LOCK_SH), EBADF);
	ASSERT_ERRNO(flock(fd, LOCK_UN), EBADF);
	ASSERT_ERRNO(flock(fd, LOCK_EX), EBADF);
	ASSERT_ERRNO(flock(fd, LOCK_UN), EBADF);

	ASSERT_ERRNO(fcntl(fd, F_SETLK, &f_rdlck), EBADF);
	ASSERT_ERRNO(fcntl(fd, F_SETLK, &f_unlck), EBADF);
	ASSERT_ERRNO(fcntl(fd, F_SETLK, &f_wrlck), EBADF);
	ASSERT_ERRNO(fcntl(fd, F_SETLK, &f_unlck), EBADF);

	ASSERT_ERRNO(fcntl(fd, F_GETLK, &f_rdlck), EBADF);
	ASSERT_ERRNO(fcntl(fd, F_GETLK, &f_wrlck), EBADF);

	ASSERT_SUCC(close(fd));
}

FN_TEST(flags)
{
	int fd;
	char buf[5];

	fd = ASSERT_SUCC(open(FILENAME, O_WRONLY));
	ASSERT_RES(write(fd, "hello", 5), _ret == 5);
	ASSERT_SUCC(close(fd));

	// `O_PATH | O_TRUNC` has no effect.
	fd = ASSERT_SUCC(open(FILENAME, O_WRONLY | O_PATH | O_TRUNC));
	ASSERT_SUCC(close(fd));
	fd = ASSERT_SUCC(open(FILENAME, O_RDONLY));
	ASSERT_RES(read(fd, buf, sizeof(buf)),
		   _ret == 5 && memcmp(buf, "hello", 5) == 0);
	ASSERT_SUCC(close(fd));

	// `O_RDONLY | O_TRUNC` will truncate the file.
	fd = ASSERT_SUCC(open(FILENAME, O_RDONLY | O_TRUNC));
	ASSERT_RES(read(fd, buf, sizeof(buf)), _ret == 0);
	ASSERT_SUCC(close(fd));

	// `O_PATH | O_CREAT` has no effect.
	ASSERT_ERRNO(open("/tmp/file_does_not_exist", O_PATH | O_CREAT, 0644),
		     ENOENT);
}

FN_TEST(truncation_requires_write_permission)
{
	const char data[] = "hello";
	struct stat st;
	pid_t pid;
	int status;
	int fd;

	fd = ASSERT_SUCC(open(FILENAME, O_WRONLY | O_TRUNC));
	ASSERT_RES(write(fd, data, sizeof(data) - 1),
		   _ret == (ssize_t)(sizeof(data) - 1));
	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(chmod(FILENAME, S_IRUSR | S_IRGRP));

	pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		drop_capability(CAP_DAC_OVERRIDE);
		ASSERT_ERRNO(open(FILENAME, O_RDONLY | O_TRUNC), EACCES);

		ASSERT_ERRNO(truncate(FILENAME, 0), EACCES);
		_exit(EXIT_SUCCESS);
	}

	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == EXIT_SUCCESS);
	ASSERT_SUCC(chmod(FILENAME, 0666));
	ASSERT_RES(stat(FILENAME, &st),
		   _ret == 0 && st.st_size == (off_t)(sizeof(data) - 1));
}

FN_TEST(ftruncate_after_write_permission_removed)
{
	struct stat st;
	pid_t pid;
	int status;
	int fd;

	/*
	 * A writable file descriptor keeps its ftruncate authority after the
	 * inode's write mode bits are removed.
	 */
	ASSERT_SUCC(chmod(FILENAME, 0666));
	fd = ASSERT_SUCC(open(FILENAME, O_WRONLY));
	ASSERT_SUCC(ftruncate(fd, 0));
	ASSERT_SUCC(chmod(FILENAME, S_IRUSR | S_IRGRP));

	pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		drop_capability(CAP_DAC_OVERRIDE);
		ASSERT_SUCC(ftruncate(fd, 1));
		ASSERT_SUCC(close(fd));
		_exit(EXIT_SUCCESS);
	}

	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == EXIT_SUCCESS);
	ASSERT_SUCC(chmod(FILENAME, 0666));
	ASSERT_RES(fstat(fd, &st), _ret == 0 && st.st_size == 1);
	ASSERT_SUCC(close(fd));
}

FN_AFTER_ALL(unlink)
{
	ASSERT_SUCC(unlink(FILENAME));
}
