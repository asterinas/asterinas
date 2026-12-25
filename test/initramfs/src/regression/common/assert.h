/* SPDX-License-Identifier: MPL-2.0 */

#ifndef REGRESSION_ASSERT_H
#define REGRESSION_ASSERT_H

/**
 * Assertions for C regression tests.
 *
 * These assertions remain active even when `NDEBUG` is defined.
 * A failed assertion prints the expression and its source location to `stderr`
 * (plus the return value and `errno` for `ASSERT_SUCC`, `ASSERT_RES`,
 * and `ASSERT_ERRNO`), then aborts the calling process,
 * so the code after an assertion can rely on what it checked.
 *
 * # Choosing an assertion
 *
 * The right macro depends on how the operation reports success or failure.
 *
 * `ASSERT_SUCC(expr)`: The operation returns any value `>= 0`.
 *
 * ```c
 * int fd = ASSERT_SUCC(open(path, O_RDONLY));
 * ```
 *
 * `ASSERT_RES(expr, pred)`: The operation returns a value `>= 0`,
 * and that value (`_ret`) or the operation's output must also be checked.
 *
 * ```c
 * ASSERT_RES(read(fd, buf, 1), _ret == 1 && buf[0] == 'x');
 * ```
 *
 * `ASSERT_ERRNO(expr, expected)`: The operation returns `-1` and sets `errno`.
 *
 * ```c
 * ASSERT_ERRNO(read(-1, buf, 1), EBADF);
 * ```
 *
 * `ASSERT(condition)`: Anything else.
 * This includes plain conditions, functions that return pointers,
 * and functions that return an error number instead of setting `errno`.
 *
 * ```c
 * ASSERT(strcmp(buf, "hello") == 0);
 *
 * errno = 0;
 * ASSERT(mmap(NULL, 0, PROT_READ, MAP_PRIVATE, fd, 0) == MAP_FAILED &&
 *        errno == EINVAL);
 *
 * // `ASSERT_SUCC` would accept a positive error number as success.
 * ASSERT(pthread_join(thread, NULL) == 0);
 * ```
 *
 * # Return values and `errno`
 *
 * `ASSERT` is a statement;
 * it does not return a value and does not clear or restore `errno`.
 * For calls that can succeed with a negative result,
 * such as `getpriority()` or `ptrace(PTRACE_PEEK*)`,
 * clear `errno` first and check it explicitly with `ASSERT`
 * instead of using `ASSERT_SUCC` or `ASSERT_RES`.
 *
 * `ASSERT_SUCC`, `ASSERT_RES`, and `ASSERT_ERRNO` evaluate `expr` once
 * and return its value with its original type.
 * The result must be a signed integer;
 * plain `char`, `bool`, unsigned integers, pointers, and floating-point values
 * are rejected at compile time.
 *
 * These three macros clear `errno` before evaluating `expr`
 * and restore the `errno` captured after it,
 * even if an `ASSERT_RES` predicate modifies `errno`.
 * A successful call need not leave `errno` at zero.
 * Pass the call expression itself rather than a saved return value,
 * because clearing `errno` before `expr` discards an earlier call's `errno`.
 *
 * # Failures in test cases, threads, and child processes
 *
 * - In a test case or hook run by `test.h`, a failure ends the test
 *   worker and fails the running case or hook; see `test.h`.
 * - In a thread, a failure aborts the whole process.
 * - In a child process, a failure aborts only the child.
 *   The parent must check the child's exit status,
 *   or the failure goes unnoticed.
 *
 * # Including this header
 *
 * Test programs should include `test.h`, which includes this header.
 *
 * Include this header directly only in a program that defines its own `main()`,
 * typically a helper that a test case starts with `execve()`.
 * For example, when a test calls `setsid()` before `execve()`,
 * the helper must run its check in the `execve()` process itself,
 * whereas `test.h` would fork a worker child that is no longer
 * the session leader:
 *
 * ```c
 * #include <stdlib.h>
 * #include <unistd.h>
 *
 * #include "../../common/assert.h"
 *
 * int main(void)
 * {
 *     ASSERT_RES(getsid(0), _ret == getpid());
 *     return EXIT_SUCCESS;
 * }
 * ```
 */

#include <errno.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static const char *__test_current_name __attribute__((unused)) = "main";

static _Noreturn inline void __test_fail(const char *file, int line,
					 const char *expression)
{
	fprintf(stderr, "%s:%d: %s: assertion failed: %s\n", file, line,
		__test_current_name, expression);
	abort();
}

static _Noreturn inline void __test_fail_call(const char *file, int line,
					      const char *expression,
					      intmax_t result, int error)
{
	if (error != 0)
		fprintf(stderr,
			"%s:%d: %s: assertion failed: %s (result=%jd, errno=%d: %s)\n",
			file, line, __test_current_name, expression, result,
			error, strerror(error));
	else
		fprintf(stderr,
			"%s:%d: %s: assertion failed: %s (result=%jd, errno=0)\n",
			file, line, __test_current_name, expression, result);
	abort();
}

/**
 * Asserts that `condition` is true.
 *
 * Evaluates `condition` once.
 * Use this macro for plain conditions
 * and for operations that the other assertions do not support,
 * such as those returning pointers, unsigned integers, or error numbers.
 *
 * # Examples
 *
 * ```c
 * void *addr =
 *     mmap(NULL, 4096, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
 * ASSERT(addr != MAP_FAILED);
 * ASSERT(geteuid() == 0);
 * ASSERT(pthread_create(&thread, NULL, thread_fn, NULL) == 0);
 * ```
 */
#define ASSERT(condition)                                            \
	do {                                                         \
		if (!(condition))                                    \
			__test_fail(__FILE__, __LINE__, #condition); \
	} while (0)

/**
 * Asserts that `expr` succeeds, that is, returns a value `>= 0`.
 *
 * Returns the signed result of `expr`;
 * see "Return values and `errno`" at the top of this file.
 * Any nonnegative value passes, including `0` from a `read()` at end of file
 * and the byte count of a partial `write()`.
 * Use `ASSERT_RES` if the test depends on the exact value.
 *
 * # Examples
 *
 * ```c
 * int fd = ASSERT_SUCC(open(path, O_RDONLY));
 * ASSERT_SUCC(close(fd));
 * ```
 */
#define ASSERT_SUCC(expr)                                           \
	__TEST_SUCC((expr), __TEST_UNIQUE_VAR(result, __COUNTER__), \
		    #expr " >= 0")

/**
 * Asserts that `expr` succeeds and that `pred` is true.
 *
 * Returns the signed result of `expr`;
 * see "Return values and `errno`" at the top of this file.
 * `pred` is evaluated once, and only if `expr` returns a value `>= 0`.
 * Within `pred`, the result is available as the read-only variable `_ret`,
 * and `pred` can also inspect any output that `expr` produced.
 * To check for an expected failure, use `ASSERT_ERRNO` instead.
 *
 * # Examples
 *
 * ```c
 * // Check the return value and keep it.
 * int flags = ASSERT_RES(fcntl(fd, F_GETFL), (_ret & O_NONBLOCK) == 0);
 * ASSERT_SUCC(fcntl(fd, F_SETFL, flags | O_NONBLOCK));
 *
 * // Check the return value and an output parameter together.
 * ASSERT_RES(waitpid(pid, &status, 0),
 *            _ret == pid && WIFSIGNALED(status) &&
 *                    WTERMSIG(status) == SIGKILL);
 * ```
 */
#define ASSERT_RES(expr, pred)                                             \
	__TEST_RES((expr), (pred), __TEST_UNIQUE_VAR(result, __COUNTER__), \
		   #expr " >= 0 && (" #pred ")")

/**
 * Asserts that `expr` fails with the error number `expected`.
 *
 * Passes only if `expr` returns `-1` and sets `errno` to `expected`.
 * Evaluates `expected` once, then clears `errno` and evaluates `expr` once.
 * Returns the signed result of `expr`;
 * see "Return values and `errno`" at the top of this file.
 * For functions that report failure in another way,
 * such as `mmap()` returning `MAP_FAILED`, use `ASSERT`.
 *
 * # Examples
 *
 * ```c
 * ASSERT_ERRNO(read(-1, buf, 1), EBADF);
 * ```
 */
#define ASSERT_ERRNO(expr, expected)                         \
	__TEST_ERRNO((expr), (expected),                     \
		     __TEST_UNIQUE_VAR(result, __COUNTER__), \
		     __TEST_UNIQUE_VAR(error, __COUNTER__),  \
		     __TEST_UNIQUE_VAR(wanted, __COUNTER__), \
		     #expr " == -1 && errno == " #expected)

// Give each temporary a unique name so that nested assertions
// do not hide variables used by the caller's expression or predicate
// (except `_ret`, which a nested `ASSERT_RES` rebinds).
#define __TEST_UNIQUE_VAR_(prefix, id) __test_##prefix##_##id
#define __TEST_UNIQUE_VAR(prefix, id) __TEST_UNIQUE_VAR_(prefix, id)

#define __TEST_IS_SIGNED(expr)  \
	_Generic((expr),        \
		signed char: 1, \
		short: 1,       \
		int: 1,         \
		long: 1,        \
		long long: 1,   \
		default: 0)

// Save `errno` before the predicate can overwrite it.
// Report the operation's `errno` on failure and restore it on success.
#define __TEST_CALL(expr, result, error, condition, description)          \
	({                                                                \
		_Static_assert(__TEST_IS_SIGNED(expr),                    \
			       "expected a signed integer");              \
		errno = 0;                                                \
		const __auto_type result = (expr);                        \
		const int error = errno;                                  \
		if (!(condition))                                         \
			__test_fail_call(__FILE__, __LINE__, description, \
					 result, error);                  \
		errno = error;                                            \
		result;                                                   \
	})

#define __TEST_SUCC(expr, result, description)                           \
	__TEST_CALL(expr, result, __TEST_UNIQUE_VAR(error, __COUNTER__), \
		    result >= 0, description)

#define __TEST_RES(expr, pred, result, description)                      \
	__TEST_CALL(expr, result, __TEST_UNIQUE_VAR(error, __COUNTER__), \
		    result >= 0 && ({                                    \
			    const __auto_type _ret                       \
				    __attribute__((unused)) = result;    \
			    !!(pred);                                    \
		    }),                                                  \
		    description)

#define __TEST_ERRNO(expr, expected, result, error, wanted, description)   \
	({                                                                 \
		const int wanted = (expected);                             \
		__TEST_CALL(expr, result, error,                           \
			    result == -1 && error == wanted, description); \
	})

#endif /* REGRESSION_ASSERT_H */
