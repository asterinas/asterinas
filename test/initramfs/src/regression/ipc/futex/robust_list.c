// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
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
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#include "../../common/test.h"

#define EXEC_CHILD_ENV "ROBUST_LIST_EXEC_OLD_HEAD"
#define UNMAPPED_SENTINEL \
	((struct robust_list_head *)(uintptr_t)0xdeadbeef0000ULL)
#define KERNEL_BAD_ADDR ((uintptr_t)0xffff800000000000ULL)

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

FN_TEST(set_and_get_basic)
{
	struct robust_list_head *orig_head = NULL;
	size_t orig_len = 0;
	CHECK_WITH(sys_get_robust_list(0, &orig_head, &orig_len),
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

	CHECK_WITH(sys_set_robust_list(orig_head, sizeof(*orig_head)),
		   _ret == 0);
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
	CHECK_WITH(sys_get_robust_list(0, &orig_head, &orig_len),
		   _ret == 0 && orig_len == sizeof(*orig_head));

	struct robust_list_head main_head;
	init_empty_head(&main_head);
	CHECK_WITH(sys_set_robust_list(&main_head, sizeof(main_head)),
		   _ret == 0);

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
	CHECK_WITH(sys_set_robust_list(orig_head, sizeof(*orig_head)),
		   _ret == 0);
}
END_TEST()

FN_TEST(fork_isolation_and_cross_process_read)
{
	struct robust_list_head *orig_head = NULL;
	size_t orig_len = 0;
	CHECK_WITH(sys_get_robust_list(0, &orig_head, &orig_len),
		   _ret == 0 && orig_len == sizeof(*orig_head));

	struct robust_list_head parent_head;
	init_empty_head(&parent_head);
	CHECK_WITH(sys_set_robust_list(&parent_head, sizeof(parent_head)),
		   _ret == 0);

	// Use raw clone(SIGCHLD) so libc's fork wrapper does not register a new
	// robust list before we inspect the kernel's post-fork state.
	pid_t raw_child = CHECK(syscall(SYS_clone, SIGCHLD, 0, 0, 0, 0));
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
	pid_t child = CHECK(fork());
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

	close(p2c[0]);
	close(c2p[1]);

	uintptr_t child_addr = 0;
	CHECK_WITH(read(c2p[0], &child_addr, sizeof(child_addr)),
		   _ret == (ssize_t)sizeof(child_addr));

	struct robust_list_head *out_head = NULL;
	size_t out_len = 0;
	TEST_RES(sys_get_robust_list(child, &out_head, &out_len),
		 _ret == 0 && (uintptr_t)out_head == child_addr &&
			 out_len == sizeof(*out_head));

	char go = 1;
	CHECK_WITH(write(p2c[1], &go, 1), _ret == 1);
	close(p2c[1]);
	close(c2p[0]);

	TEST_RES(waitpid(child, &status, 0), _ret == child &&
						     WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);

	CHECK_WITH(sys_set_robust_list(orig_head, sizeof(*orig_head)),
		   _ret == 0);
}
END_TEST()

FN_TEST(permission_checks)
{
	SKIP_TEST_IF(geteuid() != 0);

	int p2c[2], c2p[2];
	TEST_SUCC(pipe(p2c));
	TEST_SUCC(pipe(c2p));

	pid_t child = CHECK(fork());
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

	close(p2c[0]);
	close(c2p[1]);

	uintptr_t child_addr = 0;
	CHECK_WITH(read(c2p[0], &child_addr, sizeof(child_addr)),
		   _ret == (ssize_t)sizeof(child_addr));

	// Root (with CAP_SYS_PTRACE) can inspect an unprivileged child's list.
	struct robust_list_head *out_head = NULL;
	size_t out_len = 0;
	TEST_RES(sys_get_robust_list(child, &out_head, &out_len),
		 _ret == 0 && (uintptr_t)out_head == child_addr &&
			 out_len == sizeof(*out_head));

	char go = 1;
	CHECK_WITH(write(p2c[1], &go, 1), _ret == 1);
	close(p2c[1]);
	close(c2p[0]);

	int status = 0;
	TEST_RES(waitpid(child, &status, 0), _ret == child &&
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
	pid_t child = CHECK(fork());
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
}
END_TEST()

FN_TEST(efault_and_write_order)
{
	long page_size = CHECK(sysconf(_SC_PAGESIZE));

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
