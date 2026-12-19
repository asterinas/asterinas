// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <linux/futex.h>
#include <pthread.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#include "../../common/test.h"

#define EXEC_CHILD_ENV "ROBUST_LIST_EXEC_CHILD"
#define UNMAPPED_SENTINEL \
	((struct robust_list_head *)(uintptr_t)0xdeadbeef0000ULL)

static pid_t raw_gettid(void)
{
	return (pid_t)syscall(SYS_gettid);
}

static long sys_set_robust_list(struct robust_list_head *head, size_t len)
{
	return syscall(SYS_set_robust_list, head, len);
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
	if (getenv(EXEC_CHILD_ENV))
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

struct live_mutation_ctx {
	pthread_barrier_t ready;
	struct robust_list_head head;
	struct robust_entry_pair list_entry;
	struct robust_entry_pair pi_entry;
	struct robust_entry_pair pending_entry;
	uint32_t expected_list_val;
	uint32_t expected_pending_val;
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
	ctx->head.futex_offset =
		(long)offsetof(struct robust_entry_pair, futex_word) -
		(long)offsetof(struct robust_entry_pair, list);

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
		(struct robust_list *)((uintptr_t)&ctx->pi_entry.list | 1ULL);
	ctx->head.list.next = &ctx->list_entry.list;
	ctx->head.list_op_pending = &ctx->pending_entry.list;

	pthread_barrier_wait(&ctx->ready);

	// Give waiters time to block in FUTEX_WAIT before exiting.
	usleep(50 * 1000);
	return NULL;
}

static int wait_for_owner_death(uint32_t *futex_word, uint32_t expected)
{
	struct timespec ts = { .tv_sec = 5, .tv_nsec = 0 };
	long ret = sys_futex(futex_word, FUTEX_WAIT, expected, &ts);
	if (ret != 0 && errno != EAGAIN)
		return 0;

	uint32_t val = __atomic_load_n(futex_word, __ATOMIC_ACQUIRE);
	return (val & FUTEX_OWNER_DIED) != 0 && (val & FUTEX_TID_MASK) == 0;
}

static void *list_waiter_fn(void *arg)
{
	struct live_mutation_ctx *ctx = arg;
	pthread_barrier_wait(&ctx->ready);
	ctx->list_waiter_ok = wait_for_owner_death(&ctx->list_entry.futex_word,
						   ctx->expected_list_val);
	return NULL;
}

static void *pending_waiter_fn(void *arg)
{
	struct live_mutation_ctx *ctx = arg;
	pthread_barrier_wait(&ctx->ready);
	ctx->pending_waiter_ok = wait_for_owner_death(
		&ctx->pending_entry.futex_word, ctx->expected_pending_val);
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

struct pending_dedup_ctx {
	uint32_t foreign_tid;
	struct robust_list_head head;
	struct robust_entry_pair both_entry;
	struct robust_entry_pair foreign_entry;
	struct robust_entry_pair tail_entry;
};

static void *pending_dedup_owner(void *arg)
{
	struct pending_dedup_ctx *ctx = arg;
	uint32_t tid = (uint32_t)raw_gettid();

	init_empty_head(&ctx->head);
	ctx->head.futex_offset =
		(long)offsetof(struct robust_entry_pair, futex_word) -
		(long)offsetof(struct robust_entry_pair, list);

	CHECK_WITH(sys_set_robust_list(&ctx->head, sizeof(ctx->head)),
		   _ret == 0);

	__atomic_store_n(&ctx->both_entry.futex_word, tid, __ATOMIC_RELEASE);
	__atomic_store_n(&ctx->foreign_entry.futex_word, ctx->foreign_tid,
			 __ATOMIC_RELEASE);
	__atomic_store_n(&ctx->tail_entry.futex_word, tid, __ATOMIC_RELEASE);

	// Link both_entry -> foreign_entry -> tail_entry -> head.list, with
	// both_entry also referenced by list_op_pending.
	ctx->tail_entry.list.next = &ctx->head.list;
	ctx->foreign_entry.list.next = &ctx->tail_entry.list;
	ctx->both_entry.list.next = &ctx->foreign_entry.list;
	ctx->head.list.next = &ctx->both_entry.list;
	ctx->head.list_op_pending = &ctx->both_entry.list;
	return NULL;
}

FN_TEST(pending_dedup_and_foreign_owner)
{
	uint32_t main_tid = (uint32_t)raw_gettid();
	struct pending_dedup_ctx ctx = { 0 };
	ctx.foreign_tid = main_tid;

	pthread_t owner;
	TEST_SUCC(pthread_create(&owner, NULL, pending_dedup_owner, &ctx));
	TEST_SUCC(pthread_join(owner, NULL));

	uint32_t both_val =
		__atomic_load_n(&ctx.both_entry.futex_word, __ATOMIC_ACQUIRE);
	uint32_t foreign_val = __atomic_load_n(&ctx.foreign_entry.futex_word,
					       __ATOMIC_ACQUIRE);
	uint32_t tail_val =
		__atomic_load_n(&ctx.tail_entry.futex_word, __ATOMIC_ACQUIRE);

	TEST_RES(both_val, (_ret & FUTEX_OWNER_DIED) != 0 &&
				   (_ret & FUTEX_TID_MASK) == 0);
	TEST_RES(foreign_val, _ret == main_tid);
	TEST_RES(tail_val, (_ret & FUTEX_OWNER_DIED) != 0 &&
				   (_ret & FUTEX_TID_MASK) == 0);
}
END_TEST()

struct shared_exec_robust {
	struct robust_list_head head;
	struct robust_entry_pair tid_entry;
	struct robust_entry_pair pid_entry;
};

static void exec_with_robust_futex(struct shared_exec_robust *shared,
				   int include_pid_entry)
{
	uint32_t tid = (uint32_t)raw_gettid();
	uint32_t pid = (uint32_t)getpid();

	shared->head.list.next = &shared->tid_entry.list;
	shared->head.futex_offset =
		(long)offsetof(struct robust_entry_pair, futex_word) -
		(long)offsetof(struct robust_entry_pair, list);
	shared->head.list_op_pending = NULL;

	__atomic_store_n(&shared->tid_entry.futex_word, tid, __ATOMIC_RELEASE);
	if (include_pid_entry) {
		__atomic_store_n(&shared->pid_entry.futex_word, pid,
				 __ATOMIC_RELEASE);
		shared->tid_entry.list.next = &shared->pid_entry.list;
		shared->pid_entry.list.next = &shared->head.list;
	} else {
		shared->tid_entry.list.next = &shared->head.list;
	}

	CHECK_WITH(sys_set_robust_list(&shared->head, sizeof(shared->head)),
		   _ret == 0);

	char *const argv[] = { "robust_list", NULL };
	char *const envp[] = { EXEC_CHILD_ENV "=1", NULL };
	CHECK(execve("/proc/self/exe", argv, envp));
}

static void *exec_from_non_main_thread(void *arg)
{
	struct shared_exec_robust *shared = arg;

	CHECK_WITH(raw_gettid(), _ret != getpid());
	exec_with_robust_futex(shared, 1);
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
	pid_t child = CHECK(fork());
	if (child == 0)
		exec_with_robust_futex(shared, 0);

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
	child = CHECK(fork());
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
#ifdef __asterinas__
	// Asterinas cleans up the robust list under the calling thread's
	// original TID before promoting it to the process PID.
	TEST_RES(tid_val, (_ret & FUTEX_OWNER_DIED) != 0 &&
				  (_ret & FUTEX_TID_MASK) == 0);
	TEST_RES(pid_val, _ret == (uint32_t)child);
#else
	// Linux swaps the calling thread's TID to the process PID before
	// walking its robust list during execve.
	TEST_RES(tid_val, (_ret & FUTEX_OWNER_DIED) == 0 &&
				  (_ret & FUTEX_TID_MASK) != 0);
	TEST_RES(pid_val, (_ret & FUTEX_OWNER_DIED) != 0 &&
				  (_ret & FUTEX_TID_MASK) == 0);
#endif

	TEST_SUCC(munmap(shared, sizeof(*shared)));
}
END_TEST()
