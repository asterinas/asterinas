// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <sys/ipc.h>
#include <sys/sem.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#include "../../common/by_subsystem/capability.h"
#include "../../common/test.h"

#define SEMMNI 320000
#define SEMMSL 320000
#define SEMOPM 500
#define SEMVMX 32767

#define CUSTOM_KEY 0xdeadbeef

#define RMID_OWNER_UID 1000
#define RMID_STRANGER_UID 2000

#define SETTLE_MS 100
#define SHORT_TIMEOUT_MS 1000
#define LONG_TIMEOUT_MS 4000

union semun {
	int val;
	struct semid_ds *buf;
	unsigned short *array;
};

struct timed_semop_args {
	int semid;
	struct sembuf ops[2];
	size_t nops;
	long timeout_ms;
	int error;
};

static struct timespec timespec_from_ms(long milliseconds)
{
	return (struct timespec){
		.tv_sec = milliseconds / 1000,
		.tv_nsec = (milliseconds % 1000) * 1000000L,
	};
}

static void sleep_ms(long milliseconds)
{
	struct timespec request = timespec_from_ms(milliseconds);

	ASSERT_SUCC(nanosleep(&request, NULL));
}

static int create_sem_set(int nsems)
{
	return semget(IPC_PRIVATE, nsems, IPC_CREAT | 0600);
}

static int remove_sem_set(int semid)
{
	union semun arg = { 0 };

	return semctl(semid, 0, IPC_RMID, arg);
}

static int get_sem_val(int semid, int semnum)
{
	union semun arg = { 0 };

	return semctl(semid, semnum, GETVAL, arg);
}

static int set_sem_val(int semid, int semnum, int val)
{
	union semun arg = {
		.val = val,
	};

	return semctl(semid, semnum, SETVAL, arg);
}

static int get_sem_ncnt(int semid, int semnum)
{
	union semun arg = { 0 };

	return semctl(semid, semnum, GETNCNT, arg);
}

static int get_sem_zcnt(int semid, int semnum)
{
	union semun arg = { 0 };

	return semctl(semid, semnum, GETZCNT, arg);
}

static void *timed_semop_thread(void *data)
{
	struct timed_semop_args *args = data;
	struct timespec timeout = timespec_from_ms(args->timeout_ms);

	errno = 0;
	if (syscall(SYS_semtimedop, args->semid, args->ops, args->nops,
		    &timeout) == 0) {
		args->error = 0;
	} else {
		args->error = errno;
	}

	return NULL;
}

static int start_timed_semop_thread(pthread_t *thread,
				    struct timed_semop_args *args)
{
	return pthread_create(thread, NULL, &timed_semop_thread, args);
}

static int join_timed_semop_thread(pthread_t thread,
				   const struct timed_semop_args *args)
{
	int error = pthread_join(thread, NULL);

	if (error != 0) {
		return error;
	}
	return args->error;
}

static void become_user(uid_t uid)
{
	ASSERT_SUCC(setresgid(uid, uid, uid));
	ASSERT_SUCC(setresuid(uid, uid, uid));
}

typedef void (*child_fn)(void *);

static int run_child(child_fn fn, void *arg)
{
	pid_t pid = ASSERT_SUCC(fork());
	int status;

	if (pid == 0) {
		fn(arg);
		_exit(0);
	}

	ASSERT_SUCC(waitpid(pid, &status, 0));
	return (WIFEXITED(status) && WEXITSTATUS(status) == 0) ? 0 : -1;
}

static void create_set_as_owner(void *arg)
{
	int *pipefd = arg;
	int semid;

	become_user(RMID_OWNER_UID);
	semid = ASSERT_SUCC(create_sem_set(1));
	ASSERT_RES(write(pipefd[1], &semid, sizeof(semid)),
		   _ret == (ssize_t)sizeof(semid));
	ASSERT_SUCC(close(pipefd[1]));
}

static void remove_set_as_stranger(void *arg)
{
	int semid = *(int *)arg;

	become_user(RMID_STRANGER_UID);
	ASSERT_RES(remove_sem_set(semid), _ret == -1 && errno == EPERM);
}

static void remove_set_without_cap_sys_admin(void *arg)
{
	int semid = *(int *)arg;

	drop_capability(CAP_SYS_ADMIN);
	ASSERT_RES(remove_sem_set(semid), _ret == -1 && errno == EPERM);
}

static void remove_set_as_owner(void *arg)
{
	int semid = *(int *)arg;

	become_user(RMID_OWNER_UID);
	ASSERT_SUCC(remove_sem_set(semid));
}

static void signal_handler(int signum)
{
	(void)signum;
}

FN_BEFORE_ALL(install_signal_handler)
{
	struct sigaction action = {
		.sa_handler = signal_handler,
	};

	ASSERT_SUCC(sigemptyset(&action.sa_mask));
	ASSERT_SUCC(sigaction(SIGUSR1, &action, NULL));
}

FN_TEST(semget_reject_bad_semmnum)
{
	ASSERT_ERRNO(create_sem_set(0), EINVAL);
	ASSERT_ERRNO(create_sem_set(-1), EINVAL);
	ASSERT_ERRNO(create_sem_set(SEMMSL + 1), EINVAL);
}

FN_TEST(semget_accept_arbitrary_keys)
{
	int semid = ASSERT_SUCC(semget(CUSTOM_KEY, 1, IPC_CREAT | 0600));
	int semid2;

	/*
	 * FIXME: Asterinas rejects keys that hash to the same ID.
	 */
#ifdef __asterinas__
	ASSERT_ERRNO(semget(CUSTOM_KEY + SEMMNI, 1, IPC_CREAT | 0600), ENOSPC);
	ASSERT_ERRNO(semget(CUSTOM_KEY + SEMMNI, 0, 0), ENOENT);
	semid2 = ASSERT_RES(semget(CUSTOM_KEY + 1, 1, IPC_CREAT | 0600),
			    _ret != semid);
#else
	ASSERT_ERRNO(semget(CUSTOM_KEY + SEMMNI, 0, 0), ENOENT);
	semid2 = ASSERT_RES(semget(CUSTOM_KEY + SEMMNI, 1, IPC_CREAT | 0600),
			    _ret != semid);
#endif

	ASSERT_RES(semget(CUSTOM_KEY, 0, IPC_CREAT | 0600), _ret == semid);
	ASSERT_RES(semget(CUSTOM_KEY, 1, IPC_CREAT | 0600), _ret == semid);
	ASSERT_ERRNO(semget(CUSTOM_KEY, 0, IPC_CREAT | IPC_EXCL | 0600),
		     EEXIST);
	ASSERT_ERRNO(semget(CUSTOM_KEY, 1, IPC_CREAT | IPC_EXCL | 0600),
		     EEXIST);

	ASSERT_ERRNO(semget(CUSTOM_KEY, 2, IPC_CREAT | 0600), EINVAL);
	ASSERT_ERRNO(semget(CUSTOM_KEY, -1, IPC_CREAT | 0600), EINVAL);
	ASSERT_ERRNO(semget(CUSTOM_KEY, 2, 0), EINVAL);
	ASSERT_ERRNO(semget(CUSTOM_KEY, -1, 0), EINVAL);

	ASSERT_SUCC(remove_sem_set(semid));
	ASSERT_SUCC(remove_sem_set(semid2));
}

FN_TEST(semctl_reject_bad_semid)
{
	union semun arg = { 0 };
	int semid = ASSERT_SUCC(create_sem_set(1));
	int bad_semids[2] = { semid + 1, -1 };
	int i, bad_semid;

	for (i = 0; i < 2; ++i) {
		bad_semid = bad_semids[i];
		ASSERT_ERRNO(semctl(bad_semid, 0, IPC_STAT, arg), EINVAL);
		ASSERT_ERRNO(semctl(bad_semid, 0, IPC_RMID, arg), EINVAL);
		ASSERT_ERRNO(semctl(bad_semid, 0, GETNCNT, arg), EINVAL);
		ASSERT_ERRNO(semctl(bad_semid, 0, GETZCNT, arg), EINVAL);
		ASSERT_ERRNO(semctl(bad_semid, 0, GETVAL, arg), EINVAL);
		ASSERT_ERRNO(semctl(bad_semid, 0, SETVAL, arg), EINVAL);
	}

	ASSERT_SUCC(remove_sem_set(semid));
}

FN_TEST(semctl_ipc_commands_ignore_semnum)
{
	union semun arg = { 0 };
	struct semid_ds semid_ds;
	int semid = ASSERT_SUCC(create_sem_set(1));

	arg.buf = &semid_ds;
	ASSERT_SUCC(semctl(semid, -1, IPC_STAT, arg));
	ASSERT_SUCC(semctl(semid, -1, IPC_RMID, arg));
}

FN_TEST(semctl_waiter_counts_reject_bad_semnum)
{
	union semun arg = { 0 };
	int semid = ASSERT_SUCC(create_sem_set(1));

	ASSERT_ERRNO(semctl(semid, -1, GETNCNT, arg), EINVAL);
	ASSERT_ERRNO(semctl(semid, 1, GETNCNT, arg), EINVAL);
	ASSERT_ERRNO(semctl(semid, -1, GETZCNT, arg), EINVAL);
	ASSERT_ERRNO(semctl(semid, 1, GETZCNT, arg), EINVAL);

	ASSERT_SUCC(remove_sem_set(semid));
}

FN_TEST(semctl_get_set_values_reject_bad_semnum)
{
	int semid = ASSERT_SUCC(create_sem_set(1));

	ASSERT_ERRNO(get_sem_val(semid, 1), EINVAL);
	ASSERT_ERRNO(get_sem_val(semid, -1), EINVAL);
	ASSERT_ERRNO(set_sem_val(semid, 1, 0), EINVAL);
	ASSERT_ERRNO(set_sem_val(semid, -1, 0), EINVAL);

	ASSERT_SUCC(remove_sem_set(semid));
}

FN_TEST(semctl_set_values_reject_bad_values)
{
	int semid = ASSERT_SUCC(create_sem_set(1));

	ASSERT_ERRNO(set_sem_val(semid, 0, SEMVMX + 1), ERANGE);
	ASSERT_ERRNO(set_sem_val(semid, 0, -1), ERANGE);

	ASSERT_SUCC(remove_sem_set(semid));
}

FN_TEST(semctl_set_zeros_wake_pending_alterations)
{
	struct timed_semop_args wait = {
		.nops = 2,
		.timeout_ms = LONG_TIMEOUT_MS,
		.ops = { { .sem_num = 0, .sem_op = 0, .sem_flg = 0 },
			 { .sem_num = 1, .sem_op = -1, .sem_flg = 0 } },
	};
	pthread_t thread;
	int semid = ASSERT_SUCC(create_sem_set(2));

	ASSERT_SUCC(set_sem_val(semid, 0, 1));
	ASSERT_SUCC(set_sem_val(semid, 1, 1));

	wait.semid = semid;
	ASSERT_SUCC(start_timed_semop_thread(&thread, &wait));
	sleep_ms(SETTLE_MS);
	ASSERT_RES(get_sem_zcnt(semid, 0), _ret == 1);

	ASSERT_SUCC(set_sem_val(semid, 0, 0));
	ASSERT_RES(join_timed_semop_thread(thread, &wait), _ret == 0);
	ASSERT_RES(get_sem_val(semid, 0), _ret == 0);
	ASSERT_RES(get_sem_val(semid, 1), _ret == 0);

	ASSERT_SUCC(remove_sem_set(semid));
}

FN_TEST(semop_reject_bad_nops)
{
	struct sembuf op = { .sem_num = 0, .sem_op = 1, .sem_flg = 0 };
	int semid = ASSERT_SUCC(create_sem_set(1));

	ASSERT_ERRNO(semop(semid, &op, 0), EINVAL);
	ASSERT_ERRNO(semop(semid, &op, SEMOPM + 1), E2BIG);
	ASSERT_ERRNO(semop(semid, &op, -1), E2BIG);

	ASSERT_SUCC(remove_sem_set(semid));
}

FN_TEST(semop_reject_bad_semid)
{
	struct sembuf op = { .sem_num = 0, .sem_op = 1, .sem_flg = 0 };
	int semid = ASSERT_SUCC(create_sem_set(1));

	ASSERT_ERRNO(semop(semid + 1, &op, 1), EINVAL);
	ASSERT_ERRNO(semop(-1, &op, 1), EINVAL);

	ASSERT_SUCC(remove_sem_set(semid));
}

FN_TEST(semop_reject_bad_semnum)
{
	struct sembuf ops[2] = { { .sem_num = 0, .sem_op = -1, .sem_flg = 0 },
				 { .sem_num = 1, .sem_op = 0, .sem_flg = 0 } };
	int semid = ASSERT_SUCC(create_sem_set(2));

	ops[1].sem_num = 2;
	ASSERT_ERRNO(semop(semid, ops, 2), EFBIG);

	ops[1].sem_num = -1;
	ASSERT_ERRNO(semop(semid, ops, 2), EFBIG);

	ASSERT_SUCC(remove_sem_set(semid));
}

FN_TEST(semop_reject_bad_values)
{
	struct sembuf op = { .sem_num = 0, .sem_op = 1, .sem_flg = 0 };
	int semid = ASSERT_SUCC(create_sem_set(1));

	ASSERT_SUCC(set_sem_val(semid, 0, 1));

	op.sem_op = SEMVMX;
	ASSERT_ERRNO(semop(semid, &op, 1), ERANGE);

	ASSERT_SUCC(remove_sem_set(semid));
}

FN_TEST(semop_timeout_keeps_same_process_waiters)
{
	struct timed_semop_args short_wait = {
		.nops = 1,
		.timeout_ms = SHORT_TIMEOUT_MS,
		.ops = { { .sem_num = 0, .sem_op = -1, .sem_flg = 0 } },
	};
	struct timed_semop_args long_wait = {
		.nops = 1,
		.timeout_ms = LONG_TIMEOUT_MS,
		.ops = { { .sem_num = 0, .sem_op = -1, .sem_flg = 0 } },
	};
	struct sembuf post = { .sem_num = 0, .sem_op = 1, .sem_flg = 0 };
	pthread_t short_thread;
	pthread_t long_thread;
	int semid = ASSERT_SUCC(create_sem_set(1));

	short_wait.semid = semid;
	ASSERT_SUCC(start_timed_semop_thread(&short_thread, &short_wait));
	sleep_ms(SETTLE_MS);
	ASSERT_RES(get_sem_ncnt(semid, 0), _ret == 1);

	long_wait.semid = semid;
	ASSERT_SUCC(start_timed_semop_thread(&long_thread, &long_wait));
	sleep_ms(SETTLE_MS);
	ASSERT_RES(get_sem_ncnt(semid, 0), _ret == 2);

	ASSERT_RES(join_timed_semop_thread(short_thread, &short_wait),
		   _ret == EAGAIN);
	ASSERT_RES(get_sem_ncnt(semid, 0), _ret == 1);

	ASSERT_SUCC(semop(semid, &post, 1));
	ASSERT_RES(join_timed_semop_thread(long_thread, &long_wait), _ret == 0);
	ASSERT_RES(get_sem_val(semid, 0), _ret == 0);

	ASSERT_SUCC(remove_sem_set(semid));
}

FN_TEST(semop_is_interrupted_by_signal)
{
	struct sembuf wait = { .sem_num = 0, .sem_op = -1, .sem_flg = 0 };
	int semid = ASSERT_SUCC(create_sem_set(1));
	pid_t child = ASSERT_SUCC(fork());
	int status;

	if (child == 0) {
		ASSERT_RES(semop(semid, &wait, 1),
			   _ret == -1 && errno == EINTR);
		_exit(0);
	}

	sleep_ms(SETTLE_MS);
	ASSERT_RES(get_sem_ncnt(semid, 0), _ret == 1);
	ASSERT_SUCC(kill(child, SIGUSR1));

	ASSERT_RES(waitpid(child, &status, 0),
		   WIFEXITED(status) && WEXITSTATUS(status) == 0);
	ASSERT_RES(get_sem_ncnt(semid, 0), _ret == 0);

	ASSERT_SUCC(remove_sem_set(semid));
}

FN_TEST(semop_duplicate_semnum)
{
	struct sembuf ops[2] = {
		{ .sem_num = 0, .sem_op = 1, .sem_flg = 0 },
		{ .sem_num = 0, .sem_op = -1, .sem_flg = IPC_NOWAIT },
	};
	int semid = ASSERT_SUCC(create_sem_set(1));

	/*
	 * FIXME: Linux supports multiple operations on the same semaphore in a
	 * single `semop`, but Asterinas rejects this unsupported case before
	 * applying any operation.
	 */
#ifdef __asterinas__
	ASSERT_ERRNO(semop(semid, ops, 2), EOPNOTSUPP);
#else
	ASSERT_SUCC(semop(semid, ops, 2));
#endif
	ASSERT_RES(get_sem_val(semid, 0), _ret == 0);

	ASSERT_SUCC(remove_sem_set(semid));
}

FN_TEST(semop_sem_undo)
{
	struct sembuf op = {
		.sem_num = 0,
		.sem_op = 1,
		.sem_flg = SEM_UNDO,
	};
	int semid = ASSERT_SUCC(create_sem_set(1));

	/*
	 * FIXME: Linux applies `SEM_UNDO`, but Asterinas rejects the flag as it
	 * is not supported.
	 */
#ifdef __asterinas__
	ASSERT_ERRNO(semop(semid, &op, 1), EINVAL);
	ASSERT_RES(get_sem_val(semid, 0), _ret == 0);
#else
	ASSERT_SUCC(semop(semid, &op, 1));
	ASSERT_RES(get_sem_val(semid, 0), _ret == 1);
#endif

	ASSERT_SUCC(remove_sem_set(semid));
}

FN_TEST(semop_retries_pending_alterations)
{
	struct timed_semop_args first_wait = {
		.nops = 1,
		.timeout_ms = LONG_TIMEOUT_MS,
		.ops = { { .sem_num = 0, .sem_op = -1, .sem_flg = 0 } },
	};
	struct timed_semop_args second_wait = {
		.nops = 2,
		.timeout_ms = LONG_TIMEOUT_MS,
		.ops = { { .sem_num = 0, .sem_op = 1, .sem_flg = 0 },
			 { .sem_num = 1, .sem_op = -1, .sem_flg = 0 } },
	};
	struct sembuf release_second = {
		.sem_num = 1,
		.sem_op = 1,
		.sem_flg = 0,
	};
	pthread_t first_thread;
	pthread_t second_thread;
	int semid = ASSERT_SUCC(create_sem_set(2));

	first_wait.semid = semid;
	ASSERT_SUCC(start_timed_semop_thread(&first_thread, &first_wait));
	sleep_ms(SETTLE_MS);
	ASSERT_RES(get_sem_ncnt(semid, 0), _ret == 1);

	second_wait.semid = semid;
	ASSERT_SUCC(start_timed_semop_thread(&second_thread, &second_wait));
	sleep_ms(SETTLE_MS);
	ASSERT_RES(get_sem_ncnt(semid, 1), _ret == 1);

	ASSERT_SUCC(semop(semid, &release_second, 1));
	ASSERT_RES(join_timed_semop_thread(second_thread, &second_wait),
		   _ret == 0);
	ASSERT_RES(join_timed_semop_thread(first_thread, &first_wait),
		   _ret == 0);
	ASSERT_RES(get_sem_val(semid, 0), _ret == 0);
	ASSERT_RES(get_sem_val(semid, 1), _ret == 0);

	ASSERT_SUCC(remove_sem_set(semid));
}

FN_TEST(semop_updates_pid_with_or_without_alteration)
{
	union semun arg = { 0 };
	struct sembuf op = { .sem_num = 0, .sem_op = 0, .sem_flg = 0 };
	int semid = ASSERT_SUCC(create_sem_set(2));

	ASSERT_RES(semctl(semid, 0, GETPID, arg), _ret == 0);
	ASSERT_SUCC(semop(semid, &op, 1));
	ASSERT_RES(semctl(semid, 0, GETPID, arg), _ret == getpid());

	op.sem_num = 1;
	op.sem_op = 1;
	ASSERT_RES(semctl(semid, 1, GETPID, arg), _ret == 0);
	ASSERT_SUCC(semop(semid, &op, 1));
	ASSERT_RES(semctl(semid, 1, GETPID, arg), _ret == getpid());

	ASSERT_SUCC(remove_sem_set(semid));
}

FN_TEST(semctl_waiter_counts_report_blocking_semnum)
{
	struct timed_semop_args wait = {
		.nops = 2,
		.timeout_ms = LONG_TIMEOUT_MS,
		.ops = { { .sem_num = 0, .sem_op = 0, .sem_flg = 0 },
			 { .sem_num = 1, .sem_op = -1, .sem_flg = 0 } },
	};
	pthread_t thread;
	int semid = ASSERT_SUCC(create_sem_set(2));

	wait.semid = semid;
	ASSERT_SUCC(set_sem_val(semid, 0, 1));

	ASSERT_SUCC(start_timed_semop_thread(&thread, &wait));
	sleep_ms(SETTLE_MS);

	// We're waiting at the first semaphore for zeros.
	ASSERT_RES(get_sem_ncnt(semid, 0), _ret == 0);
	ASSERT_RES(get_sem_zcnt(semid, 0), _ret == 1);
	ASSERT_RES(get_sem_ncnt(semid, 1), _ret == 0);
	ASSERT_RES(get_sem_zcnt(semid, 1), _ret == 0);

	ASSERT_SUCC(set_sem_val(semid, 0, 0));
	sleep_ms(SETTLE_MS);

	// We're waiting at the second semaphore for decreasing.
	ASSERT_RES(get_sem_ncnt(semid, 0), _ret == 0);
	ASSERT_RES(get_sem_zcnt(semid, 0), _ret == 0);
	ASSERT_RES(get_sem_ncnt(semid, 1), _ret == 1);
	ASSERT_RES(get_sem_zcnt(semid, 1), _ret == 0);

	ASSERT_SUCC(set_sem_val(semid, 1, 1));
	ASSERT_RES(join_timed_semop_thread(thread, &wait), _ret == 0);

	// There are no waiters.
	ASSERT_RES(get_sem_ncnt(semid, 0), _ret == 0);
	ASSERT_RES(get_sem_zcnt(semid, 0), _ret == 0);
	ASSERT_RES(get_sem_ncnt(semid, 1), _ret == 0);
	ASSERT_RES(get_sem_zcnt(semid, 1), _ret == 0);

	ASSERT_RES(get_sem_val(semid, 0), _ret == 0);
	ASSERT_RES(get_sem_val(semid, 1), _ret == 0);

	ASSERT_SUCC(remove_sem_set(semid));
}

FN_TEST(semtimedop_reports_error_after_blocking)
{
	struct timed_semop_args wait = {
		.nops = 2,
		.timeout_ms = LONG_TIMEOUT_MS,
		.ops = { { .sem_num = 0, .sem_op = -1, .sem_flg = 0 },
			 { .sem_num = 1, .sem_op = 1, .sem_flg = 0 } },
	};
	pthread_t thread;
	int semid = ASSERT_SUCC(create_sem_set(2));

	ASSERT_SUCC(set_sem_val(semid, 1, SEMVMX));

	wait.semid = semid;
	ASSERT_SUCC(start_timed_semop_thread(&thread, &wait));
	sleep_ms(SETTLE_MS);
	ASSERT_RES(get_sem_ncnt(semid, 0), _ret == 1);

	ASSERT_SUCC(set_sem_val(semid, 0, 1));
	ASSERT_RES(join_timed_semop_thread(thread, &wait), _ret == ERANGE);
	ASSERT_RES(get_sem_val(semid, 0), _ret == 1);
	ASSERT_RES(get_sem_val(semid, 1), _ret == SEMVMX);

	ASSERT_SUCC(remove_sem_set(semid));
}

FN_TEST(semop_updates_otime_after_blocking)
{
	union semun arg = { 0 };
	struct timed_semop_args wait = {
		.nops = 1,
		.timeout_ms = LONG_TIMEOUT_MS,
		.ops = { { .sem_num = 0, .sem_op = -1, .sem_flg = 0 } }
	};
	pthread_t thread;
	struct semid_ds semid_ds;
	int semid = ASSERT_SUCC(create_sem_set(1));

	wait.semid = semid;
	ASSERT_SUCC(start_timed_semop_thread(&thread, &wait));
	sleep_ms(SETTLE_MS);
	ASSERT_RES(get_sem_ncnt(semid, 0), _ret == 1);

	arg.buf = &semid_ds;
	ASSERT_RES(semctl(semid, 0, IPC_STAT, arg), semid_ds.sem_otime == 0);

	ASSERT_SUCC(set_sem_val(semid, 0, 1));
	ASSERT_RES(join_timed_semop_thread(thread, &wait), _ret == 0);
	ASSERT_RES(get_sem_val(semid, 0), _ret == 0);

	arg.buf = &semid_ds;
	ASSERT_RES(semctl(semid, 0, IPC_STAT, arg), semid_ds.sem_otime != 0);

	ASSERT_SUCC(remove_sem_set(semid));
}

FN_TEST(semctl_rmid_requires_owner_or_cap_sys_admin)
{
	int pipefd[2];
	int semid = -1;

	ASSERT_SUCC(pipe(pipefd));
	ASSERT_RES(run_child(create_set_as_owner, pipefd), _ret == 0);
	ASSERT_SUCC(close(pipefd[1]));
	ASSERT_RES(read(pipefd[0], &semid, sizeof(semid)),
		   _ret == (ssize_t)sizeof(semid));
	ASSERT_SUCC(close(pipefd[0]));

	// A user that is neither the owner nor has `CAP_SYS_ADMIN` is refused.
	ASSERT_RES(run_child(remove_set_as_stranger, &semid), _ret == 0);

	// Being root is not enough; only the effective `CAP_SYS_ADMIN` authorizes
	// removing another user's set.
	ASSERT_RES(run_child(remove_set_without_cap_sys_admin, &semid),
		   _ret == 0);

	// The unprivileged owner can remove its own set.
	ASSERT_RES(run_child(remove_set_as_owner, &semid), _ret == 0);

	ASSERT_SUCC(pipe(pipefd));
	ASSERT_RES(run_child(create_set_as_owner, pipefd), _ret == 0);
	ASSERT_SUCC(close(pipefd[1]));
	ASSERT_RES(read(pipefd[0], &semid, sizeof(semid)),
		   _ret == (ssize_t)sizeof(semid));
	ASSERT_SUCC(close(pipefd[0]));

	// The caller has `CAP_SYS_ADMIN`, so it can remove another user's set.
	ASSERT_SUCC(remove_sem_set(semid));
}
