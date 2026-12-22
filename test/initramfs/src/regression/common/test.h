/* SPDX-License-Identifier: MPL-2.0 */

#ifndef ASTER_REGRESSION_TEST_H
#define ASTER_REGRESSION_TEST_H

/**
 * A framework for writing C regression tests.
 *
 * Include `common/test.h` in the source file that defines the test cases.
 * It provides `main()`, the assertions in `common/assertions.h`, and optional
 * setup and teardown hooks. Programs that need their own `main()`, such as
 * the target of an `execve()` test, can include `common/assertions.h` alone.
 *
 * The supervisor forks a worker to run setup, the cases in declaration
 * order, and teardown. If a failed assertion or unexpected exit interrupts
 * a case, the supervisor marks that case as failed. A new worker repeats
 * setup for any remaining cases, starting with the next one. The
 * interrupted worker does not run teardown.
 *
 * The summary counts cases, not assertions. It distinguishes cases skipped
 * by the test from those left unrun by a failure. The program exits with a
 * nonzero status if a case, a hook, or the framework fails.
 *
 * # Example
 *
 * A test in `regression/process/` can share a file between two cases.
 * If the first case fails, setup creates a fresh file for the second.
 * Unlink the file as soon as it is open so a worker that exits early
 * leaves no pathname behind.
 *
 * ```c
 * #define _GNU_SOURCE
 * #include <errno.h>
 * #include <stdlib.h>
 * #include <unistd.h>
 *
 * #include "../common/test.h"
 *
 * static int fd;
 *
 * FN_BEFORE_ALL(setup)
 * {
 *     char path[] = "/tmp/asterinas-test-XXXXXX";
 *
 *     fd = ASSERT_SUCC(mkstemp(path));
 *     ASSERT_SUCC(unlink(path));
 * }
 *
 * FN_TEST(round_trip)
 * {
 *     char byte;
 *
 *     ASSERT_RES(pwrite(fd, "x", 1, 0), _ret == 1);
 *     ASSERT_RES(pread(fd, &byte, 1, 0), _ret == 1);
 *     ASSERT(byte == 'x');
 * }
 *
 * FN_TEST(negative_offset)
 * {
 *     char byte;
 *
 *     ASSERT_ERRNO(pread(fd, &byte, 1, -1), EINVAL);
 * }
 *
 * FN_AFTER_ALL(teardown)
 * {
 *     ASSERT_SUCC(close(fd));
 * }
 * ```
 */

#include <setjmp.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/wait.h>
#include <unistd.h>

#include "assertions.h"

struct aster_test_callback {
	const char *name;
	void (*run)(void);
};

struct aster_test_case {
	struct aster_test_callback callback;
	struct aster_test_case *next;
	int index;
};

static struct aster_test_case *aster_test_head;
static int aster_test_count;
static const struct aster_test_callback aster_test_setup, aster_test_teardown;

/* Run at the first user priority, before case registration (200 and up)
 * and before ordinary constructors can write to either stream. */
static void __attribute__((constructor(101))) aster_test_init_stdio(void)
{
	setbuf(stdout, NULL);
	setbuf(stderr, NULL);
}

static inline __attribute__((unused)) void
aster_test_register(struct aster_test_case *entry)
{
	static struct aster_test_case **tail = &aster_test_head;
	entry->index = aster_test_count++;
	*tail = entry;
	tail = &entry->next;
}

/* Constructors register cases in declaration order without running them. */
#define ASTER_TEST_CONSTRUCTOR __attribute__((constructor(__COUNTER__ + 200)))

/**
 * Declares a test case named `name`.
 *
 * Follow this macro with an ordinary C function body. Returning normally
 * passes the case. A failed assertion or unexpected termination fails the
 * current case without retrying it.
 *
 * Cases share globals and heap allocations within a worker. Each case must
 * also work immediately after setup: a replacement worker does not inherit
 * changes made by earlier cases.
 *
 * Only the worker's main thread may return to the runner or request a skip.
 * After a fork, the child must exit or exec instead of returning.
 * Join case-local threads and check the exit status of case-local children
 * before returning or skipping.
 * Children shared by the fixture can be reaped in `FN_AFTER_ALL`.
 */
#define FN_TEST(name)                                                       \
	static void aster_test_body_##name(void);                           \
	static void ASTER_TEST_CONSTRUCTOR aster_test_register_##name(void) \
	{                                                                   \
		static struct aster_test_case entry = {                     \
			.callback = { #name, aster_test_body_##name }       \
		};                                                          \
		aster_test_register(&entry);                                \
	}                                                                   \
	static void aster_test_body_##name(void)

/* A second definition of either initialized slot is a compile-time error. */
#define ASTER_TEST_HOOK(slot, name)                                       \
	static void slot##_##name(void);                                  \
	static const struct aster_test_callback slot = { #name,           \
							 slot##_##name }; \
	static void slot##_##name(void)

/**
 * Declares the optional setup hook for a test program.
 *
 * Define at most one `FN_BEFORE_ALL` per file. Regardless of its position,
 * it runs once before the first pending case in each worker.
 *
 * Prepare the state needed by any remaining case. Setup must tolerate
 * resources the fixture left behind when a previous worker died. If setup
 * fails, the runner stops without retrying it and reports the pending cases
 * as `not run`.
 */
#define FN_BEFORE_ALL(name) ASTER_TEST_HOOK(aster_test_setup, name)

/**
 * Declares the optional teardown hook for a test program.
 *
 * Define at most one `FN_AFTER_ALL` per file. Regardless of its position,
 * it runs once if the worker reaches the end of the case list. It cannot
 * clean up on behalf of an interrupted worker.
 *
 * A failure in teardown fails the program without changing completed case
 * results or starting another worker.
 */
#define FN_AFTER_ALL(name) ASTER_TEST_HOOK(aster_test_teardown, name)

enum aster_test_stage {
	ASTER_TEST_SETUP = -1,
	ASTER_TEST_TEARDOWN = -2,
	ASTER_TEST_DONE = -3,
	ASTER_TEST_SKIP_REMAINING = -4,
};

enum aster_test_result {
	ASTER_TEST_NOT_RUN,
	ASTER_TEST_PASSED,
	ASTER_TEST_FAILED,
	ASTER_TEST_SKIPPED,
};

/*
 * Only these fields survive a worker's death. A nonnegative cursor names the
 * active case. Its result is committed separately after it returns or skips.
 */
struct aster_test_progress {
	atomic_int cursor;
	atomic_int results[];
};

_Static_assert(ATOMIC_INT_LOCK_FREE == 2, "progress must survive worker death");

static struct aster_test_progress *aster_test_progress;
static pid_t aster_test_worker_pid;
static jmp_buf aster_test_skip_point;

/**
 * Asks the kernel to send this child `SIGKILL` when the parent thread exits.
 *
 * Use this before waiting for a parent that might fail an assertion.
 * Pass the parent's PID recorded before `fork()` so the child can also
 * detect that its parent has already exited.
 */
static inline void die_with_parent(pid_t parent)
{
	ASSERT_SUCC(prctl(PR_SET_PDEATHSIG, SIGKILL));
	/* The parent may have exited before prctl armed the signal. */
	if (getppid() != parent)
		_exit(EXIT_FAILURE);
}

/** Prevents a waiting child from outliving the worker that must wake it. */
static inline void die_with_worker(void)
{
	die_with_parent(aster_test_worker_pid);
}

static inline __attribute__((unused)) void
aster_test_check_skip(bool all, const char *file, int line)
{
	struct aster_test_progress *progress = aster_test_progress;
	if (progress && (all ? progress->cursor == ASTER_TEST_SETUP :
			       progress->cursor >= 0))
		return;

	fprintf(stderr, "%s:%d: %s: skip in the wrong phase\n", file, line,
		aster_test_current_name);
	abort();
}

static _Noreturn inline __attribute__((unused)) void aster_test_skip(bool all)
{
	if (all) {
		aster_test_progress->cursor = ASTER_TEST_SKIP_REMAINING;
		_exit(EXIT_SUCCESS);
	}
	longjmp(aster_test_skip_point, 1);
}

#define ASTER_TEST_SKIP_IF(all, cond, ...)                      \
	do {                                                    \
		aster_test_check_skip(all, __FILE__, __LINE__); \
		if (cond) {                                     \
			fprintf(stderr, __VA_ARGS__);           \
			fputc('\n', stderr);                    \
			aster_test_skip(all);                   \
		}                                               \
	} while (0)

/**
 * Skips the rest of the current case if `cond` is true.
 *
 * Call this only from the worker's main thread during a case, even if
 * `cond` is false. A skip inside a helper exits the entire case, so release
 * case-local resources before skipping. The next case runs in the same
 * worker without repeating setup.
 *
 * # Example
 *
 * ```c
 * SKIP_TEST_IF(geteuid() != 0);
 * ```
 */
#define SKIP_TEST_IF(cond)                                    \
	ASTER_TEST_SKIP_IF(false, (cond), "%s: skipping: %s", \
			   aster_test_current_name, #cond)

/**
 * Marks all remaining cases as skipped and ends the worker without teardown.
 *
 * Call this only from the worker's main thread during `FN_BEFORE_ALL` when
 * a prerequisite is unavailable.
 * Supply a `printf` format string and any arguments to explain the skip.
 * Earlier failures still fail the program.
 *
 * # Example
 *
 * ```c
 * if (fd < 0 && errno == ENOENT)
 *     SKIP_ALL("missing device: %s", path);
 * ASSERT(fd >= 0);
 * ```
 */
#define SKIP_ALL(...) ASTER_TEST_SKIP_IF(true, true, __VA_ARGS__)

static void aster_test_invoke(const struct aster_test_callback *callback)
{
	if (callback->run) {
		aster_test_current_name = callback->name;
		callback->run();
	}
}

static enum aster_test_result
aster_test_run_case(const struct aster_test_callback *callback)
{
	if (setjmp(aster_test_skip_point))
		return ASTER_TEST_SKIPPED;
	aster_test_invoke(callback);
	return ASTER_TEST_PASSED;
}

static _Noreturn void aster_test_run_worker(struct aster_test_case *first)
{
	aster_test_worker_pid = getpid();
	aster_test_invoke(&aster_test_setup);
	for (struct aster_test_case *test = first; test; test = test->next) {
		aster_test_progress->cursor = test->index;
		enum aster_test_result result =
			aster_test_run_case(&test->callback);
		aster_test_progress->results[test->index] = result;
	}
	aster_test_progress->cursor = ASTER_TEST_TEARDOWN;
	aster_test_invoke(&aster_test_teardown);
	aster_test_progress->cursor = ASTER_TEST_DONE;
	_exit(EXIT_SUCCESS);
}

static int aster_test_wait(pid_t pid, int *status)
{
	for (;;) {
		if (waitpid(pid, status, 0) < 0) {
			if (errno == EINTR)
				continue;
			return -1;
		}
		if (WIFEXITED(*status) || WIFSIGNALED(*status))
			return 0;
	}
}

/**
 * Waits for a child and returns true only if it exited with `EXIT_SUCCESS`.
 *
 * A failed `fork()` returns a negative PID. In that case, return false
 * without waiting for an unrelated child. Save the result when a test
 * needs to restore shared state before asserting that the child succeeded.
 */
static inline bool wait_for_child_success(pid_t pid)
{
	int status;
	return pid > 0 && aster_test_wait(pid, &status) == 0 &&
	       WIFEXITED(status) && WEXITSTATUS(status) == EXIT_SUCCESS;
}

static struct aster_test_case *aster_test_recover(struct aster_test_case *first,
						  int cursor, int status)
{
	const char *name;
	struct aster_test_case *next = NULL;

	if (cursor >= first->index && cursor < aster_test_count) {
		while (first->index < cursor)
			first = first->next;
		name = first->callback.name;
		next = first->next;
		if (aster_test_progress->results[cursor] == ASTER_TEST_NOT_RUN)
			aster_test_progress->results[cursor] =
				ASTER_TEST_FAILED;
		else
			fprintf(stderr,
				"%s: worker died after committing result\n",
				name);
	} else if (cursor == ASTER_TEST_SETUP ||
		   cursor == ASTER_TEST_SKIP_REMAINING) {
		name = aster_test_setup.name ? aster_test_setup.name : "setup";
	} else if (cursor == ASTER_TEST_TEARDOWN || cursor == ASTER_TEST_DONE) {
		name = aster_test_teardown.name ? aster_test_teardown.name :
						  "teardown";
	} else {
		fprintf(stderr, "invalid test cursor: %d\n", cursor);
		return NULL;
	}

	if (WIFSIGNALED(status))
		fprintf(stderr, "%s: worker terminated by signal %d\n", name,
			WTERMSIG(status));
	else
		fprintf(stderr,
			"%s: worker exited unexpectedly with status %d\n", name,
			WEXITSTATUS(status));
	return next;
}

static void aster_test_summary(void)
{
	static const char *const names[] = {
		[ASTER_TEST_NOT_RUN] = "not run",
		[ASTER_TEST_PASSED] = "passed",
		[ASTER_TEST_FAILED] = "failed",
		[ASTER_TEST_SKIPPED] = "skipped",
	};
	int counts[sizeof(names) / sizeof(names[0])] = { 0 };

	for (struct aster_test_case *test = aster_test_head; test;
	     test = test->next) {
		int result = aster_test_progress->results[test->index];
		counts[result]++;
		fprintf(stderr, "%s: %s\n", test->callback.name, names[result]);
	}
	fprintf(stderr,
		"summary: %d passed, %d failed, %d skipped, %d not run\n",
		counts[ASTER_TEST_PASSED], counts[ASTER_TEST_FAILED],
		counts[ASTER_TEST_SKIPPED], counts[ASTER_TEST_NOT_RUN]);
}

static int aster_test_init_progress(void)
{
	size_t size = sizeof(*aster_test_progress) +
		      aster_test_count * sizeof(atomic_int);
	aster_test_progress = mmap(NULL, size, PROT_READ | PROT_WRITE,
				   MAP_SHARED | MAP_ANONYMOUS, -1, 0);
	if (aster_test_progress == MAP_FAILED) {
		perror("mmap test progress");
		return -1;
	}
	atomic_init(&aster_test_progress->cursor, ASTER_TEST_SETUP);
	for (int i = 0; i < aster_test_count; i++)
		atomic_init(&aster_test_progress->results[i],
			    ASTER_TEST_NOT_RUN);
	return 0;
}

int main(void)
{
	if (!aster_test_head) {
		fputs("no test cases registered\n", stderr);
		aster_test_summary();
		return EXIT_SUCCESS;
	}

	/* Inheriting SIG_IGN would let the kernel reap workers before waitpid. */
	if (signal(SIGCHLD, SIG_DFL) == SIG_ERR) {
		perror("reset SIGCHLD");
		return EXIT_FAILURE;
	}
	if (aster_test_init_progress() < 0)
		return EXIT_FAILURE;

	bool failed = false;
	struct aster_test_case *first = aster_test_head;
	while (first) {
		pid_t worker = fork();
		if (worker < 0) {
			perror("fork test worker");
			failed = true;
			break;
		}
		if (worker == 0)
			aster_test_run_worker(first);

		int status;
		if (aster_test_wait(worker, &status) < 0) {
			perror("waitpid test worker");
			return EXIT_FAILURE; /* The worker may still be writing. */
		}

		int cursor = aster_test_progress->cursor;
		bool skip_remaining = cursor == ASTER_TEST_SKIP_REMAINING;
		if (skip_remaining) {
			for (struct aster_test_case *test = first; test;
			     test = test->next)
				aster_test_progress->results[test->index] =
					ASTER_TEST_SKIPPED;
		}
		if (WIFEXITED(status) && WEXITSTATUS(status) == EXIT_SUCCESS &&
		    (cursor == ASTER_TEST_DONE || skip_remaining))
			break;

		failed = true;
		first = aster_test_recover(first, cursor, status);
		aster_test_progress->cursor = ASTER_TEST_SETUP;
	}

	aster_test_summary();
	return failed ? EXIT_FAILURE : EXIT_SUCCESS;
}

#endif /* ASTER_REGRESSION_TEST_H */
