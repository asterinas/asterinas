// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <mqueue.h>
#include <signal.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#include "../../common/test.h"

#define MQUEUE_DIR "/dev/mqueue"
#define QUEUE_NAME "/test_queue"

// glibc marks `mq_timedsend` and `mq_timedreceive` with `__nonnull((2, 5))`,
// so a literal `NULL` timeout cannot be passed even though POSIX permits it.
// Use a far-future absolute timeout to stand in for an infinite wait.
static void set_infinite_timeout(struct timespec *ts)
{
	clock_gettime(CLOCK_REALTIME, ts);
	ts->tv_sec += 3600;
}

static void cleanup_mqueuefs(void)
{
	CHECK(umount(MQUEUE_DIR));
}

FN_SETUP(setup_mqueuefs)
{
	CHECK_WITH(mkdir(MQUEUE_DIR, 0755), _ret == 0 || errno == EEXIST);
	CHECK(mount("mqueue", MQUEUE_DIR, "mqueue", 0, NULL));
	CHECK(atexit(cleanup_mqueuefs));
}
END_SETUP()

FN_TEST(mqueuefs_mount_point_is_directory)
{
	struct stat st;
	TEST_SUCC(stat(MQUEUE_DIR, &st));
	TEST_RES(S_ISDIR(st.st_mode), _ret == 1);
}
END_TEST()

FN_TEST(mq_open_creates_a_queue)
{
	mqd_t mq = TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0644, NULL));
	TEST_SUCC(mq_close(mq));
	TEST_SUCC(mq_unlink(QUEUE_NAME));
}
END_TEST()

FN_TEST(mq_open_reopens_existing_queue)
{
	mqd_t mq1 =
		TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0644, NULL));
	struct stat before, after;
	TEST_SUCC(fstat(mq1, &before));
	TEST_RES(fcntl(mq1, F_GETFD) & FD_CLOEXEC, _ret == FD_CLOEXEC);
	TEST_SUCC(mq_close(mq1));

	mqd_t mq2 = TEST_SUCC(mq_open(QUEUE_NAME, O_RDWR));
	TEST_SUCC(fstat(mq2, &after));
	TEST_RES(before.st_ino == after.st_ino, _ret == 1);
	TEST_SUCC(mq_close(mq2));
	TEST_SUCC(mq_unlink(QUEUE_NAME));
}
END_TEST()

FN_TEST(mq_open_failed_creation_leaves_no_name)
{
	// Restrict only the child so even an unexpected failure leaves the
	// remaining tests with their original descriptor limit.
	pid_t pid = CHECK(fork());
	if (pid == 0) {
		struct rlimit limit = { 0, 0 };
		if (setrlimit(RLIMIT_NOFILE, &limit) != 0)
			_exit(1);
		mqd_t mq = mq_open(QUEUE_NAME, O_CREAT | O_EXCL | O_RDWR, 0600,
				   NULL);
		_exit(mq == -1 && errno == EMFILE ? 0 : 1);
	}
	int status;
	CHECK(waitpid(pid, &status, 0));
	TEST_RES(WIFEXITED(status) && WEXITSTATUS(status) == 0, _ret == 1);
	TEST_ERRNO(mq_unlink(QUEUE_NAME), ENOENT);
}
END_TEST()

FN_TEST(mq_open_concurrent_creators_share_one_inode)
{
	int gate[2];
	CHECK(pipe(gate));
	pid_t pid = CHECK(fork());
	if (pid == 0) {
		close(gate[1]);
		char start;
		if (read(gate[0], &start, 1) != 1)
			_exit(1);
		close(gate[0]);
		mqd_t mq = mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0600, NULL);
		struct stat st;
		if (mq == -1 || fstat(mq, &st) || mq_close(mq))
			_exit(1);
		struct stat named;
		if (stat(MQUEUE_DIR QUEUE_NAME, &named) != 0)
			_exit(1);
		_exit(named.st_ino != st.st_ino);
	}
	CHECK(close(gate[0]));
	CHECK(write(gate[1], "x", 1));
	CHECK(close(gate[1]));
	mqd_t mq = TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0600, NULL));
	int status;
	CHECK(waitpid(pid, &status, 0));
	TEST_RES(WIFEXITED(status) && WEXITSTATUS(status) == 0, _ret == 1);
	struct stat st, named;
	TEST_SUCC(fstat(mq, &st));
	TEST_SUCC(stat(MQUEUE_DIR QUEUE_NAME, &named));
	TEST_RES(st.st_ino == named.st_ino, _ret == 1);
	TEST_SUCC(mq_unlink(QUEUE_NAME));
	mqd_t replacement = TEST_SUCC(
		mq_open(QUEUE_NAME, O_CREAT | O_EXCL | O_RDWR, 0600, NULL));
	TEST_SUCC(fstat(replacement, &named));
	TEST_RES(st.st_ino != named.st_ino, _ret == 1);
	TEST_SUCC(mq_close(replacement));
	TEST_SUCC(mq_close(mq));
	TEST_SUCC(mq_unlink(QUEUE_NAME));
}
END_TEST()

FN_TEST(mq_open_create_survives_concurrent_unlink)
{
	// O_CREAT must resolve an existing queue or create its replacement,
	// even when the name is removed concurrently.
	pid_t pid = CHECK(fork());
	if (pid == 0) {
		for (int i = 0; i < 64; ++i) {
			if (mq_unlink(QUEUE_NAME) && errno != ENOENT)
				_exit(1);
			mqd_t mq = mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0600,
					   NULL);
			if (mq == -1 || mq_close(mq))
				_exit(1);
		}
		_exit(0);
	}
	int opened = 0;
	for (int i = 0; i < 64; ++i) {
		mqd_t mq = mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0600, NULL);
		if (mq == -1)
			break;
		CHECK(mq_close(mq));
		++opened;
	}
	int status;
	CHECK(waitpid(pid, &status, 0));
	TEST_RES(WIFEXITED(status) && WEXITSTATUS(status) == 0, _ret == 1);
	TEST_RES(opened, _ret == 64);
	TEST_SUCC(mq_unlink(QUEUE_NAME));
}
END_TEST()

FN_TEST(mq_open_missing_queue_fails_with_enoent)
{
	TEST_ERRNO(mq_open("/no_such_queue", O_RDONLY), ENOENT);
}
END_TEST()

FN_TEST(mq_open_excl_fails_with_eexist)
{
	mqd_t mq = TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0644, NULL));
	TEST_ERRNO(mq_open(QUEUE_NAME, O_CREAT | O_EXCL | O_RDWR, 0644, NULL),
		   EEXIST);
	TEST_SUCC(mq_close(mq));
	TEST_SUCC(mq_unlink(QUEUE_NAME));
}
END_TEST()

FN_TEST(mq_open_empty_name_fails_with_einval)
{
	TEST_ERRNO(mq_open("", O_CREAT | O_RDWR, 0644, NULL), EINVAL);
}
END_TEST()

FN_TEST(mq_open_name_with_slash_fails_with_einval)
{
	TEST_ERRNO(mq_open("/a/b", O_CREAT | O_RDWR, 0644, NULL), EINVAL);
}
END_TEST()

FN_TEST(mq_unlink_missing_queue_fails_with_enoent)
{
	TEST_ERRNO(mq_unlink("/no_such_queue"), ENOENT);
}
END_TEST()

FN_TEST(mq_unlink_removes_queue)
{
	mqd_t mq = TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0644, NULL));
	TEST_SUCC(mq_close(mq));
	TEST_SUCC(mq_unlink(QUEUE_NAME));
	TEST_ERRNO(mq_open(QUEUE_NAME, O_RDONLY), ENOENT);
}
END_TEST()

FN_TEST(mqueuefs_stat_queue_file)
{
	mqd_t mq = TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0644, NULL));

	struct stat st;
	TEST_SUCC(stat(MQUEUE_DIR QUEUE_NAME, &st));
	TEST_RES(S_ISREG(st.st_mode), _ret == 1);
	TEST_RES(st.st_uid == getuid(), _ret == 1);
	TEST_RES(st.st_gid == getgid(), _ret == 1);
	TEST_RES(st.st_size == 0, _ret == 1);

	TEST_SUCC(mq_close(mq));
	TEST_SUCC(mq_unlink(QUEUE_NAME));
}
END_TEST()

FN_TEST(mqueuefs_stat_missing_queue_fails_with_enoent)
{
	struct stat st;
	TEST_ERRNO(stat(MQUEUE_DIR "/no_such_queue", &st), ENOENT);
}
END_TEST()

FN_TEST(mqueuefs_stat_after_unlink_fails_with_enoent)
{
	mqd_t mq = TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0644, NULL));
	TEST_SUCC(mq_close(mq));

	struct stat st;
	TEST_SUCC(stat(MQUEUE_DIR QUEUE_NAME, &st));

	TEST_SUCC(mq_unlink(QUEUE_NAME));
	TEST_ERRNO(stat(MQUEUE_DIR QUEUE_NAME, &st), ENOENT);
}
END_TEST()

FN_TEST(mq_getattr_returns_queue_attributes)
{
	mqd_t mq = TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0644, NULL));

	struct mq_attr attr;
	TEST_SUCC(mq_getattr(mq, &attr));
	TEST_RES(attr.mq_flags == 0, _ret == 1);
	TEST_RES(attr.mq_maxmsg == 10, _ret == 1);
	TEST_RES(attr.mq_msgsize == 8192, _ret == 1);
	TEST_RES(attr.mq_curmsgs == 0, _ret == 1);

	TEST_SUCC(mq_close(mq));
	TEST_SUCC(mq_unlink(QUEUE_NAME));
}
END_TEST()

FN_TEST(mq_setattr_updates_nonblocking_flag)
{
	mqd_t mq = TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0644, NULL));

	struct mq_attr new_attr = { 0 };
	struct mq_attr old_attr;
	struct mq_attr cur_attr;

	new_attr.mq_flags = O_NONBLOCK;
	TEST_SUCC(mq_setattr(mq, &new_attr, &old_attr));
	TEST_RES(old_attr.mq_flags == 0, _ret == 1);

	TEST_SUCC(mq_getattr(mq, &cur_attr));
	TEST_RES(cur_attr.mq_flags == O_NONBLOCK, _ret == 1);

	new_attr.mq_flags = 0;
	TEST_SUCC(mq_setattr(mq, &new_attr, &old_attr));
	TEST_RES(old_attr.mq_flags == O_NONBLOCK, _ret == 1);

	TEST_SUCC(mq_getattr(mq, &cur_attr));
	TEST_RES(cur_attr.mq_flags == 0, _ret == 1);

	TEST_SUCC(mq_close(mq));
	TEST_SUCC(mq_unlink(QUEUE_NAME));
}
END_TEST()

FN_TEST(mq_setattr_rejects_unknown_flags)
{
	mqd_t mq = TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0644, NULL));

	struct mq_attr new_attr = { 0 };
	new_attr.mq_flags = 0x2;
	TEST_ERRNO(mq_setattr(mq, &new_attr, NULL), EINVAL);

	TEST_SUCC(mq_close(mq));
	TEST_SUCC(mq_unlink(QUEUE_NAME));
}
END_TEST()

FN_TEST(mq_getattr_invalid_fd_fails_with_ebadf)
{
	struct mq_attr attr;
	TEST_ERRNO(mq_getattr(-1, &attr), EBADF);
}
END_TEST()

FN_TEST(mq_setattr_invalid_fd_fails_with_ebadf)
{
	struct mq_attr attr = { 0 };
	TEST_ERRNO(mq_setattr(-1, &attr, NULL), EBADF);
}
END_TEST()

FN_TEST(mq_timedsend_and_timedreceive_roundtrip)
{
	struct mq_attr attr = { .mq_maxmsg = 2, .mq_msgsize = 16 };
	mqd_t mq =
		TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0644, &attr));

	struct timespec ts;
	set_infinite_timeout(&ts);

	const char *msg = "hello";
	unsigned int prio = 5;
	TEST_SUCC(mq_timedsend(mq, msg, strlen(msg), prio, &ts));

	char buf[16];
	unsigned int recv_prio;
	ssize_t n = TEST_SUCC(
		mq_timedreceive(mq, buf, sizeof(buf), &recv_prio, &ts));
	TEST_RES(n == (ssize_t)strlen(msg), _ret == 1);
	buf[n] = '\0';
	TEST_RES(strcmp(buf, msg) == 0, _ret == 1);
	TEST_RES(recv_prio == prio, _ret == 1);

	TEST_SUCC(mq_close(mq));
	TEST_SUCC(mq_unlink(QUEUE_NAME));
}
END_TEST()

FN_TEST(mq_timedreceive_returns_highest_priority_first)
{
	struct mq_attr attr = { .mq_maxmsg = 2, .mq_msgsize = 16 };
	mqd_t mq =
		TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0644, &attr));

	struct timespec ts;
	set_infinite_timeout(&ts);

	const char *low = "low";
	const char *high = "high";
	TEST_SUCC(mq_timedsend(mq, low, strlen(low), 1, &ts));
	TEST_SUCC(mq_timedsend(mq, high, strlen(high), 10, &ts));

	char buf[16];
	unsigned int prio;
	ssize_t n =
		TEST_SUCC(mq_timedreceive(mq, buf, sizeof(buf), &prio, &ts));
	buf[n] = '\0';
	TEST_RES(strcmp(buf, "high") == 0, _ret == 1);
	TEST_RES(prio == 10, _ret == 1);

	n = TEST_SUCC(mq_timedreceive(mq, buf, sizeof(buf), &prio, &ts));
	buf[n] = '\0';
	TEST_RES(strcmp(buf, "low") == 0, _ret == 1);
	TEST_RES(prio == 1, _ret == 1);

	TEST_SUCC(mq_close(mq));
	TEST_SUCC(mq_unlink(QUEUE_NAME));
}
END_TEST()

FN_TEST(mq_timedsend_oversized_message_fails_with_emsgsize)
{
	mqd_t mq = TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0644, NULL));

	struct timespec ts;
	set_infinite_timeout(&ts);

	char msg[8193];
	TEST_ERRNO(mq_timedsend(mq, msg, sizeof(msg), 0, &ts), EMSGSIZE);

	TEST_SUCC(mq_close(mq));
	TEST_SUCC(mq_unlink(QUEUE_NAME));
}
END_TEST()

FN_TEST(mq_timedsend_full_queue_nonblocking_fails_with_eagain)
{
	mqd_t mq = TEST_SUCC(
		mq_open(QUEUE_NAME, O_CREAT | O_RDWR | O_NONBLOCK, 0644, NULL));

	struct timespec ts;
	set_infinite_timeout(&ts);

	char msg[16] = "x";
	for (int i = 0; i < 10; i++) {
		TEST_SUCC(mq_timedsend(mq, msg, 1, 0, &ts));
	}

	TEST_ERRNO(mq_timedsend(mq, msg, 1, 0, &ts), EAGAIN);

	TEST_SUCC(mq_close(mq));
	TEST_SUCC(mq_unlink(QUEUE_NAME));
}
END_TEST()

FN_TEST(mq_timedreceive_empty_queue_times_out)
{
	struct mq_attr attr = { .mq_maxmsg = 2, .mq_msgsize = 16 };
	mqd_t mq =
		TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0644, &attr));

	struct timespec ts;
	TEST_SUCC(clock_gettime(CLOCK_REALTIME, &ts));
	ts.tv_nsec += 100 * 1000 * 1000;
	if (ts.tv_nsec >= 1000000000) {
		ts.tv_sec += 1;
		ts.tv_nsec -= 1000000000;
	}

	char buf[16];
	unsigned int prio;
	TEST_ERRNO(mq_timedreceive(mq, buf, sizeof(buf), &prio, &ts),
		   ETIMEDOUT);

	// A timed-out receiver must not consume the next message.
	TEST_SUCC(mq_send(mq, "x", 1, 0));
	TEST_RES(mq_timedreceive(mq, buf, sizeof(buf), &prio, &ts), _ret == 1);
	TEST_RES(buf[0] == 'x', _ret == 1);

	TEST_SUCC(mq_close(mq));
	TEST_SUCC(mq_unlink(QUEUE_NAME));
}
END_TEST()

FN_TEST(mq_receive_checks_queue_message_size)
{
	struct mq_attr attr = { .mq_maxmsg = 1, .mq_msgsize = 16 };
	mqd_t mq = TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR | O_NONBLOCK,
				     0644, &attr));
	char buf[16];
	TEST_ERRNO(mq_receive(mq, buf, 15, NULL), EMSGSIZE);
	TEST_SUCC(mq_send(mq, "x", 1, 0));
	TEST_ERRNO(mq_receive(mq, buf, 15, NULL), EMSGSIZE);
	TEST_RES(mq_receive(mq, buf, sizeof(buf), NULL), _ret == 1);
	TEST_RES(buf[0] == 'x', _ret == 1);
	TEST_SUCC(mq_close(mq));
	TEST_SUCC(mq_unlink(QUEUE_NAME));
}
END_TEST()

// Observe delivery through sigpending and restore the caller's signal state.
struct signal_state {
	sigset_t mask;
	struct sigaction action;
};

static void block_sigusr1(struct signal_state *saved)
{
	sigset_t set;
	sigemptyset(&set);
	sigaddset(&set, SIGUSR1);
	CHECK(sigprocmask(SIG_BLOCK, &set, &saved->mask));
	struct sigaction action = { .sa_handler = SIG_DFL };
	CHECK(sigaction(SIGUSR1, &action, &saved->action));
}

static void restore_sigusr1(const struct signal_state *saved)
{
	// Discard the test signal before restoring the original mask.
	struct sigaction ignore = { .sa_handler = SIG_IGN };
	CHECK(sigaction(SIGUSR1, &ignore, NULL));
	CHECK(sigaction(SIGUSR1, &saved->action, NULL));
	CHECK(sigprocmask(SIG_SETMASK, &saved->mask, NULL));
}

FN_TEST(mq_notify_delivers_signal)
{
	mqd_t mq = TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0644, NULL));

	struct signal_state saved;
	block_sigusr1(&saved);

	struct sigevent sev = { 0 };
	sev.sigev_notify = SIGEV_SIGNAL;
	sev.sigev_signo = SIGUSR1;
	sev.sigev_value.sival_int = 42;
	TEST_SUCC(mq_notify(mq, &sev));

	// The queue transitions from empty to non-empty, firing the notification.
	char msg = 'x';
	TEST_SUCC(mq_send(mq, &msg, 1, 0));

	sigset_t pending;
	TEST_SUCC(sigpending(&pending));
	TEST_RES(sigismember(&pending, SIGUSR1), _ret == 1);

	restore_sigusr1(&saved);
	TEST_SUCC(mq_close(mq));
	TEST_SUCC(mq_unlink(QUEUE_NAME));
}
END_TEST()

FN_TEST(mq_notify_cancel_prevents_delivery)
{
	mqd_t mq = TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0644, NULL));

	struct signal_state saved;
	block_sigusr1(&saved);

	struct sigevent sev = { 0 };
	sev.sigev_notify = SIGEV_SIGNAL;
	sev.sigev_signo = SIGUSR1;
	TEST_SUCC(mq_notify(mq, &sev));
	TEST_SUCC(mq_notify(mq, NULL));

	char msg = 'x';
	TEST_SUCC(mq_send(mq, &msg, 1, 0));

	sigset_t pending;
	TEST_SUCC(sigpending(&pending));
	TEST_RES(!sigismember(&pending, SIGUSR1), _ret == 1);

	restore_sigusr1(&saved);
	TEST_SUCC(mq_close(mq));
	TEST_SUCC(mq_unlink(QUEUE_NAME));
}
END_TEST()

FN_TEST(mq_notify_double_register_fails_with_ebusy)
{
	mqd_t mq = TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0644, NULL));

	struct sigevent sev = { 0 };
	sev.sigev_notify = SIGEV_SIGNAL;
	sev.sigev_signo = SIGUSR1;
	TEST_SUCC(mq_notify(mq, &sev));
	TEST_ERRNO(mq_notify(mq, &sev), EBUSY);

	TEST_SUCC(mq_notify(mq, NULL));
	TEST_SUCC(mq_close(mq));
	TEST_SUCC(mq_unlink(QUEUE_NAME));
}
END_TEST()

FN_TEST(mq_notify_sigev_none_succeeds)
{
	mqd_t mq = TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0644, NULL));

	struct sigevent sev = { 0 };
	sev.sigev_notify = SIGEV_NONE;
	TEST_SUCC(mq_notify(mq, &sev));

	TEST_SUCC(mq_close(mq));
	TEST_SUCC(mq_unlink(QUEUE_NAME));
}
END_TEST()

FN_TEST(mq_notify_close_cancels_registration)
{
	mqd_t mq = TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0644, NULL));
	mqd_t copy = TEST_SUCC(dup(mq));
	struct sigevent sev = { .sigev_notify = SIGEV_NONE };
	TEST_SUCC(mq_notify(mq, &sev));
	TEST_SUCC(mq_close(copy));
	TEST_SUCC(mq_notify(mq, &sev));
	TEST_SUCC(mq_close(mq));

	mq = TEST_SUCC(mq_open(QUEUE_NAME, O_RDWR));
	TEST_SUCC(mq_notify(mq, &sev));
	TEST_SUCC(mq_close(mq));
	TEST_SUCC(mq_unlink(QUEUE_NAME));
}
END_TEST()

FN_TEST(mq_notify_thread_unsupported)
{
	mqd_t mq = TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0644, NULL));

	struct sigevent sev = { 0 };
	sev.sigev_notify = SIGEV_THREAD;
	TEST_ERRNO(mq_notify(mq, &sev), EINVAL);

	TEST_SUCC(mq_close(mq));
	TEST_SUCC(mq_unlink(QUEUE_NAME));
}
END_TEST()

FN_TEST(mq_notify_invalid_signal_fails_with_einval)
{
	mqd_t mq = TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0644, NULL));

	struct sigevent sev = { 0 };
	sev.sigev_notify = SIGEV_SIGNAL;
	sev.sigev_signo = 999;
	TEST_ERRNO(mq_notify(mq, &sev), EINVAL);

	TEST_SUCC(mq_close(mq));
	TEST_SUCC(mq_unlink(QUEUE_NAME));
}
END_TEST()

FN_TEST(mq_notify_invalid_fd_fails_with_ebadf)
{
	struct sigevent sev = { 0 };
	sev.sigev_notify = SIGEV_NONE;
	TEST_ERRNO(mq_notify(-1, &sev), EBADF);
}
END_TEST()

// Returns 1 if `name` is listed in `dir_path`, 0 otherwise.
static int dir_contains(const char *dir_path, const char *name)
{
	DIR *dir = CHECK(opendir(dir_path));
	struct dirent *ent;
	int found = 0;

	while ((ent = readdir(dir)) != NULL) {
		if (strcmp(ent->d_name, name) == 0) {
			found = 1;
			break;
		}
	}
	CHECK(closedir(dir));
	return found;
}

FN_TEST(mqueuefs_readdir_lists_queue_files)
{
	mqd_t mq = TEST_SUCC(mq_open(QUEUE_NAME, O_CREAT | O_RDWR, 0644, NULL));

	// The queue is listed under `/dev/mqueue` without the leading `/`.
	TEST_RES(dir_contains(MQUEUE_DIR, "test_queue"), _ret == 1);

	TEST_SUCC(mq_close(mq));
	TEST_SUCC(mq_unlink(QUEUE_NAME));

	// Once unlinked, the queue no longer appears in `readdir`.
	TEST_RES(!dir_contains(MQUEUE_DIR, "test_queue"), _ret == 1);
}
END_TEST()

FN_TEST(mqueuefs_readdir_visits_each_queue_once)
{
	// Exercise directory enumeration with many live queues.
	enum { count = 80 };
	char name[64];
	int seen[count] = { 0 };
	struct mq_attr attr = { .mq_maxmsg = 1, .mq_msgsize = 1 };

	for (int i = 0; i < count; ++i) {
		snprintf(name, sizeof(name), "/mq_dir_%d", i);
		mqd_t mq = CHECK(
			mq_open(name, O_CREAT | O_EXCL | O_RDWR, 0600, &attr));
		CHECK(mq_close(mq));
	}

	DIR *dir = CHECK(opendir(MQUEUE_DIR));
	struct dirent *ent;
	while ((ent = readdir(dir)) != NULL) {
		int i;
		if (sscanf(ent->d_name, "mq_dir_%d", &i) == 1 && i >= 0 &&
		    i < count)
			++seen[i];
	}
	CHECK(closedir(dir));

	for (int i = 0; i < count; ++i) {
		snprintf(name, sizeof(name), "/mq_dir_%d", i);
		CHECK(mq_unlink(name));
		TEST_RES(seen[i], _ret == 1);
	}
}
END_TEST()
