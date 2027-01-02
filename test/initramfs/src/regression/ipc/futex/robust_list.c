// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/futex.h>
#include <pthread.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#include "../../common/capability.h"
#include "../../common/test.h"

#define EXEC_CHILD_ENV "ROBUST_LIST_EXEC_OLD_HEAD"
#define UNMAPPED_SENTINEL \
	((struct robust_list_head *)(uintptr_t)0xdeadbeef0000ULL)
#define ROBUST_LIST_PI_BIT 1ULL
#define KERNEL_BAD_ADDR ((uintptr_t)0xffff800000000000ULL)
#define TEST_UID 1000
#define TEST_GID 1000

static pid_t raw_gettid(void)
{
	return (pid_t)syscall(SYS_gettid);
}

static long sys_set_robust_list(struct robust_list_head *head, size_t len)
{
	return syscall(SYS_set_robust_list, head, len);
}

static long sys_get_robust_list(int pid, struct robust_list_head **head_ptr,
				size_t *len_ptr)
{
	return syscall(SYS_get_robust_list, pid, head_ptr, len_ptr);
}

static long sys_futex(uint32_t *uaddr, int op, uint32_t val,
		      const struct timespec *timeout)
{
	return syscall(SYS_futex, uaddr, op, val, timeout, NULL, 0);
}

static void init_empty_head(struct robust_list_head *head)
{
	head->list.next = &head->list;
	head->futex_offset = 0;
	head->list_op_pending = NULL;
}

FN_SETUP(exec_child_check)
{
	const char *old_head_env = getenv(EXEC_CHILD_ENV);
	if (!old_head_env)
		return;

	uintptr_t old_head = (uintptr_t)strtoull(old_head_env, NULL, 16);
	struct robust_list_head *head = UNMAPPED_SENTINEL;
	size_t len = 0;

	// glibc registers its own TLS `robust_list_head` before constructors
	// run, so check that the old pre-exec head is gone here; the parent
	// checks `shared->tid_entry.futex_word` (`FUTEX_OWNER_DIED`) to verify
	// that robust list cleanup ran during `execve`.
	CHECK_WITH(sys_get_robust_list(0, &head, &len),
		   _ret == 0 && len == sizeof(*head) &&
			   (uintptr_t)head != old_head);
	_exit(EXIT_SUCCESS);
}
END_SETUP()

struct syscall_outcome {
	long ret;
	int err;
};

static struct syscall_outcome
call_set_robust_list(struct robust_list_head *head, size_t len)
{
	struct syscall_outcome out;

	errno = 0;
	out.ret = sys_set_robust_list(head, len);
	out.err = errno;
	return out;
}

struct validation_ctx {
	struct syscall_outcome null_head;
	struct syscall_outcome unmapped_head;
	struct syscall_outcome valid_head;
	struct syscall_outcome len_zero;
	struct syscall_outcome len_short;
	struct syscall_outcome len_long;
	struct syscall_outcome len_max;
	struct syscall_outcome clear_head;
};

static void *set_robust_list_validation_fn(void *arg)
{
	struct validation_ctx *ctx = arg;
	struct robust_list_head head;

	init_empty_head(&head);

	ctx->null_head = call_set_robust_list(NULL, sizeof(head));
	ctx->unmapped_head =
		call_set_robust_list(UNMAPPED_SENTINEL, sizeof(head));
	ctx->valid_head = call_set_robust_list(&head, sizeof(head));

	ctx->len_zero = call_set_robust_list(&head, 0);
	ctx->len_short = call_set_robust_list(&head, sizeof(head) - 1);
	ctx->len_long = call_set_robust_list(&head, sizeof(head) + 1);
	ctx->len_max = call_set_robust_list(&head, (size_t)-1);

	// Reset to NULL before returning so thread exit does not reference the
	// stack-local head after this function returns.
	ctx->clear_head = call_set_robust_list(NULL, sizeof(head));
	return NULL;
}

FN_TEST(set_robust_list_validation)
{
	// Run inside a dedicated child thread so the main thread's libc TLS
	// robust list head remains untouched.
	struct validation_ctx ctx = { 0 };
	pthread_t th;

	TEST_SUCC(
		pthread_create(&th, NULL, set_robust_list_validation_fn, &ctx));
	TEST_SUCC(pthread_join(th, NULL));

	TEST_RES(ctx.null_head.ret, _ret == 0 && ctx.null_head.err == 0);
	TEST_RES(ctx.unmapped_head.ret,
		 _ret == 0 && ctx.unmapped_head.err == 0);
	TEST_RES(ctx.valid_head.ret, _ret == 0 && ctx.valid_head.err == 0);

	TEST_RES(ctx.len_zero.ret, _ret == -1 && ctx.len_zero.err == EINVAL);
	TEST_RES(ctx.len_short.ret, _ret == -1 && ctx.len_short.err == EINVAL);
	TEST_RES(ctx.len_long.ret, _ret == -1 && ctx.len_long.err == EINVAL);
	TEST_RES(ctx.len_max.ret, _ret == -1 && ctx.len_max.err == EINVAL);

	TEST_RES(ctx.clear_head.ret, _ret == 0 && ctx.clear_head.err == 0);
}
END_TEST()

static void *exit_with_head_fn(void *arg)
{
	struct robust_list_head *head = arg;

	CHECK_WITH(sys_set_robust_list(head, sizeof(*head)), _ret == 0);
	return NULL;
}

FN_TEST(null_and_unmapped_head_on_exit)
{
	pthread_t null_th, unmapped_th;

	// Thread exit must silently ignore NULL and unmapped robust list heads
	// without faulting.
	TEST_SUCC(pthread_create(&null_th, NULL, exit_with_head_fn, NULL));
	TEST_SUCC(pthread_join(null_th, NULL));

	TEST_SUCC(pthread_create(&unmapped_th, NULL, exit_with_head_fn,
				 UNMAPPED_SENTINEL));
	TEST_SUCC(pthread_join(unmapped_th, NULL));
}
END_TEST()

struct robust_entry_pair {
	struct robust_list list;
	uint32_t futex_word;
};

#define ROBUST_ENTRY_PAIR_FUTEX_OFFSET                          \
	((long)offsetof(struct robust_entry_pair, futex_word) - \
	 (long)offsetof(struct robust_entry_pair, list))

struct waiter_sync {
	pid_t tid;
	int entering;
	int done;
	long ret;
	int err;
};

static int monotonic_deadline_reached(const struct timespec *deadline)
{
	struct timespec now;

	if (clock_gettime(CLOCK_MONOTONIC, &now) != 0)
		return 1;
	return now.tv_sec > deadline->tv_sec ||
	       (now.tv_sec == deadline->tv_sec &&
		now.tv_nsec >= deadline->tv_nsec);
}

static char read_thread_stat_state(pid_t tid)
{
	char path[64];
	char buf[512];

	snprintf(path, sizeof(path), "/proc/self/task/%d/stat", (int)tid);
	int fd = open(path, O_RDONLY);
	if (fd < 0)
		return '\0';

	ssize_t n = read(fd, buf, sizeof(buf) - 1);
	close(fd);
	if (n <= 0)
		return '\0';
	buf[n] = '\0';

	char *rparen = strrchr(buf, ')');
	if (!rparen || rparen[1] != ' ' || rparen[2] == '\0')
		return '\0';
	return rparen[2];
}

// Waits until a waiter thread has entered `FUTEX_WAIT` and reached
// interruptible sleep in the kernel. Waiting for `entering` first ensures
// the waiter has resumed after any barrier before polling `/proc/self/task`
// for state `'S'`.
static int wait_until_waiter_sleeping(const struct waiter_sync *waiter)
{
	struct timespec deadline;

	if (clock_gettime(CLOCK_MONOTONIC, &deadline) != 0)
		return 0;
	deadline.tv_sec += 5;

	while (!__atomic_load_n(&waiter->entering, __ATOMIC_ACQUIRE)) {
		if (__atomic_load_n(&waiter->done, __ATOMIC_ACQUIRE) ||
		    monotonic_deadline_reached(&deadline))
			return 0;
		usleep(1000);
	}

	pid_t tid = __atomic_load_n(&waiter->tid, __ATOMIC_ACQUIRE);
	while (!__atomic_load_n(&waiter->done, __ATOMIC_ACQUIRE)) {
		if (read_thread_stat_state(tid) == 'S')
			return 1;
		if (monotonic_deadline_reached(&deadline))
			return 0;
		usleep(1000);
	}

	return 0;
}

static void run_futex_waiter(struct waiter_sync *waiter, uint32_t *futex_word,
			     uint32_t expected)
{
	struct timespec ts = { .tv_sec = 5, .tv_nsec = 0 };
	pid_t tid = raw_gettid();

	errno = 0;
	__atomic_store_n(&waiter->tid, tid, __ATOMIC_RELAXED);
	__atomic_store_n(&waiter->entering, 1, __ATOMIC_RELEASE);

	waiter->ret = sys_futex(futex_word, FUTEX_WAIT, expected, &ts);
	waiter->err = errno;
	__atomic_store_n(&waiter->done, 1, __ATOMIC_RELEASE);
}

struct live_mutation_ctx {
	pthread_barrier_t ready;
	struct robust_list_head head;
	struct robust_entry_pair list_entry;
	struct robust_entry_pair pi_entry;
	struct robust_entry_pair pending_entry;
	uint32_t expected_list_val;
	uint32_t expected_pending_val;
	struct waiter_sync list_waiter;
	struct waiter_sync pending_waiter;
	int waiters_ready;
	int list_waiter_ok;
	int pending_waiter_ok;
};

static void *live_mutation_owner(void *arg)
{
	struct live_mutation_ctx *ctx = arg;
	uint32_t tid = (uint32_t)raw_gettid();

	// Register an empty robust list head first, then populate it in user
	// space afterwards to verify the kernel reads live user memory on exit.
	init_empty_head(&ctx->head);
	ctx->head.futex_offset = ROBUST_ENTRY_PAIR_FUTEX_OFFSET;

	CHECK_WITH(sys_set_robust_list(&ctx->head, sizeof(ctx->head)),
		   _ret == 0);

	uint32_t list_val = tid | FUTEX_WAITERS;
	uint32_t pending_val = tid | FUTEX_WAITERS;
	__atomic_store_n(&ctx->list_entry.futex_word, list_val,
			 __ATOMIC_RELEASE);
	__atomic_store_n(&ctx->pi_entry.futex_word, tid, __ATOMIC_RELEASE);
	__atomic_store_n(&ctx->pending_entry.futex_word, pending_val,
			 __ATOMIC_RELEASE);
	ctx->expected_list_val = list_val;
	ctx->expected_pending_val = pending_val;

	// Link list_entry -> (pi_entry | 1) -> head.list and set
	// list_op_pending to verify PI modifier bit masking and end detection.
	ctx->pi_entry.list.next = &ctx->head.list;
	ctx->list_entry.list.next =
		(struct robust_list *)((uintptr_t)&ctx->pi_entry.list |
				       ROBUST_LIST_PI_BIT);
	ctx->head.list.next = &ctx->list_entry.list;
	ctx->head.list_op_pending = &ctx->pending_entry.list;

	pthread_barrier_wait(&ctx->ready);

	ctx->waiters_ready = wait_until_waiter_sleeping(&ctx->list_waiter) &&
			     wait_until_waiter_sleeping(&ctx->pending_waiter);
	return NULL;
}

static int wait_for_owner_death(struct waiter_sync *waiter,
				uint32_t *futex_word, uint32_t expected)
{
	run_futex_waiter(waiter, futex_word, expected);
	if (waiter->ret != 0)
		return 0;

	uint32_t val = __atomic_load_n(futex_word, __ATOMIC_ACQUIRE);
	return (val & FUTEX_OWNER_DIED) != 0 && (val & FUTEX_TID_MASK) == 0;
}

static void *list_waiter_fn(void *arg)
{
	struct live_mutation_ctx *ctx = arg;
	pthread_barrier_wait(&ctx->ready);
	ctx->list_waiter_ok = wait_for_owner_death(&ctx->list_waiter,
						   &ctx->list_entry.futex_word,
						   ctx->expected_list_val);
	return NULL;
}

static void *pending_waiter_fn(void *arg)
{
	struct live_mutation_ctx *ctx = arg;
	pthread_barrier_wait(&ctx->ready);
	ctx->pending_waiter_ok = wait_for_owner_death(
		&ctx->pending_waiter, &ctx->pending_entry.futex_word,
		ctx->expected_pending_val);
	return NULL;
}

FN_TEST(live_mutation_exit_wakeup)
{
	struct live_mutation_ctx ctx = { 0 };
	TEST_SUCC(pthread_barrier_init(&ctx.ready, NULL, 3));

	pthread_t owner, list_waiter, pending_waiter;
	TEST_SUCC(pthread_create(&owner, NULL, live_mutation_owner, &ctx));
	TEST_SUCC(pthread_create(&list_waiter, NULL, list_waiter_fn, &ctx));
	TEST_SUCC(
		pthread_create(&pending_waiter, NULL, pending_waiter_fn, &ctx));

	TEST_SUCC(pthread_join(owner, NULL));
	TEST_RES(ctx.waiters_ready, _ret == 1);

	// Robust list cleanup completes before `clear_child_tid` is cleared
	// and woken, so `pi_entry` must already be marked `FUTEX_OWNER_DIED`
	// as soon as `pthread_join` returns.
	uint32_t pi_val =
		__atomic_load_n(&ctx.pi_entry.futex_word, __ATOMIC_ACQUIRE);
	TEST_RES(pi_val, (_ret & FUTEX_OWNER_DIED) != 0 &&
				 (_ret & FUTEX_TID_MASK) == 0);

	TEST_SUCC(pthread_join(list_waiter, NULL));
	TEST_SUCC(pthread_join(pending_waiter, NULL));

	TEST_RES(ctx.list_waiter_ok, _ret == 1);
	TEST_RES(ctx.pending_waiter_ok, _ret == 1);

	TEST_SUCC(pthread_barrier_destroy(&ctx.ready));
}
END_TEST()

struct unowned_pending_ctx {
	pthread_barrier_t ready;
	uint32_t initial_val;
	struct robust_list_head head;
	struct robust_entry_pair pending_entry;
	struct waiter_sync waiter;
	int waiter_was_sleeping;
};

static void *unowned_pending_owner(void *arg)
{
	struct unowned_pending_ctx *ctx = arg;

	init_empty_head(&ctx->head);
	ctx->head.futex_offset = ROBUST_ENTRY_PAIR_FUTEX_OFFSET;

	CHECK_WITH(sys_set_robust_list(&ctx->head, sizeof(ctx->head)),
		   _ret == 0);

	// Leave the pending futex word unowned (0 or FUTEX_WAITERS) to
	// simulate a thread dying after unlocking while `list_op_pending` is
	// still set and before waking a blocked waiter.
	__atomic_store_n(&ctx->pending_entry.futex_word, ctx->initial_val,
			 __ATOMIC_RELEASE);
	ctx->head.list_op_pending = &ctx->pending_entry.list;

	pthread_barrier_wait(&ctx->ready);

	ctx->waiter_was_sleeping = wait_until_waiter_sleeping(&ctx->waiter);
	return NULL;
}

static void *unowned_pending_waiter(void *arg)
{
	struct unowned_pending_ctx *ctx = arg;

	pthread_barrier_wait(&ctx->ready);
	run_futex_waiter(&ctx->waiter, &ctx->pending_entry.futex_word,
			 ctx->initial_val);
	return NULL;
}

FN_TEST(unowned_pending_unlock_race)
{
	const uint32_t initial_vals[2] = { 0, FUTEX_WAITERS };

	for (size_t i = 0; i < 2; i++) {
		struct unowned_pending_ctx ctx = { 0 };
		ctx.initial_val = initial_vals[i];
		TEST_SUCC(pthread_barrier_init(&ctx.ready, NULL, 2));

		pthread_t owner, waiter;
		TEST_SUCC(pthread_create(&owner, NULL, unowned_pending_owner,
					 &ctx));
		TEST_SUCC(pthread_create(&waiter, NULL, unowned_pending_waiter,
					 &ctx));

		TEST_SUCC(pthread_join(owner, NULL));
		TEST_SUCC(pthread_join(waiter, NULL));

		TEST_RES(ctx.waiter_was_sleeping, _ret == 1);
		TEST_RES(ctx.waiter.ret, _ret == 0 && ctx.waiter.err == 0);

		// Exit cleanup must wake the waiter without setting
		// `FUTEX_OWNER_DIED`.
		uint32_t val = __atomic_load_n(&ctx.pending_entry.futex_word,
					       __ATOMIC_ACQUIRE);
		TEST_RES(val, _ret == initial_vals[i] &&
				      (_ret & FUTEX_OWNER_DIED) == 0);

		TEST_SUCC(pthread_barrier_destroy(&ctx.ready));
	}
}
END_TEST()

struct foreign_pending_ctx {
	pthread_barrier_t ready;
	uint32_t foreign_tid;
	struct robust_list_head head;
	struct robust_entry_pair pending_entry;
	struct waiter_sync waiter;
	int waiter_was_sleeping;
};

static void *foreign_pending_owner(void *arg)
{
	struct foreign_pending_ctx *ctx = arg;

	init_empty_head(&ctx->head);
	ctx->head.futex_offset = ROBUST_ENTRY_PAIR_FUTEX_OFFSET;

	CHECK_WITH(sys_set_robust_list(&ctx->head, sizeof(ctx->head)),
		   _ret == 0);

	// Point `list_op_pending` at a futex owned by another live thread with
	// `FUTEX_WAITERS` clear. Exit cleanup must leave both the futex word
	// and any blocked waiter untouched.
	__atomic_store_n(&ctx->pending_entry.futex_word, ctx->foreign_tid,
			 __ATOMIC_RELEASE);
	ctx->head.list_op_pending = &ctx->pending_entry.list;

	pthread_barrier_wait(&ctx->ready);

	ctx->waiter_was_sleeping = wait_until_waiter_sleeping(&ctx->waiter);
	return NULL;
}

static void *foreign_pending_waiter(void *arg)
{
	struct foreign_pending_ctx *ctx = arg;

	pthread_barrier_wait(&ctx->ready);
	run_futex_waiter(&ctx->waiter, &ctx->pending_entry.futex_word,
			 ctx->foreign_tid);
	return NULL;
}

FN_TEST(foreign_pending_does_not_wake)
{
	uint32_t foreign_tid = (uint32_t)raw_gettid();
	struct foreign_pending_ctx ctx = { 0 };
	ctx.foreign_tid = foreign_tid;
	TEST_SUCC(pthread_barrier_init(&ctx.ready, NULL, 2));

	pthread_t owner, waiter;
	TEST_SUCC(pthread_create(&owner, NULL, foreign_pending_owner, &ctx));
	TEST_SUCC(pthread_create(&waiter, NULL, foreign_pending_waiter, &ctx));

	TEST_SUCC(pthread_join(owner, NULL));
	TEST_RES(ctx.waiter_was_sleeping, _ret == 1);

	uint32_t val = __atomic_load_n(&ctx.pending_entry.futex_word,
				       __ATOMIC_ACQUIRE);
	TEST_RES(val, _ret == foreign_tid);

	// The waiter must remain queued on the foreign-owned futex until our
	// explicit wake dequeues it.
	long woken = TEST_RES(sys_futex(&ctx.pending_entry.futex_word,
					FUTEX_WAKE, 1, NULL),
			      _ret == 1);
	if (woken != 1)
		sys_futex(&ctx.pending_entry.futex_word, FUTEX_WAKE, INT_MAX,
			  NULL);

	TEST_SUCC(pthread_join(waiter, NULL));
	TEST_RES(ctx.waiter.ret, _ret == 0 && ctx.waiter.err == 0);

	TEST_SUCC(pthread_barrier_destroy(&ctx.ready));
}
END_TEST()

struct pending_dedup_ctx {
	pthread_barrier_t ready;
	uint32_t foreign_tid;
	uint32_t expected_both_val;
	struct robust_list_head head;
	struct robust_entry_pair both_entry;
	struct robust_entry_pair foreign_entry;
	struct robust_entry_pair tail_entry;
	struct waiter_sync waiters[2];
	int waiters_ready;
	int woken_count;
};

struct pending_dedup_waiter_arg {
	struct pending_dedup_ctx *ctx;
	int index;
};

static void *pending_dedup_owner(void *arg)
{
	struct pending_dedup_ctx *ctx = arg;
	uint32_t tid = (uint32_t)raw_gettid();

	init_empty_head(&ctx->head);
	ctx->head.futex_offset = ROBUST_ENTRY_PAIR_FUTEX_OFFSET;

	CHECK_WITH(sys_set_robust_list(&ctx->head, sizeof(ctx->head)),
		   _ret == 0);

	uint32_t both_val = tid | FUTEX_WAITERS;
	__atomic_store_n(&ctx->both_entry.futex_word, both_val,
			 __ATOMIC_RELEASE);
	__atomic_store_n(&ctx->foreign_entry.futex_word, ctx->foreign_tid,
			 __ATOMIC_RELEASE);
	__atomic_store_n(&ctx->tail_entry.futex_word, tid, __ATOMIC_RELEASE);
	ctx->expected_both_val = both_val;

	// Link both_entry -> foreign_entry -> tail_entry -> head.list, with
	// both_entry also referenced by list_op_pending.
	ctx->tail_entry.list.next = &ctx->head.list;
	ctx->foreign_entry.list.next = &ctx->tail_entry.list;
	ctx->both_entry.list.next = &ctx->foreign_entry.list;
	ctx->head.list.next = &ctx->both_entry.list;
	ctx->head.list_op_pending = &ctx->both_entry.list;

	pthread_barrier_wait(&ctx->ready);

	ctx->waiters_ready = wait_until_waiter_sleeping(&ctx->waiters[0]) &&
			     wait_until_waiter_sleeping(&ctx->waiters[1]);
	return NULL;
}

static void *pending_dedup_waiter(void *arg)
{
	struct pending_dedup_waiter_arg *warg = arg;
	struct pending_dedup_ctx *ctx = warg->ctx;

	pthread_barrier_wait(&ctx->ready);
	run_futex_waiter(&ctx->waiters[warg->index],
			 &ctx->both_entry.futex_word, ctx->expected_both_val);
	__atomic_add_fetch(&ctx->woken_count, 1, __ATOMIC_ACQ_REL);
	return NULL;
}

FN_TEST(pending_dedup_and_foreign_owner)
{
	uint32_t main_tid = (uint32_t)raw_gettid();
	struct pending_dedup_ctx ctx = { 0 };
	ctx.foreign_tid = main_tid;
	TEST_SUCC(pthread_barrier_init(&ctx.ready, NULL, 3));

	struct pending_dedup_waiter_arg args[2] = {
		{ &ctx, 0 },
		{ &ctx, 1 },
	};
	pthread_t owner, waiter_threads[2];
	TEST_SUCC(pthread_create(&owner, NULL, pending_dedup_owner, &ctx));
	TEST_SUCC(pthread_create(&waiter_threads[0], NULL, pending_dedup_waiter,
				 &args[0]));
	TEST_SUCC(pthread_create(&waiter_threads[1], NULL, pending_dedup_waiter,
				 &args[1]));

	TEST_SUCC(pthread_join(owner, NULL));
	TEST_RES(ctx.waiters_ready, _ret == 1);

	uint32_t both_val =
		__atomic_load_n(&ctx.both_entry.futex_word, __ATOMIC_ACQUIRE);
	uint32_t foreign_val = __atomic_load_n(&ctx.foreign_entry.futex_word,
					       __ATOMIC_ACQUIRE);
	uint32_t tail_val =
		__atomic_load_n(&ctx.tail_entry.futex_word, __ATOMIC_ACQUIRE);

	TEST_RES(both_val, (_ret & FUTEX_OWNER_DIED) != 0 &&
				   (_ret & FUTEX_WAITERS) != 0 &&
				   (_ret & FUTEX_TID_MASK) == 0);
	TEST_RES(foreign_val, _ret == main_tid);
	TEST_RES(tail_val, (_ret & FUTEX_OWNER_DIED) != 0 &&
				   (_ret & FUTEX_TID_MASK) == 0);

	// Deduplicated cleanup must wake exactly one of the two blocked
	// waiters, leaving the second waiter queued until explicitly woken.
	struct timespec deadline;
	TEST_SUCC(clock_gettime(CLOCK_MONOTONIC, &deadline));
	deadline.tv_sec += 2;
	int woken_after_exit = 0;
	while ((woken_after_exit = __atomic_load_n(&ctx.woken_count,
						   __ATOMIC_ACQUIRE)) < 1 &&
	       !monotonic_deadline_reached(&deadline)) {
		usleep(1000);
	}
	TEST_RES(woken_after_exit, _ret == 1);

	long woken = TEST_RES(sys_futex(&ctx.both_entry.futex_word, FUTEX_WAKE,
					1, NULL),
			      _ret == 1);
	if (woken != 1)
		sys_futex(&ctx.both_entry.futex_word, FUTEX_WAKE, INT_MAX,
			  NULL);

	TEST_SUCC(pthread_join(waiter_threads[0], NULL));
	TEST_SUCC(pthread_join(waiter_threads[1], NULL));

	TEST_RES(__atomic_load_n(&ctx.woken_count, __ATOMIC_ACQUIRE),
		 _ret == 2);
	TEST_RES(ctx.waiters[0].ret, _ret == 0 && ctx.waiters[0].err == 0);
	TEST_RES(ctx.waiters[1].ret, _ret == 0 && ctx.waiters[1].err == 0);

	TEST_SUCC(pthread_barrier_destroy(&ctx.ready));
}
END_TEST()

struct shared_exec_robust {
	struct robust_list_head head;
	struct robust_entry_pair tid_entry;
	struct robust_entry_pair pid_entry;
};

enum exec_robust_entries {
	EXEC_TID_ONLY,
	EXEC_TID_AND_PID,
};

static void exec_with_robust_futex(struct shared_exec_robust *shared,
				   enum exec_robust_entries entries)
{
	uint32_t tid = (uint32_t)raw_gettid();
	uint32_t pid = (uint32_t)getpid();

	shared->head.list.next = &shared->tid_entry.list;
	shared->head.futex_offset = ROBUST_ENTRY_PAIR_FUTEX_OFFSET;
	shared->head.list_op_pending = NULL;

	__atomic_store_n(&shared->tid_entry.futex_word, tid, __ATOMIC_RELEASE);
	if (entries == EXEC_TID_AND_PID) {
		__atomic_store_n(&shared->pid_entry.futex_word, pid,
				 __ATOMIC_RELEASE);
		shared->tid_entry.list.next = &shared->pid_entry.list;
		shared->pid_entry.list.next = &shared->head.list;
	} else {
		shared->tid_entry.list.next = &shared->head.list;
	}

	CHECK_WITH(sys_set_robust_list(&shared->head, sizeof(shared->head)),
		   _ret == 0);

	char env_buf[64];
	snprintf(env_buf, sizeof(env_buf), EXEC_CHILD_ENV "=%lx",
		 (unsigned long)(uintptr_t)&shared->head);
	char *const argv[] = { "robust_list", NULL };
	char *const envp[] = { env_buf, NULL };
	CHECK(execve("/proc/self/exe", argv, envp));
}

static void *exec_from_non_main_thread(void *arg)
{
	struct shared_exec_robust *shared = arg;

	CHECK_WITH(raw_gettid(), _ret != getpid());
	exec_with_robust_futex(shared, EXEC_TID_AND_PID);
	return NULL;
}

FN_TEST(execve_wakes_robust_list)
{
	struct shared_exec_robust *shared =
		TEST_RES(mmap(NULL, sizeof(*shared), PROT_READ | PROT_WRITE,
			      MAP_SHARED | MAP_ANONYMOUS, -1, 0),
			 _ret != MAP_FAILED);

	// Sub-case 1: main thread calls execve with an owned robust futex.
	memset(shared, 0, sizeof(*shared));
	pid_t child = TEST_SUCC(fork());
	if (child == 0)
		exec_with_robust_futex(shared, EXEC_TID_ONLY);

	int status = 0;
	TEST_RES(waitpid(child, &status, 0),
		 _ret == child && WIFEXITED(status) &&
			 WEXITSTATUS(status) == EXIT_SUCCESS);

	uint32_t tid_val = __atomic_load_n(&shared->tid_entry.futex_word,
					   __ATOMIC_ACQUIRE);
	TEST_RES(tid_val, (_ret & FUTEX_OWNER_DIED) != 0 &&
				  (_ret & FUTEX_TID_MASK) == 0);

	// Sub-case 2: non-main thread calls execve with both a TID-owned and
	// a PID-owned entry on its robust list.
	memset(shared, 0, sizeof(*shared));
	child = TEST_SUCC(fork());
	if (child == 0) {
		pthread_t th;
		CHECK_WITH(pthread_create(&th, NULL, exec_from_non_main_thread,
					  shared),
			   _ret == 0);
		pthread_join(th, NULL);
		_exit(EXIT_FAILURE);
	}

	status = 0;
	TEST_RES(waitpid(child, &status, 0),
		 _ret == child && WIFEXITED(status) &&
			 WEXITSTATUS(status) == EXIT_SUCCESS);

	tid_val = __atomic_load_n(&shared->tid_entry.futex_word,
				  __ATOMIC_ACQUIRE);
	uint32_t pid_val = __atomic_load_n(&shared->pid_entry.futex_word,
					   __ATOMIC_ACQUIRE);
	// A non-main thread calling execve assumes the process PID before
	// its robust list is walked, so only the PID-owned entry is marked
	// dead while the old-TID entry remains untouched.
	TEST_RES(tid_val, (_ret & FUTEX_OWNER_DIED) == 0 &&
				  (_ret & FUTEX_TID_MASK) != 0);
	TEST_RES(pid_val, (_ret & FUTEX_OWNER_DIED) != 0 &&
				  (_ret & FUTEX_TID_MASK) == 0);

	TEST_SUCC(munmap(shared, sizeof(*shared)));
}
END_TEST()

FN_TEST(set_and_get_basic)
{
	struct robust_list_head *orig_head = NULL;
	size_t orig_len = 0;
	TEST_RES(sys_get_robust_list(0, &orig_head, &orig_len),
		 _ret == 0 && orig_len == sizeof(*orig_head));

	struct robust_list_head head;
	init_empty_head(&head);

	struct robust_list_head *out_head = UNMAPPED_SENTINEL;
	size_t out_len = 0;

	// Storing NULL must succeed and be readable back.
	TEST_RES(sys_set_robust_list(NULL, sizeof(head)), _ret == 0);
	TEST_RES(sys_get_robust_list(0, &out_head, &out_len),
		 _ret == 0 && out_head == NULL && out_len == sizeof(head));

	// Round-trip via pid=0 and pid=gettid().
	TEST_RES(sys_set_robust_list(&head, sizeof(head)), _ret == 0);
	out_head = NULL;
	out_len = 0;
	TEST_RES(sys_get_robust_list(0, &out_head, &out_len),
		 _ret == 0 && out_head == &head && out_len == sizeof(head));

	out_head = NULL;
	out_len = 0;
	TEST_RES(sys_get_robust_list(raw_gettid(), &out_head, &out_len),
		 _ret == 0 && out_head == &head && out_len == sizeof(head));

	// Unmapped pointer is accepted without dereferencing and returned
	// verbatim.
	TEST_RES(sys_set_robust_list(UNMAPPED_SENTINEL, sizeof(head)),
		 _ret == 0);
	out_head = NULL;
	out_len = 0;
	TEST_RES(sys_get_robust_list(0, &out_head, &out_len),
		 _ret == 0 && out_head == UNMAPPED_SENTINEL &&
			 out_len == sizeof(head));

	// Upper 32 bits of the pid register are ignored (32-bit int
	// truncation).
	out_head = NULL;
	out_len = 0;
	TEST_RES(syscall(SYS_get_robust_list, (unsigned long)0x100000000ULL,
			 &out_head, &out_len),
		 _ret == 0 && out_head == UNMAPPED_SENTINEL &&
			 out_len == sizeof(head));

	// Invalid lengths fail with EINVAL and do not alter the stored pointer.
	TEST_ERRNO(sys_set_robust_list(&head, 0), EINVAL);
	TEST_ERRNO(sys_set_robust_list(&head, sizeof(head) - 1), EINVAL);
	TEST_ERRNO(sys_set_robust_list(&head, sizeof(head) + 1), EINVAL);
	TEST_ERRNO(sys_set_robust_list(&head, (size_t)-1), EINVAL);

	out_head = NULL;
	out_len = 0;
	TEST_RES(sys_get_robust_list(0, &out_head, &out_len),
		 _ret == 0 && out_head == UNMAPPED_SENTINEL &&
			 out_len == sizeof(head));

	TEST_RES(sys_set_robust_list(orig_head, sizeof(*orig_head)), _ret == 0);
}
END_TEST()

struct sibling_thread_ctx {
	pthread_barrier_t ready;
	pthread_barrier_t done;
	pid_t main_tid;
	struct robust_list_head *main_head;
	pid_t worker_tid;
	struct robust_list_head worker_head;
	int worker_ok;
};

static void *sibling_thread_fn(void *arg)
{
	struct sibling_thread_ctx *ctx = arg;
	struct robust_list_head *orig_head = NULL;
	size_t orig_len = 0;

	init_empty_head(&ctx->worker_head);
	ctx->worker_tid = raw_gettid();

	CHECK_WITH(sys_get_robust_list(0, &orig_head, &orig_len),
		   _ret == 0 && orig_len == sizeof(*orig_head));
	CHECK_WITH(sys_set_robust_list(&ctx->worker_head,
				       sizeof(ctx->worker_head)),
		   _ret == 0);

	pthread_barrier_wait(&ctx->ready);

	struct robust_list_head *seen = NULL;
	size_t len = 0;
	if (sys_get_robust_list(ctx->main_tid, &seen, &len) == 0 &&
	    seen == ctx->main_head && len == sizeof(*seen))
		ctx->worker_ok = 1;

	pthread_barrier_wait(&ctx->done);

	CHECK_WITH(sys_set_robust_list(orig_head, sizeof(*orig_head)),
		   _ret == 0);
	return NULL;
}

// Polls `get_robust_list` until an exiting non-main thread's TID is unhashed.
// `pthread_join` returns as soon as `clear_child_tid` is woken, before TID
// removal completes on both Linux and Asterinas. Any transient success must
// already observe a cleared NULL head because robust list cleanup runs first.
static long wait_for_thread_esrch(pid_t tid, struct robust_list_head **head_ptr,
				  size_t *len_ptr, int *cleared_ok)
{
	long ret = 0;

	*cleared_ok = 1;
	for (int i = 0; i < 1000; i++) {
		*head_ptr = UNMAPPED_SENTINEL;
		*len_ptr = 0;
		errno = 0;
		ret = sys_get_robust_list(tid, head_ptr, len_ptr);
		if (ret != 0)
			return ret;
		if (*head_ptr != NULL || *len_ptr != sizeof(**head_ptr))
			*cleared_ok = 0;
		usleep(1000);
	}

	errno = 0;
	return ret;
}

FN_TEST(pthread_isolation_and_cross_thread_read)
{
	struct robust_list_head *orig_head = NULL;
	size_t orig_len = 0;
	TEST_RES(sys_get_robust_list(0, &orig_head, &orig_len),
		 _ret == 0 && orig_len == sizeof(*orig_head));

	struct robust_list_head main_head;
	init_empty_head(&main_head);
	TEST_RES(sys_set_robust_list(&main_head, sizeof(main_head)), _ret == 0);

	struct sibling_thread_ctx ctx = { 0 };
	ctx.main_tid = raw_gettid();
	ctx.main_head = &main_head;
	TEST_SUCC(pthread_barrier_init(&ctx.ready, NULL, 2));
	TEST_SUCC(pthread_barrier_init(&ctx.done, NULL, 2));

	pthread_t th;
	TEST_SUCC(pthread_create(&th, NULL, sibling_thread_fn, &ctx));
	TEST_SUCC(pthread_barrier_wait(&ctx.ready));

	struct robust_list_head *out_head = NULL;
	size_t out_len = 0;
	TEST_RES(sys_get_robust_list(ctx.worker_tid, &out_head, &out_len),
		 _ret == 0 && out_head == &ctx.worker_head &&
			 out_len == sizeof(ctx.worker_head));

	TEST_SUCC(pthread_barrier_wait(&ctx.done));
	TEST_SUCC(pthread_join(th, NULL));
	TEST_RES(ctx.worker_ok, _ret == 1);

	// After a non-main thread exits, poll until its TID is removed and
	// yields ESRCH, verifying that any transient read already sees NULL.
	int cleared_ok = 1;
	TEST_ERRNO(wait_for_thread_esrch(ctx.worker_tid, &out_head, &out_len,
					 &cleared_ok),
		   ESRCH);
	TEST_RES(cleared_ok, _ret == 1);

	TEST_SUCC(pthread_barrier_destroy(&ctx.ready));
	TEST_SUCC(pthread_barrier_destroy(&ctx.done));
	TEST_RES(sys_set_robust_list(orig_head, sizeof(*orig_head)), _ret == 0);
}
END_TEST()

FN_TEST(fork_isolation_and_cross_process_read)
{
	struct robust_list_head *orig_head = NULL;
	size_t orig_len = 0;
	TEST_RES(sys_get_robust_list(0, &orig_head, &orig_len),
		 _ret == 0 && orig_len == sizeof(*orig_head));

	struct robust_list_head parent_head;
	init_empty_head(&parent_head);
	TEST_RES(sys_set_robust_list(&parent_head, sizeof(parent_head)),
		 _ret == 0);

	// Use raw clone(SIGCHLD) so libc's fork wrapper does not register a new
	// robust list before we inspect the kernel's post-fork state.
	pid_t raw_child = TEST_SUCC(syscall(SYS_clone, SIGCHLD, 0, 0, 0, 0));
	if (raw_child == 0) {
		struct robust_list_head *h = UNMAPPED_SENTINEL;
		size_t l = 0;
		if (sys_get_robust_list(0, &h, &l) != 0 || h != NULL ||
		    l != sizeof(*h))
			_exit(1);
		_exit(0);
	}
	int status = 0;
	TEST_RES(waitpid(raw_child, &status, 0),
		 _ret == raw_child && WIFEXITED(status) &&
			 WEXITSTATUS(status) == 0);

	// Verify bidirectional same-UID cross-process reads.
	int p2c[2], c2p[2];
	TEST_SUCC(pipe(p2c));
	TEST_SUCC(pipe(c2p));

	pid_t parent_pid = getpid();
	pid_t child = TEST_SUCC(fork());
	if (child == 0) {
		close(p2c[1]);
		close(c2p[0]);

		struct robust_list_head child_head;
		init_empty_head(&child_head);
		CHECK_WITH(sys_set_robust_list(&child_head, sizeof(child_head)),
			   _ret == 0);

		struct robust_list_head *seen = NULL;
		size_t len = 0;
		CHECK_WITH(sys_get_robust_list(parent_pid, &seen, &len),
			   _ret == 0 && seen == &parent_head &&
				   len == sizeof(parent_head));

		uintptr_t addr = (uintptr_t)&child_head;
		CHECK_WITH(write(c2p[1], &addr, sizeof(addr)),
			   _ret == (ssize_t)sizeof(addr));

		char go = 0;
		CHECK_WITH(read(p2c[0], &go, 1), _ret == 1);
		_exit(0);
	}

	TEST_SUCC(close(p2c[0]));
	TEST_SUCC(close(c2p[1]));

	uintptr_t child_addr = 0;
	TEST_RES(read(c2p[0], &child_addr, sizeof(child_addr)),
		 _ret == (ssize_t)sizeof(child_addr));

	struct robust_list_head *out_head = NULL;
	size_t out_len = 0;
	TEST_RES(sys_get_robust_list(child, &out_head, &out_len),
		 _ret == 0 && (uintptr_t)out_head == child_addr &&
			 out_len == sizeof(*out_head));

	char go = 1;
	TEST_RES(write(p2c[1], &go, 1), _ret == 1);
	TEST_SUCC(close(p2c[1]));
	TEST_SUCC(close(c2p[0]));

	TEST_RES(waitpid(child, &status, 0), _ret == child &&
						     WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);

	TEST_RES(sys_set_robust_list(orig_head, sizeof(*orig_head)), _ret == 0);
}
END_TEST()

FN_TEST(permission_checks)
{
	SKIP_TEST_IF(geteuid() != 0);

	int p2c[2], c2p[2];
	TEST_SUCC(pipe(p2c));
	TEST_SUCC(pipe(c2p));

	pid_t child = TEST_SUCC(fork());
	if (child == 0) {
		close(p2c[1]);
		close(c2p[0]);

		struct robust_list_head child_head;
		init_empty_head(&child_head);
		CHECK_WITH(sys_set_robust_list(&child_head, sizeof(child_head)),
			   _ret == 0);

		CHECK(setgid(1000));
		CHECK(setuid(1000));

		// Unprivileged thread cannot read init's robust list.
		struct robust_list_head *h = NULL;
		size_t l = 0;
		if (sys_get_robust_list(1, &h, &l) != -1 || errno != EPERM)
			_exit(1);

		// EPERM must precede EFAULT on invalid output pointers.
		if (sys_get_robust_list(1, NULL, NULL) != -1 || errno != EPERM)
			_exit(2);

		uintptr_t addr = (uintptr_t)&child_head;
		CHECK_WITH(write(c2p[1], &addr, sizeof(addr)),
			   _ret == (ssize_t)sizeof(addr));

		char go = 0;
		CHECK_WITH(read(p2c[0], &go, 1), _ret == 1);
		_exit(0);
	}

	TEST_SUCC(close(p2c[0]));
	TEST_SUCC(close(c2p[1]));

	uintptr_t child_addr = 0;
	TEST_RES(read(c2p[0], &child_addr, sizeof(child_addr)),
		 _ret == (ssize_t)sizeof(child_addr));

	// Root (with CAP_SYS_PTRACE) can inspect an unprivileged child's list.
	struct robust_list_head *out_head = NULL;
	size_t out_len = 0;
	TEST_RES(sys_get_robust_list(child, &out_head, &out_len),
		 _ret == 0 && (uintptr_t)out_head == child_addr &&
			 out_len == sizeof(*out_head));

	char go = 1;
	TEST_RES(write(p2c[1], &go, 1), _ret == 1);
	TEST_SUCC(close(p2c[1]));
	TEST_SUCC(close(c2p[0]));

	int status = 0;
	TEST_RES(waitpid(child, &status, 0), _ret == child &&
						     WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);
}
END_TEST()

static void set_caps_lo(uint32_t effective, uint32_t permitted)
{
	struct __user_cap_data_struct cap_data[2] = { 0 };

	cap_data[0].effective = effective;
	cap_data[0].permitted = permitted;
	write_cap_data(cap_data);
}

static int check_cap_reader(pid_t target, uintptr_t target_addr,
			    uint32_t effective, uint32_t permitted,
			    int expect_ok)
{
	pid_t caller = CHECK(fork());
	if (caller == 0) {
		struct robust_list_head *h = UNMAPPED_SENTINEL;
		size_t l = 0;

		set_caps_lo(effective, permitted);

		if (expect_ok) {
			if (sys_get_robust_list(target, &h, &l) != 0)
				_exit(1);
			if ((uintptr_t)h != target_addr || l != sizeof(*h))
				_exit(2);
		} else {
			if (sys_get_robust_list(target, &h, &l) != -1 ||
			    errno != EPERM)
				_exit(3);
			// EPERM must precede EFAULT on invalid output pointers.
			if (sys_get_robust_list(target, NULL, NULL) != -1 ||
			    errno != EPERM)
				_exit(4);
		}
		_exit(0);
	}

	int status = 0;
	CHECK_WITH(waitpid(caller, &status, 0), _ret == caller);
	return WIFEXITED(status) && WEXITSTATUS(status) == 0;
}

FN_TEST(permission_checks_same_uid_capabilities)
{
	SKIP_TEST_IF(geteuid() != 0);

	const uint32_t net_admin = 1U << CAP_NET_ADMIN;
	const uint32_t sys_ptrace = 1U << CAP_SYS_PTRACE;
	const uint32_t required = net_admin | sys_ptrace;
	struct __user_cap_data_struct cur_caps[2] = { 0 };

	read_cap_data(cur_caps);
	SKIP_TEST_IF((cur_caps[0].effective & required) != required ||
		     (cur_caps[0].permitted & required) != required);

	int ready_pipe[2], done_pipe[2];
	TEST_SUCC(pipe(ready_pipe));
	TEST_SUCC(pipe(done_pipe));

	pid_t target = TEST_SUCC(fork());
	if (target == 0) {
		close(ready_pipe[0]);
		close(done_pipe[1]);

		struct robust_list_head target_head;
		init_empty_head(&target_head);
		CHECK_WITH(sys_set_robust_list(&target_head,
					       sizeof(target_head)),
			   _ret == 0);

		// Retain only CAP_NET_ADMIN while keeping the same UID/GID.
		// Explicitly ensure dumpable=1 so this test isolates capability
		// containment from process dumpability.
		set_caps_lo(net_admin, net_admin);
		CHECK(prctl(PR_SET_DUMPABLE, 1));

		uintptr_t addr = (uintptr_t)&target_head;
		CHECK_WITH(write(ready_pipe[1], &addr, sizeof(addr)),
			   _ret == (ssize_t)sizeof(addr));
		close(ready_pipe[1]);

		char go = 0;
		CHECK_WITH(read(done_pipe[0], &go, 1), _ret == 1);
		close(done_pipe[0]);
		_exit(0);
	}

	TEST_SUCC(close(ready_pipe[1]));
	TEST_SUCC(close(done_pipe[0]));

	uintptr_t target_addr = 0;
	TEST_RES(read(ready_pipe[0], &target_addr, sizeof(target_addr)),
		 _ret == (ssize_t)sizeof(target_addr));
	TEST_SUCC(close(ready_pipe[0]));

	// Same-UID caller with dropped capabilities is denied with EPERM.
	TEST_RES(check_cap_reader(target, target_addr, 0, 0, 0), _ret == 1);

	// Same-UID caller whose permitted set covers target's permitted set is
	// allowed under PTRACE_MODE_READ_REALCREDS without CAP_SYS_PTRACE or
	// effective capabilities.
	TEST_RES(check_cap_reader(target, target_addr, 0, net_admin, 1),
		 _ret == 1);

	// Effective CAP_SYS_PTRACE overrides missing CAP_NET_ADMIN.
	TEST_RES(check_cap_reader(target, target_addr, sys_ptrace, sys_ptrace,
				  1),
		 _ret == 1);

	// Permitted-only CAP_SYS_PTRACE without CAP_NET_ADMIN is denied.
	TEST_RES(check_cap_reader(target, target_addr, 0, sys_ptrace, 0),
		 _ret == 1);

	char go = 1;
	TEST_RES(write(done_pipe[1], &go, 1), _ret == 1);
	TEST_SUCC(close(done_pipe[1]));

	int status = 0;
	TEST_RES(waitpid(target, &status, 0), _ret == target &&
						      WIFEXITED(status) &&
						      WEXITSTATUS(status) == 0);
}
END_TEST()

struct non_dumpable_peer_ctx {
	pthread_barrier_t ready;
	pthread_barrier_t done;
	pid_t main_tid;
	struct robust_list_head *main_head;
	int peer_ok;
};

static void *non_dumpable_peer_fn(void *arg)
{
	struct non_dumpable_peer_ctx *ctx = arg;
	struct robust_list_head *seen = NULL;
	size_t len = 0;

	pthread_barrier_wait(&ctx->ready);
	// Same-process peer thread and pid == 0 must succeed even while the
	// process is non-dumpable and lacks CAP_SYS_PTRACE.
	if (prctl(PR_GET_DUMPABLE) == 0 &&
	    sys_get_robust_list(0, &seen, &len) == 0 && len == sizeof(*seen) &&
	    sys_get_robust_list(ctx->main_tid, &seen, &len) == 0 &&
	    seen == ctx->main_head && len == sizeof(*seen))
		ctx->peer_ok = 1;
	pthread_barrier_wait(&ctx->done);
	return NULL;
}

FN_TEST(permission_checks_non_dumpable)
{
	SKIP_TEST_IF(geteuid() != 0);

	const uint32_t net_admin = 1U << CAP_NET_ADMIN;
	const uint32_t extra_cap = 1U << CAP_NET_RAW;
	const uint32_t sys_ptrace = 1U << CAP_SYS_PTRACE;
	const uint32_t required = net_admin | extra_cap | sys_ptrace;
	struct __user_cap_data_struct cur_caps[2] = { 0 };

	read_cap_data(cur_caps);
	SKIP_TEST_IF((cur_caps[0].effective & required) != required ||
		     (cur_caps[0].permitted & required) != required);

	int t2p[2], p2t[2];
	TEST_SUCC(pipe(t2p));
	TEST_SUCC(pipe(p2t));

	pid_t target = TEST_SUCC(fork());
	if (target == 0) {
		close(t2p[0]);
		close(p2t[1]);

		struct robust_list_head target_head;
		init_empty_head(&target_head);
		CHECK_WITH(sys_set_robust_list(&target_head,
					       sizeof(target_head)),
			   _ret == 0);

		// Dropping capabilities via capset must keep dumpable == 1.
		set_caps_lo(net_admin, net_admin);
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 1);

		// Invalid dumpable value fails with EINVAL and preserves state.
		CHECK_WITH(prctl(PR_SET_DUMPABLE, 2UL),
			   _ret == -1 && errno == EINVAL);
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 1);

		// Mark process non-dumpable.
		CHECK(prctl(PR_SET_DUMPABLE, 0UL));
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 0);

		// Self-access via pid == 0 and a sibling thread in the same
		// process must continue to succeed while non-dumpable.
		struct robust_list_head *self_head = NULL;
		size_t self_len = 0;
		CHECK_WITH(sys_get_robust_list(0, &self_head, &self_len),
			   _ret == 0 && self_head == &target_head &&
				   self_len == sizeof(target_head));

		struct non_dumpable_peer_ctx peer_ctx = { 0 };
		peer_ctx.main_tid = raw_gettid();
		peer_ctx.main_head = &target_head;
		CHECK_WITH(pthread_barrier_init(&peer_ctx.ready, NULL, 2),
			   _ret == 0);
		CHECK_WITH(pthread_barrier_init(&peer_ctx.done, NULL, 2),
			   _ret == 0);
		pthread_t peer;
		CHECK_WITH(pthread_create(&peer, NULL, non_dumpable_peer_fn,
					  &peer_ctx),
			   _ret == 0);
		pthread_barrier_wait(&peer_ctx.ready);
		pthread_barrier_wait(&peer_ctx.done);
		CHECK_WITH(pthread_join(peer, NULL), _ret == 0);
		CHECK_WITH(peer_ctx.peer_ok, _ret == 1);
		CHECK_WITH(pthread_barrier_destroy(&peer_ctx.ready), _ret == 0);
		CHECK_WITH(pthread_barrier_destroy(&peer_ctx.done), _ret == 0);

		uintptr_t addr = (uintptr_t)&target_head;
		CHECK_WITH(write(t2p[1], &addr, sizeof(addr)),
			   _ret == (ssize_t)sizeof(addr));

		// Wait until parent asks to restore dumpability.
		char cmd = 0;
		CHECK_WITH(read(p2t[0], &cmd, 1), _ret == 1 && cmd == 'R');

		CHECK(prctl(PR_SET_DUMPABLE, 1UL));
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 1);
		CHECK_WITH(write(t2p[1], "1", 1), _ret == 1);

		CHECK_WITH(read(p2t[0], &cmd, 1), _ret == 1 && cmd == 'Q');
		close(t2p[1]);
		close(p2t[0]);
		_exit(0);
	}

	TEST_SUCC(close(t2p[1]));
	TEST_SUCC(close(p2t[0]));

	uintptr_t target_addr = 0;
	TEST_RES(read(t2p[0], &target_addr, sizeof(target_addr)),
		 _ret == (ssize_t)sizeof(target_addr));

	// Non-dumpable target: same-UID caller with matching or superset caps
	// but without effective CAP_SYS_PTRACE gets EPERM (before EFAULT).
	TEST_RES(check_cap_reader(target, target_addr, net_admin, net_admin, 0),
		 _ret == 1);
	TEST_RES(check_cap_reader(target, target_addr, net_admin | extra_cap,
				  net_admin | extra_cap, 0),
		 _ret == 1);

	// Permitted-only CAP_SYS_PTRACE is insufficient for a non-dumpable
	// target.
	TEST_RES(check_cap_reader(target, target_addr, 0,
				  net_admin | sys_ptrace, 0),
		 _ret == 1);

	// Effective CAP_SYS_PTRACE still authorizes reading the non-dumpable
	// target's robust list.
	TEST_RES(check_cap_reader(target, target_addr, sys_ptrace, sys_ptrace,
				  1),
		 _ret == 1);

	// Ask target to restore PR_SET_DUMPABLE(1), then re-check same-UID
	// callers without CAP_SYS_PTRACE.
	TEST_RES(write(p2t[1], "R", 1), _ret == 1);
	char ack = 0;
	TEST_RES(read(t2p[0], &ack, 1), _ret == 1 && ack == '1');

	TEST_RES(check_cap_reader(target, target_addr, 0, net_admin, 1),
		 _ret == 1);
	TEST_RES(check_cap_reader(target, target_addr, net_admin | extra_cap,
				  net_admin | extra_cap, 1),
		 _ret == 1);

	TEST_RES(write(p2t[1], "Q", 1), _ret == 1);
	TEST_SUCC(close(p2t[1]));
	TEST_SUCC(close(t2p[0]));

	int status = 0;
	TEST_RES(waitpid(target, &status, 0), _ret == target &&
						      WIFEXITED(status) &&
						      WEXITSTATUS(status) == 0);
}
END_TEST()

FN_TEST(esrch_and_zombie_lifecycle)
{
	struct robust_list_head *out_head = UNMAPPED_SENTINEL;
	size_t out_len = 0;

	// Negative and unused PIDs return ESRCH (not EINVAL), before EFAULT.
	TEST_ERRNO(sys_get_robust_list(-1, &out_head, &out_len), ESRCH);
	TEST_ERRNO(sys_get_robust_list(INT_MIN, &out_head, &out_len), ESRCH);
	TEST_ERRNO(sys_get_robust_list(INT_MAX, &out_head, &out_len), ESRCH);
	TEST_ERRNO(sys_get_robust_list(-1, NULL, NULL), ESRCH);
	TEST_ERRNO(sys_get_robust_list(INT_MIN, NULL, NULL), ESRCH);
	TEST_ERRNO(sys_get_robust_list(INT_MAX, NULL, NULL), ESRCH);

	// A zombie main thread remains queryable with head=NULL until reaped.
	pid_t child = TEST_SUCC(fork());
	if (child == 0) {
		struct robust_list_head child_head;
		init_empty_head(&child_head);
		CHECK_WITH(sys_set_robust_list(&child_head, sizeof(child_head)),
			   _ret == 0);
		_exit(0);
	}

	siginfo_t info = { 0 };
	TEST_SUCC(waitid(P_PID, child, &info, WNOWAIT | WEXITED));

	out_head = UNMAPPED_SENTINEL;
	out_len = 0;
	TEST_RES(sys_get_robust_list(child, &out_head, &out_len),
		 _ret == 0 && out_head == NULL && out_len == sizeof(*out_head));

	int status = 0;
	TEST_RES(waitpid(child, &status, 0), _ret == child &&
						     WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);

	// Once reaped, the same PID returns ESRCH.
	TEST_ERRNO(sys_get_robust_list(child, &out_head, &out_len), ESRCH);

	SKIP_TEST_IF(geteuid() != 0);

	// An unreaped non-dumpable zombie has already dropped its address
	// space, so a same-UID caller without CAP_SYS_PTRACE is allowed to
	// read its cleared NULL robust list, while a different-UID caller is
	// still rejected with EPERM.
	int pid_pipe[2], ack_pipe[2];
	TEST_SUCC(pipe(pid_pipe));
	TEST_SUCC(pipe(ack_pipe));

	pid_t unpriv_parent = TEST_SUCC(fork());
	if (unpriv_parent == 0) {
		CHECK(close(pid_pipe[0]));
		CHECK(close(ack_pipe[1]));

		CHECK(setgid(TEST_GID));
		CHECK(setuid(TEST_UID));
		set_caps_lo(0, 0);
		CHECK(prctl(PR_SET_DUMPABLE, 1UL));

		int ready_pipe[2], quit_pipe[2];
		CHECK(pipe(ready_pipe));
		CHECK(pipe(quit_pipe));

		pid_t nondump_child = CHECK(fork());
		if (nondump_child == 0) {
			CHECK(close(pid_pipe[1]));
			CHECK(close(ack_pipe[0]));
			CHECK(close(ready_pipe[0]));
			CHECK(close(quit_pipe[1]));

			struct robust_list_head child_head;
			init_empty_head(&child_head);
			CHECK_WITH(sys_set_robust_list(&child_head,
						       sizeof(child_head)),
				   _ret == 0);
			CHECK(prctl(PR_SET_DUMPABLE, 0UL));
			CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 0);

			CHECK_WITH(write(ready_pipe[1], "R", 1), _ret == 1);
			CHECK(close(ready_pipe[1]));

			char quit = 0;
			CHECK_WITH(read(quit_pipe[0], &quit, 1),
				   _ret == 1 && quit == 'Q');
			CHECK(close(quit_pipe[0]));
			_exit(0);
		}

		CHECK(close(ready_pipe[1]));
		CHECK(close(quit_pipe[0]));

		char ready = 0;
		CHECK_WITH(read(ready_pipe[0], &ready, 1),
			   _ret == 1 && ready == 'R');
		CHECK(close(ready_pipe[0]));

		// While alive and non-dumpable, same-UID caller without
		// CAP_SYS_PTRACE gets EPERM.
		struct robust_list_head *c_head = UNMAPPED_SENTINEL;
		size_t c_len = 0;
		CHECK_WITH(sys_get_robust_list(nondump_child, &c_head, &c_len),
			   _ret == -1 && errno == EPERM);

		// Terminate nondump_child and leave it as an unreaped zombie.
		CHECK_WITH(write(quit_pipe[1], "Q", 1), _ret == 1);
		CHECK(close(quit_pipe[1]));

		siginfo_t child_info = { 0 };
		CHECK(waitid(P_PID, nondump_child, &child_info,
			     WNOWAIT | WEXITED));

		// Once the address space is gone, dumpability is skipped for
		// the unreaped zombie.
		c_head = UNMAPPED_SENTINEL;
		c_len = 0;
		CHECK_WITH(sys_get_robust_list(nondump_child, &c_head, &c_len),
			   _ret == 0 && c_head == NULL &&
				   c_len == sizeof(*c_head));

		// Let the privileged main runner verify that a different-UID
		// caller still fails with EPERM on the unreaped zombie.
		CHECK_WITH(write(pid_pipe[1], &nondump_child,
				 sizeof(nondump_child)),
			   _ret == (ssize_t)sizeof(nondump_child));
		CHECK(close(pid_pipe[1]));

		char ack = 0;
		CHECK_WITH(read(ack_pipe[0], &ack, 1), _ret == 1 && ack == 'A');
		CHECK(close(ack_pipe[0]));

		int child_status = 0;
		CHECK_WITH(waitpid(nondump_child, &child_status, 0),
			   _ret == nondump_child && WIFEXITED(child_status) &&
				   WEXITSTATUS(child_status) == 0);

		c_head = UNMAPPED_SENTINEL;
		c_len = 0;
		CHECK_WITH(sys_get_robust_list(nondump_child, &c_head, &c_len),
			   _ret == -1 && errno == ESRCH);
		_exit(0);
	}

	TEST_SUCC(close(pid_pipe[1]));
	TEST_SUCC(close(ack_pipe[0]));

	pid_t nondump_zombie = -1;
	TEST_RES(read(pid_pipe[0], &nondump_zombie, sizeof(nondump_zombie)),
		 _ret == (ssize_t)sizeof(nondump_zombie));
	TEST_SUCC(close(pid_pipe[0]));

	pid_t other_uid_probe = TEST_SUCC(fork());
	if (other_uid_probe == 0) {
		CHECK(close(ack_pipe[1]));
		CHECK(setgid(TEST_GID));
		CHECK(setuid(TEST_UID + 1));
		set_caps_lo(0, 0);

		struct robust_list_head *p_head = UNMAPPED_SENTINEL;
		size_t p_len = 0;
		CHECK_WITH(sys_get_robust_list(nondump_zombie, &p_head, &p_len),
			   _ret == -1 && errno == EPERM);
		_exit(0);
	}

	status = 0;
	TEST_RES(waitpid(other_uid_probe, &status, 0),
		 _ret == other_uid_probe && WIFEXITED(status) &&
			 WEXITSTATUS(status) == 0);

	TEST_RES(write(ack_pipe[1], "A", 1), _ret == 1);
	TEST_SUCC(close(ack_pipe[1]));

	status = 0;
	TEST_RES(waitpid(unpriv_parent, &status, 0),
		 _ret == unpriv_parent && WIFEXITED(status) &&
			 WEXITSTATUS(status) == 0);
}
END_TEST()

FN_TEST(efault_and_write_order)
{
	long page_size = TEST_RES(sysconf(_SC_PAGESIZE), _ret > 0);

	void *prot_none = TEST_RES(mmap(NULL, page_size, PROT_NONE,
					MAP_PRIVATE | MAP_ANONYMOUS, -1, 0),
				   _ret != MAP_FAILED);
	void *prot_read = TEST_RES(mmap(NULL, page_size, PROT_READ,
					MAP_PRIVATE | MAP_ANONYMOUS, -1, 0),
				   _ret != MAP_FAILED);
	void *unmapped = TEST_RES(mmap(NULL, page_size, PROT_READ | PROT_WRITE,
				       MAP_PRIVATE | MAP_ANONYMOUS, -1, 0),
				  _ret != MAP_FAILED);
	TEST_SUCC(munmap(unmapped, page_size));

	uintptr_t bad_addrs[] = {
		0,
		(uintptr_t)prot_none,
		(uintptr_t)prot_read,
		(uintptr_t)unmapped,
		KERNEL_BAD_ADDR,
	};

	for (size_t i = 0; i < sizeof(bad_addrs) / sizeof(bad_addrs[0]); i++) {
		struct robust_list_head *head_out =
			(struct robust_list_head *)(uintptr_t)0x1234;
		TEST_ERRNO(sys_get_robust_list(0, &head_out,
					       (size_t *)bad_addrs[i]),
			   EFAULT);
		// `len_ptr` faults first, so `head_out` must remain untouched.
		TEST_RES((uintptr_t)head_out, _ret == 0x1234);

		size_t len_out = 0x1234;
		TEST_ERRNO(sys_get_robust_list(
				   0, (struct robust_list_head **)bad_addrs[i],
				   &len_out),
			   EFAULT);
		// `len_ptr` is written before `head_ptr` faults.
		TEST_RES(len_out, _ret == sizeof(struct robust_list_head));
	}

	// Freshly mapped demand-paged writable page succeeds.
	void *fresh = TEST_RES(mmap(NULL, page_size, PROT_READ | PROT_WRITE,
				    MAP_PRIVATE | MAP_ANONYMOUS, -1, 0),
			       _ret != MAP_FAILED);
	struct robust_list_head **fresh_head = fresh;
	size_t *fresh_len = (size_t *)((char *)fresh + 64);
	TEST_RES(sys_get_robust_list(0, fresh_head, fresh_len),
		 _ret == 0 && *fresh_len == sizeof(struct robust_list_head));

	TEST_SUCC(munmap(fresh, page_size));
	TEST_SUCC(munmap(prot_read, page_size));
	TEST_SUCC(munmap(prot_none, page_size));
}
END_TEST()
