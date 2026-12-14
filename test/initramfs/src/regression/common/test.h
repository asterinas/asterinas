/* SPDX-License-Identifier: MPL-2.0 */

#ifndef REGRESSION_TEST_H
#define REGRESSION_TEST_H

/**
 * A framework for writing C regression tests.
 *
 * Include `common/test.h` and define each case with `FN_TEST`.
 * This header provides `main()`, which runs the cases in declaration order
 * and reports the results.
 *
 * # Example
 *
 * This program in `regression/process/` tests reads and writes on a file
 * that its two cases share.
 *
 * ```c
 * #include <errno.h>
 * #include <fcntl.h>
 * #include <unistd.h>
 *
 * #include "../common/test.h"
 *
 * #define TEST_FILE "/tmp/pread_pwrite_test"
 *
 * static int fd;
 *
 * FN_BEFORE_ALL(open_file)
 * {
 *     fd = ASSERT_SUCC(open(TEST_FILE, O_CREAT | O_TRUNC | O_RDWR, 0600));
 * }
 *
 * FN_TEST(read_returns_written_data)
 * {
 *     char byte;
 *
 *     ASSERT_RES(pwrite(fd, "x", 1, 0), _ret == 1);
 *     ASSERT_RES(pread(fd, &byte, 1, 0), _ret == 1 && byte == 'x');
 * }
 *
 * FN_TEST(negative_offset_is_rejected)
 * {
 *     char byte;
 *
 *     ASSERT_ERRNO(pread(fd, &byte, 1, -1), EINVAL);
 * }
 *
 * FN_AFTER_ALL(remove_file)
 * {
 *     ASSERT_SUCC(close(fd));
 *     ASSERT_SUCC(unlink(TEST_FILE));
 * }
 * ```
 *
 * # Overview
 *
 * Structure:
 *
 * - `FN_TEST` defines a test case.
 *   Cases run in the order they are defined.
 * - `FN_BEFORE_ALL` defines the optional setup, which runs before the cases.
 * - `FN_AFTER_ALL` defines the optional teardown, which runs after the cases.
 *
 * Checks:
 *
 * - `ASSERT`, `ASSERT_SUCC`, `ASSERT_RES`, and `ASSERT_ERRNO`
 *   check conditions and system calls.
 *   See `assert.h` for how to choose among them.
 * - `SKIP_TEST_IF` skips one case.
 * - `SKIP_ALL` skips every remaining case from setup.
 *
 * Child processes:
 *
 * - `wait_for_child_success()` reaps a child and checks that it succeeded.
 * - `die_with_worker()` and `die_with_parent()`
 *   keep a child from outliving a failed test.
 *
 * # What happens when a case fails
 *
 * The runner starts a child process called the _worker_ to run the setup,
 * cases, and teardown.
 * A failed assertion, a crash, or an unexpected exit (including `exit(0)`)
 * ends the worker and fails the current case.
 * The failed case is not retried,
 * and the teardown does not run in the worker that died.
 * If any cases remain, the runner starts a new worker,
 * which repeats the setup and continues with the next case.
 *
 * If the first case in the example fails, the runner continues as follows:
 *
 * ```text
 * Worker 1: open_file -> read_returns_written_data (fails)
 * Worker 2: open_file -> negative_offset_is_rejected -> remove_file
 * ```
 *
 * The new worker does not inherit memory or file descriptors from the old one,
 * so globals have their initial values again.
 * Changes outside the old worker persist,
 * such as files, mounts, system settings,
 * and child processes that are still running.
 *
 * # Rules for test authors
 *
 * The first two rules make it possible to continue after a failure.
 * Breaking them goes unnoticed while every case passes,
 * but then one failure causes others or prevents later cases from running.
 *
 * 1. **Make each case independent.**
 *    A case must pass right after the setup, without the cases before it.
 *    If one step needs the result of another, put both in the same case.
 *
 * 2. **Make the setup repeatable.**
 *    It must succeed even if a previous worker died without cleaning up.
 *    For example, open files with `O_CREAT | O_TRUNC`
 *    and unlink a Unix socket's path before `bind()`.
 *    To avoid leaving files behind or colliding across concurrent runs,
 *    create a file with `mkstemp()` and unlink it while the descriptor is open.
 *
 * 3. **Restore the process state that a case changes.**
 *    Cases normally share one worker,
 *    so a changed working directory, signal handler, or credential
 *    affects the cases that follow.
 *    If a change to the process state cannot be undone,
 *    make it in a child process.
 *
 * 4. **End every child process explicitly.**
 *    After `fork()`, a child must call `_exit()` or `exit()`,
 *    or call `execve()` successfully.
 *    If it returns from a case or a hook,
 *    it runs the remaining cases a second time and corrupts the results.
 *
 * 5. **Wait for child processes and threads before the case ends.**
 *    Before returning or skipping, join case-local threads and check
 *    the exit status of each child, because a failed assertion in a child
 *    aborts only that child.
 *    Children created by the setup can be reaped in the teardown instead.
 *
 * 6. **Return or skip only on the worker's main thread.**
 *    Only the worker's main thread may return to the runner
 *    or call `SKIP_TEST_IF` or `SKIP_ALL`.
 *    Calling either skip macro outside its allowed phase aborts the worker
 *    even when the skip condition is false.
 *
 * # Results
 *
 * The summary counts cases, not assertions.
 * When all workers finish, the program prints each case's result and a summary:
 *
 * ```text
 * read_returns_written_data: failed
 * negative_offset_is_rejected: passed
 * summary: 1 passed, 1 failed, 0 skipped, 0 not run
 * ```
 *
 * - `passed`: The case returned normally.
 * - `failed`: The worker died while running the case.
 * - `skipped`: The case or the setup requested a skip.
 * - `not run`: The runner could not start the case,
 *   for example because the setup failed.
 *
 * The program exits with zero only if no case, setup, teardown,
 * or runner step failed.
 * An early runner failure can exit nonzero without printing a summary.
 * Skipped cases do not count as failures.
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

#include "assert.h"

struct __test_callback {
	const char *name;
	void (*run)(void);
};

struct __test_case {
	struct __test_callback callback;
	struct __test_case *next;
	int index;
};

static struct __test_case *__test_head;
static int __test_count;
static const struct __test_callback __test_setup, __test_teardown;

/*
 * Disable buffering before other constructors write to either stream.
 * A worker can abort or call `_exit()` without flushing its output.
 */
static void __attribute__((constructor(101))) __test_init_stdio(void)
{
	setbuf(stdout, NULL);
	setbuf(stderr, NULL);
}

static inline __attribute__((unused)) void
__test_register(struct __test_case *entry)
{
	static struct __test_case **tail = &__test_head;
	entry->index = __test_count++;
	*tail = entry;
	tail = &entry->next;
}

/* Increasing constructor priorities preserve case order across the file. */
#define __TEST_CONSTRUCTOR __attribute__((constructor(__COUNTER__ + 200)))

/**
 * Defines a test case called `name`.
 *
 * Follow this macro with the body of the case.
 * The case passes if the body returns,
 * and fails if an assertion fails or the worker ends in any other way,
 * including through `exit(0)`.
 * Use `SKIP_TEST_IF` if the case cannot run in this environment.
 *
 * Name the case after the behavior it checks.
 * See "Rules for test authors" at the top of this file
 * for what a case must do to work with the others.
 *
 * # Example
 *
 * ```c
 * FN_TEST(read_from_invalid_fd_fails)
 * {
 *     char byte;
 *
 *     ASSERT_ERRNO(read(-1, &byte, 1), EBADF);
 * }
 * ```
 */
#define FN_TEST(name)                                               \
	static void __test_body_##name(void);                       \
	static void __TEST_CONSTRUCTOR __test_register_##name(void) \
	{                                                           \
		static struct __test_case entry = {                 \
			.callback = { #name, __test_body_##name }   \
		};                                                  \
		__test_register(&entry);                            \
	}                                                           \
	static void __test_body_##name(void)

/*
 * Each hook has a single slot so that defining it twice is a compile-time
 * error even when the two definitions use different names.
 */
#define __TEST_HOOK(slot, name)                                              \
	static void slot##_##name(void);                                     \
	static const struct __test_callback slot = { #name, slot##_##name }; \
	static void slot##_##name(void)

/**
 * Defines the optional setup hook, which prepares what the test cases share.
 *
 * Follow this macro with the body of the setup.
 * A program can define at most one setup, anywhere in the file.
 *
 * The setup runs before the first case,
 * and again whenever the runner starts a new worker after a failed case.
 * It must therefore tolerate anything that an earlier worker left behind.
 *
 * If the setup fails, the runner stops without retrying it
 * and reports the remaining cases as `not run`.
 * If a prerequisite is missing, call `SKIP_ALL` instead of failing.
 */
#define FN_BEFORE_ALL(name) __TEST_HOOK(__test_setup, name)

/**
 * Defines the optional teardown hook, which releases what the setup prepared.
 *
 * Follow this macro with the body of the teardown.
 * A program can define at most one teardown, anywhere in the file.
 *
 * The teardown runs after the last case returns or skips.
 * It does not run if the setup or the last case fails,
 * or if the setup calls `SKIP_ALL`,
 * so it cannot be relied on to undo changes that outlive the program.
 *
 * If the teardown fails, the program exits nonzero,
 * but the results of the cases do not change.
 */
#define FN_AFTER_ALL(name) __TEST_HOOK(__test_teardown, name)

enum __test_stage {
	__TEST_SETUP = -1,
	__TEST_TEARDOWN = -2,
	__TEST_DONE = -3,
	__TEST_SKIP_REMAINING = -4,
};

enum __test_result {
	__TEST_NOT_RUN,
	__TEST_PASSED,
	__TEST_FAILED,
	__TEST_SKIPPED,
};

/*
 * `main()` supervises each worker and forks a new one if cases remain
 * after a worker dies.
 * This record lives in shared memory so the runner can read the last
 * stage after a worker exits.
 *
 * `cursor` holds the running case index or a negative stage.
 * The worker writes `cursor` before a case starts and stores the result
 * only after the case returns or skips, so an unexpected `exit(0)` fails
 * the case too.
 * Recovery marks the case failed only if no result was stored yet.
 */
struct __test_progress {
	atomic_int cursor;
	atomic_int results[];
};

_Static_assert(ATOMIC_INT_LOCK_FREE == 2, "progress must survive worker death");

static struct __test_progress *__test_progress;
static pid_t __test_worker_pid;
static jmp_buf __test_skip_point;

/**
 * Requests `SIGKILL` for the calling child when its parent dies.
 *
 * Call this function in a child before it waits for its parent.
 * Otherwise, if an assertion fails in the parent,
 * the child may wait forever.
 *
 * `parent` is the parent's PID, which the parent must obtain before `fork()`.
 * If the parent has already died, the child exits immediately.
 * If the parent is the worker, use `die_with_worker()` instead.
 *
 * # Limitations
 *
 * - On Linux, the signal is sent when the _thread_ that created the child
 *   exits, even if the rest of the parent process is still running.
 *   Asterinas currently sends it when the whole parent process exits.
 * - Both Linux and Asterinas clear this setting when `execve()` executes
 *   a set-user-ID or set-group-ID program (on Asterinas whenever either bit
 *   is honored, even if the effective ID stays the same), so the new program
 *   must re-arm it if needed.
 *   On Linux, changing the effective or filesystem UID or GID also clears it,
 *   so call this function after such changes.
 * - The child must be able to see the parent's PID in its PID namespace;
 *   for example, it cannot be used by the first process in a new PID namespace.
 *
 * For more details, see
 * <https://man7.org/linux/man-pages/man2/PR_SET_PDEATHSIG.2const.html>.
 */
static inline void die_with_parent(pid_t parent)
{
	ASSERT_SUCC(prctl(PR_SET_PDEATHSIG, SIGKILL));
	/* The parent could have died before `prctl()` took effect. */
	if (getppid() != parent)
		_exit(EXIT_FAILURE);
}

/**
 * Requests `SIGKILL` for the calling child when the worker dies.
 *
 * Call this function in a direct child of the worker before it blocks.
 * A grandchild should call `die_with_parent()` with its own parent's PID.
 * It has all the same limitations as `die_with_parent()`.
 *
 * # Example
 *
 * ```c
 * int status;
 * pid_t pid = ASSERT_SUCC(fork());
 * if (pid == 0) {
 *     die_with_worker();
 *     pause();
 *     _exit(EXIT_FAILURE);
 * }
 *
 * // The child does not outlive the worker even if this assertion fails.
 * ASSERT_RES(getpgid(pid), _ret == getpgid(0));
 *
 * ASSERT_SUCC(kill(pid, SIGKILL));
 * ASSERT_RES(waitpid(pid, &status, 0),
 *            _ret == pid && WIFSIGNALED(status) &&
 *                    WTERMSIG(status) == SIGKILL);
 * ```
 */
static inline void die_with_worker(void)
{
	die_with_parent(__test_worker_pid);
}

static inline __attribute__((unused)) void
__test_check_skip(bool all, const char *file, int line)
{
	struct __test_progress *progress = __test_progress;
	if (progress &&
	    (all ? progress->cursor == __TEST_SETUP : progress->cursor >= 0))
		return;

	fprintf(stderr, "%s:%d: %s: skip in the wrong phase\n", file, line,
		__test_current_name);
	abort();
}

static _Noreturn inline __attribute__((unused)) void __test_skip(bool all)
{
	if (all) {
		__test_progress->cursor = __TEST_SKIP_REMAINING;
		_exit(EXIT_SUCCESS);
	}
	longjmp(__test_skip_point, 1);
}

#define __TEST_SKIP_IF(all, cond, ...)                      \
	do {                                                \
		__test_check_skip(all, __FILE__, __LINE__); \
		if (cond) {                                 \
			fprintf(stderr, __VA_ARGS__);       \
			fputc('\n', stderr);                \
			__test_skip(all);                   \
		}                                           \
	} while (0)

/**
 * Skips the current test case if `cond` is true.
 *
 * Use this macro when the environment lacks something that the case needs,
 * such as a CPU feature or a privilege.
 * Do not use it to skip a case because an earlier case did not run.
 *
 * The skip takes effect immediately, even inside a helper function,
 * and the next case runs without repeating the setup.
 * Release the resources of the case before skipping.
 *
 * The phase check runs before `cond` is evaluated,
 * so calling this macro outside a test case aborts the worker
 * even when `cond` is false.
 * Call it only on the worker's main thread,
 * not in a child process or another thread.
 * To skip from the setup, use `SKIP_ALL`.
 *
 * # Example
 *
 * ```c
 * FN_TEST(chown_changes_owner)
 * {
 *     SKIP_TEST_IF(geteuid() != 0);
 *
 *     ASSERT_SUCC(chown(TEST_FILE, 1000, 1000));
 * }
 * ```
 */
#define SKIP_TEST_IF(cond)                                                     \
	__TEST_SKIP_IF(false, (cond), "%s: skipping: %s", __test_current_name, \
		       #cond)

/**
 * Skips all remaining test cases when a shared prerequisite is missing.
 *
 * Use this macro in the setup when the whole program lacks a prerequisite,
 * such as a device.
 * The arguments are a `printf` format string and its values,
 * which should explain what is missing.
 *
 * The worker exits immediately without running the teardown,
 * so release any shared resources before skipping.
 * The runner marks the remaining cases `skipped` and prints the summary.
 * Earlier failures still fail the program.
 *
 * Call this macro only during the setup on the worker's main thread,
 * not in a child process or another thread.
 * To skip a single case, use `SKIP_TEST_IF`.
 *
 * # Example
 *
 * ```c
 * FN_BEFORE_ALL(open_framebuffer)
 * {
 *     fd = open("/dev/fb0", O_RDWR);
 *     if (fd < 0 && errno == ENOENT)
 *         SKIP_ALL("no framebuffer device");
 *     ASSERT(fd >= 0);
 * }
 * ```
 */
#define SKIP_ALL(...) __TEST_SKIP_IF(true, true, __VA_ARGS__)

static void __test_invoke(const struct __test_callback *callback)
{
	if (callback->run) {
		__test_current_name = callback->name;
		callback->run();
	}
}

static enum __test_result
__test_run_case(const struct __test_callback *callback)
{
	if (setjmp(__test_skip_point))
		return __TEST_SKIPPED;
	__test_invoke(callback);
	return __TEST_PASSED;
}

static _Noreturn void __test_run_worker(struct __test_case *first)
{
	__test_worker_pid = getpid();
	__test_invoke(&__test_setup);
	for (struct __test_case *test = first; test; test = test->next) {
		__test_progress->cursor = test->index;
		enum __test_result result = __test_run_case(&test->callback);
		__test_progress->results[test->index] = result;
	}
	__test_progress->cursor = __TEST_TEARDOWN;
	__test_invoke(&__test_teardown);
	__test_progress->cursor = __TEST_DONE;
	_exit(EXIT_SUCCESS);
}

static int __test_wait(pid_t pid, int *status)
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
 * Waits for the child process `pid` and returns whether it succeeded.
 *
 * Returns true only if the child exited with `EXIT_SUCCESS`.
 * Returns false if it exited with another status, was killed by a signal,
 * or could not be reaped.
 * Passing `pid <= 0`, as after a failed `fork()`,
 * returns false without waiting for an unrelated child.
 *
 * Check the result with `ASSERT`.
 * If the child changes a shared setting,
 * save the result and restore the setting before asserting.
 * To check for a specific signal or exit code,
 * use `waitpid()` with `ASSERT_RES` instead.
 *
 * # Example
 *
 * ```c
 * pid_t pid = ASSERT_SUCC(fork());
 * if (pid == 0) {
 *     ASSERT_RES(setsid(), _ret == getpid());
 *     _exit(EXIT_SUCCESS);
 * }
 * ASSERT(wait_for_child_success(pid));
 * ```
 */
static inline bool wait_for_child_success(pid_t pid)
{
	int status;
	return pid > 0 && __test_wait(pid, &status) == 0 && WIFEXITED(status) &&
	       WEXITSTATUS(status) == EXIT_SUCCESS;
}

static struct __test_case *__test_recover(struct __test_case *first, int cursor,
					  int status)
{
	const char *name;
	struct __test_case *next = NULL;

	if (cursor >= first->index && cursor < __test_count) {
		while (first->index < cursor)
			first = first->next;
		name = first->callback.name;
		next = first->next;
		if (__test_progress->results[cursor] == __TEST_NOT_RUN)
			__test_progress->results[cursor] = __TEST_FAILED;
		else
			fprintf(stderr,
				"%s: worker died after committing result\n",
				name);
	} else if (cursor == __TEST_SETUP || cursor == __TEST_SKIP_REMAINING) {
		name = __test_setup.name ? __test_setup.name : "setup";
	} else if (cursor == __TEST_TEARDOWN || cursor == __TEST_DONE) {
		name = __test_teardown.name ? __test_teardown.name : "teardown";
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

static void __test_summary(void)
{
	static const char *const names[] = {
		[__TEST_NOT_RUN] = "not run",
		[__TEST_PASSED] = "passed",
		[__TEST_FAILED] = "failed",
		[__TEST_SKIPPED] = "skipped",
	};
	int counts[sizeof(names) / sizeof(names[0])] = { 0 };

	for (struct __test_case *test = __test_head; test; test = test->next) {
		int result = __test_progress->results[test->index];
		counts[result]++;
		fprintf(stderr, "%s: %s\n", test->callback.name, names[result]);
	}
	fprintf(stderr,
		"summary: %d passed, %d failed, %d skipped, %d not run\n",
		counts[__TEST_PASSED], counts[__TEST_FAILED],
		counts[__TEST_SKIPPED], counts[__TEST_NOT_RUN]);
}

static int __test_init_progress(void)
{
	size_t size =
		sizeof(*__test_progress) + __test_count * sizeof(atomic_int);
	__test_progress = mmap(NULL, size, PROT_READ | PROT_WRITE,
			       MAP_SHARED | MAP_ANONYMOUS, -1, 0);
	if (__test_progress == MAP_FAILED) {
		perror("mmap test progress");
		return -1;
	}
	atomic_init(&__test_progress->cursor, __TEST_SETUP);
	for (int i = 0; i < __test_count; i++)
		atomic_init(&__test_progress->results[i], __TEST_NOT_RUN);
	return 0;
}

int main(void)
{
	if (!__test_head) {
		fputs("no test cases registered\n", stderr);
		__test_summary();
		return EXIT_SUCCESS;
	}

	/* With `SIGCHLD` ignored, the kernel can reap workers before we do. */
	if (signal(SIGCHLD, SIG_DFL) == SIG_ERR) {
		perror("reset SIGCHLD");
		return EXIT_FAILURE;
	}
	if (__test_init_progress() < 0)
		return EXIT_FAILURE;

	bool failed = false;
	struct __test_case *first = __test_head;
	while (first) {
		pid_t worker = fork();
		if (worker < 0) {
			perror("fork test worker");
			failed = true;
			break;
		}
		if (worker == 0)
			__test_run_worker(first);

		int status;
		if (__test_wait(worker, &status) < 0) {
			perror("waitpid test worker");
			/* The worker may still be updating the results. */
			return EXIT_FAILURE;
		}

		int cursor = __test_progress->cursor;
		bool skip_remaining = cursor == __TEST_SKIP_REMAINING;
		if (skip_remaining) {
			for (struct __test_case *test = first; test;
			     test = test->next)
				__test_progress->results[test->index] =
					__TEST_SKIPPED;
		}
		if (WIFEXITED(status) && WEXITSTATUS(status) == EXIT_SUCCESS &&
		    (cursor == __TEST_DONE || skip_remaining))
			break;

		failed = true;
		first = __test_recover(first, cursor, status);
		__test_progress->cursor = __TEST_SETUP;
	}

	__test_summary();
	return failed ? EXIT_FAILURE : EXIT_SUCCESS;
}

#endif /* REGRESSION_TEST_H */
