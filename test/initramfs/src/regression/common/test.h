/* SPDX-License-Identifier: MPL-2.0 */

#ifndef REGRESSION_TEST_H
#define REGRESSION_TEST_H

/**
 * A framework for writing C regression tests.
 *
 * A test program is a C source file that includes this header
 * and defines test cases with `FN_TEST`.
 * The header provides `main()`, which runs the cases and reports the results.
 *
 * # Example
 *
 * This program tests reads and writes on a file that its two cases share.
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
 * - `SKIP_ALL` skips every remaining case from the setup.
 *
 * Child processes:
 *
 * - `wait_for_child_success()` reaps a child and checks that it succeeded.
 * - `die_with_worker()` and `die_with_parent()`
 *   keep a child from outliving a failed test.
 *
 * # What happens when a case fails
 *
 * The setup, cases, and teardown run in a child process called the _worker_.
 * A failed assertion, crash, or unexpected exit (even `exit(0)`) in the worker
 * ends the worker and fails the current case.
 * If the worker died during a case and more cases remain,
 * the framework starts a new worker,
 * which repeats the setup and continues with the next case.
 * If the first case in the example fails, the program runs as follows:
 *
 * ```text
 * Worker 1: open_file -> read_returns_written_data (fails)
 * Worker 2: open_file -> negative_offset_is_rejected -> remove_file
 * ```
 *
 * The failed case is not retried,
 * and the teardown does not run in the dead worker.
 *
 * The new worker does not inherit memory or file descriptors from the old one,
 * so globals have their initial values again.
 * Changes outside the old worker persist, including files, mounts,
 * system settings, and child processes that are still running.
 * The framework does not roll back those external changes;
 * if a test modifies shared system settings, devices, or disk images
 * that later tests rely on, restore them before asserting
 * or isolate the failure in a child process.
 *
 * # Rules for test authors
 *
 * The first two rules make it possible to continue after a failure.
 * Breaking them goes unnoticed while every case passes,
 * until one failure causes others or prevents later cases from running.
 *
 * 1. **Make each case independent.**
 *    A case must pass right after the setup, without the cases before it.
 *    If one step needs the result of another, put both in the same case.
 *
 * 2. **Make the setup repeatable.**
 *    It must succeed even if a previous worker died without cleaning up.
 *    For example, open files with `O_CREAT | O_TRUNC`,
 *    or unlink a Unix socket's path (ignoring `ENOENT`) before `bind()`.
 *    For a private temporary file with no pathname to clean up,
 *    use `mkstemp()` and `unlink()` it right away.
 *
 * 3. **Restore the process state that a case changes.**
 *    Cases normally share one worker,
 *    so a changed working directory, signal handler, or credential
 *    affects the cases that follow.
 *    If a change to the process state cannot be undone,
 *    make it in a child process.
 *
 * 4. **End every child process explicitly.**
 *    After `fork()`, a child should call `_exit()`,
 *    or replace itself with `execve()`
 *    (falling back to `_exit()` if `execve()` fails);
 *    avoid `exit()`, which flushes inherited `FILE` streams.
 *    The framework aborts a child that returns from a case or hook
 *    and marks the run failed.
 *
 * 5. **Wait for child processes and threads before the case ends.**
 *    Before returning or skipping, join any threads that the case started
 *    and check the exit status of each child,
 *    because a failed assertion in a child does not fail the case by itself.
 *    Children created by the setup can be reaped in the teardown instead,
 *    with `die_with_worker()` so they do not outlive a failed worker.
 *
 * # Results
 *
 * Normally, the program prints each case's result and a summary to `stderr`:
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
 * The program exits with zero only if no case, setup, or teardown failed
 * and the framework itself encountered no error.
 * Skipped cases do not count as failures.
 */

#include <setjmp.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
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

// Disable buffering before other constructors write to either stream.
// A worker can abort or call `_exit()` without flushing its output.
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

// Increasing constructor priorities preserve case order across the file.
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
 * # Examples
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

// Each hook has a single slot so that defining it twice is a compile-time
// error even when the two definitions use different names.
#define __TEST_HOOK(slot, name)                                              \
	static void slot##_##name(void);                                     \
	static const struct __test_callback slot = { #name, slot##_##name }; \
	static void slot##_##name(void)

/**
 * Defines the optional setup hook `name` that prepares shared test state.
 *
 * Follow this macro with the body of the setup.
 * `name` must be a valid C identifier and appears in failure diagnostics.
 * A program can define at most one setup, anywhere at file scope.
 *
 * The setup runs before the first case,
 * and again each time the framework starts a new worker after a failed case.
 * It must therefore tolerate anything that an earlier worker left behind.
 * Neither the setup nor the teardown runs if the program defines no `FN_TEST`.
 *
 * If the setup fails, the framework stops without retrying it
 * and reports the remaining cases as `not run`.
 * If a prerequisite is missing, call `SKIP_ALL` instead of failing.
 *
 * # Examples
 *
 * ```c
 * FN_BEFORE_ALL(prepare_socket_path)
 * {
 *     // A dead worker may have left the socket path behind.
 *     ASSERT(unlink(SOCK_PATH) == 0 || errno == ENOENT);
 * }
 * ```
 */
#define FN_BEFORE_ALL(name) __TEST_HOOK(__test_setup, name)

/**
 * Defines the optional teardown hook `name` that releases shared test state.
 *
 * Follow this macro with the body of the teardown.
 * `name` must be a valid C identifier and appears in failure diagnostics.
 * A program can define at most one teardown, anywhere at file scope.
 *
 * The teardown runs after the last case returns or skips.
 * It does not run if the setup or the last case fails,
 * or if the setup calls `SKIP_ALL`,
 * so it cannot be relied on to undo changes that outlive the program.
 *
 * If the teardown fails, the program exits with a nonzero status,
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

// `main()` acts as a supervisor:
// it forks the worker, waits for it,
// and starts a new worker
// if the worker dies during a case with cases remaining.
// This record lives in shared memory so progress survives the worker's death.
//
// `cursor` holds the index of the running case or a negative stage.
// It is set before a case starts,
// whereas the worker writes `results` only after the case returns or skips.
// A dead worker whose `cursor` names a case without a stored result
// therefore died in that case, even if it called `exit(0)`.
// If the worker dies after storing a result,
// the supervisor preserves that result and still fails the run.
// A child can abort without killing the worker,
// so its framework errors must survive independently of the case results.
struct __test_progress {
	atomic_int cursor;
	atomic_int framework_error;
	atomic_int results[];
};

_Static_assert(ATOMIC_INT_LOCK_FREE == 2,
	       "lock-free updates avoid deadlock if a worker dies mid-write");

static struct __test_progress *__test_progress;
static pid_t __test_worker_pid;
static long __test_worker_tid;
static jmp_buf __test_skip_point;

/**
 * Requests `SIGKILL` for the calling child when its parent dies.
 *
 * Call this function in a child before it waits for its parent.
 * Otherwise, if an assertion fails in the parent,
 * the child may wait forever.
 *
 * `parent` is the parent's PID, which the parent must obtain before `fork()`.
 * Aborts the calling child if setting the signal fails.
 * If the parent has already died, the child exits immediately.
 * If the parent is the worker, use `die_with_worker()` instead.
 *
 * # Limitations
 *
 * - On Linux, the signal is sent when the _thread_ that created the child
 *   exits, even if the rest of the parent process is still running.
 * - Changing the effective or filesystem UID or GID cancels the effect.
 *   Call this function after such a change.
 * - The setting is not inherited across `fork()`;
 *   a grandchild must call this function with its own parent's PID.
 * - This function cannot be used when the child cannot see `parent`
 *   in its PID namespace,
 *   such as in the first process of a new PID namespace.
 *
 * For more details, see
 * <https://man7.org/linux/man-pages/man2/PR_SET_PDEATHSIG.2const.html>.
 */
static inline void die_with_parent(pid_t parent)
{
	ASSERT_SUCC(prctl(PR_SET_PDEATHSIG, SIGKILL));
	// The parent could have died before `prctl()` took effect.
	if (getppid() != parent)
		_exit(EXIT_FAILURE);
}

/**
 * Requests `SIGKILL` for the calling child when the worker dies.
 *
 * Call this function in a direct child of the worker
 * before the child waits for the worker.
 * A grandchild should call `die_with_parent()` with its own parent's PID.
 * This function has all the same limitations as `die_with_parent()`.
 *
 * # Examples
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
	int saved_errno = errno;
	if (getpid() != __test_worker_pid ||
	    syscall(SYS_gettid) != __test_worker_tid) {
		// A constructor can call this before progress is allocated.
		if (__test_progress)
			__test_progress->framework_error = 1;
		fprintf(stderr,
			"%s:%d: %s: skip outside the worker's main thread\n",
			file, line, __test_current_name);
		abort();
	}

	struct __test_progress *progress = __test_progress;
	if (progress &&
	    (all ? progress->cursor == __TEST_SETUP : progress->cursor >= 0)) {
		errno = saved_errno;
		return;
	}

	if (progress)
		progress->framework_error = 1;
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

#define __TEST_SKIP_IF(all, cond, ...)                              \
	do {                                                        \
		__test_check_skip(all, __FILE__, __LINE__);         \
		if (cond) {                                         \
			fprintf(stderr, __VA_ARGS__);               \
			fputc('\n', stderr);                        \
			__test_check_skip(all, __FILE__, __LINE__); \
			__test_skip(all);                           \
		}                                                   \
	} while (0)

/**
 * Skips the current test case if `cond` is true.
 *
 * Use this macro when the environment lacks something that the case needs,
 * such as a CPU feature or a privilege.
 * Do not use it to skip a case because an earlier case did not run.
 *
 * The skip takes effect immediately, even inside a helper function,
 * so cleanup code after a helper call does not run.
 * The next case runs without repeating the setup.
 * Release the resources of the case before skipping.
 *
 * Call this macro only in a test case on the worker's main thread.
 * Calling it in a child process, another thread, or outside a case
 * aborts the calling process and marks the run failed,
 * even when `cond` is false.
 * To skip from the setup, use `SKIP_ALL`.
 *
 * # Examples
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
 * Skips all remaining test cases and ends the program.
 *
 * Use this macro in the setup when the whole program lacks a prerequisite,
 * such as a device.
 * The arguments are a `printf()` format string and its values,
 * which should explain what is missing.
 *
 * The teardown does not run,
 * so release any external resources before skipping.
 * If a case failed before the setup ran again,
 * the program still exits with a nonzero status.
 *
 * Call this macro only in the setup on the worker's main thread.
 * Calling it in a child process, another thread, or outside the setup
 * aborts the calling process and marks the run failed.
 * To skip a single case, use `SKIP_TEST_IF`.
 *
 * # Examples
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
	if (!callback->run)
		return;

	__test_current_name = callback->name;
	callback->run();
	if (getpid() != __test_worker_pid ||
	    syscall(SYS_gettid) != __test_worker_tid) {
		if (__test_progress)
			__test_progress->framework_error = 1;
		fprintf(stderr, "%s: child returned to the test runner\n",
			__test_current_name);
		abort();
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
	__test_worker_tid = syscall(SYS_gettid);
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
 * Check the result, usually with `ASSERT`.
 * To check for a specific signal or exit status,
 * use `waitpid()` with `ASSERT_RES` instead.
 *
 * # Examples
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
	size_t size = sizeof(*__test_progress) +
		      (size_t)__test_count * sizeof(atomic_int);
	__test_progress = mmap(NULL, size, PROT_READ | PROT_WRITE,
			       MAP_SHARED | MAP_ANONYMOUS, -1, 0);
	if (__test_progress == MAP_FAILED) {
		__test_progress = NULL;
		perror("mmap test progress");
		return -1;
	}
	atomic_init(&__test_progress->cursor, __TEST_SETUP);
	atomic_init(&__test_progress->framework_error, 0);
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

	// With `SIGCHLD` ignored, the kernel can reap workers before we do.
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
			// The worker may still be updating the results.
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

	if (__test_progress->framework_error != 0)
		failed = true;
	__test_summary();
	return failed ? EXIT_FAILURE : EXIT_SUCCESS;
}

#endif /* REGRESSION_TEST_H */
