/* SPDX-License-Identifier: MPL-2.0 */

#ifndef REGRESSION_ASSERT_H
#define REGRESSION_ASSERT_H

/**
 * Assertions for C regression tests.
 *
 * Include `common/test.h` to use these assertions in a test case.
 * They remain active even when `NDEBUG` is defined.
 * A failed assertion prints the expression and its source location,
 * then aborts the calling process,
 * so the code after an assertion can rely on what it checked.
 * For `ASSERT_SUCC`, `ASSERT_RES`, and `ASSERT_ERRNO`, the diagnostic
 * also includes the return value and `errno` captured after the call.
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
 * ASSERT(mmap(NULL, 0, PROT_READ, MAP_PRIVATE, fd, 0) == MAP_FAILED &&
 *        errno == EINVAL);
 *
 * // `ASSERT_SUCC` would accept these errors because they are positive.
 * ASSERT(pthread_join(thread, NULL) == 0);
 * ```
 *
 * `ASSERT_SUCC`, `ASSERT_RES`, and `ASSERT_ERRNO` evaluate `expr` once
 * and return its value with its original type.
 * The result must be a signed integer;
 * pointers, unsigned integers, and `bool` are rejected at compile time.
 * These three macros clear `errno` before evaluating `expr` and restore
 * the `errno` captured after it, even if a predicate changes `errno`.
 * A successful call need not leave `errno` at zero.
 *
 * # Failures in threads and child processes
 *
 * - In a thread, a failure aborts the whole process.
 * - In a child process, a failure aborts only the child.
 *   The parent must check the child's exit status,
 *   or the failure goes unnoticed.
 *
 * # Programs with their own `main()`
 *
 * Include `common/assert.h` directly only in a program that defines its own
 * `main()`, such as an `execve()` target that inspects its own PID or
 * session-leader identity, reads `argc`/`argv`, or must avoid the extra
 * worker `fork()` in `test.h`.
 *
 * For example, when the caller calls `setsid()` before `execve()`,
 * a helper in `regression/process/execve/` can verify in that process
 * that it is still the session leader:
 *
 * ```c
 * #include <unistd.h>
 *
 * #include "../../common/assert.h"
 *
 * int main(void)
 * {
 *     ASSERT_RES(getsid(0), _ret == getpid());
 *     return 0;
 * }
 * ```
 */

#include <errno.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>

static const char *__test_current_name = "main";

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
	fprintf(stderr,
		"%s:%d: %s: assertion failed: %s (result=%jd, errno=%d)\n",
		file, line, __test_current_name, expression, result, error);
	abort();
}

/**
 * Evaluates `condition` once and asserts that it is true.
 *
 * Use this macro for plain conditions
 * and for operations that the other assertions do not support,
 * such as those returning pointers, unsigned integers, or error numbers.
 *
 * # Examples
 *
 * ```c
 * ASSERT(strcmp(buf, "hello") == 0);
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
 * Any nonnegative value passes, including `0` from a `read()` at end of file
 * and the byte count of a partial `write()`.
 * Use `ASSERT_RES` if the test depends on the exact value.
 *
 * # Example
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
 * A negative result fails the assertion without evaluating `pred`.
 * Otherwise, `pred` runs once with the result available as the read-only
 * variable `_ret` and can also inspect any output that `expr` produced.
 * Check the count before inspecting an output buffer.
 * To check for an expected failure, use `ASSERT_ERRNO` instead.
 *
 * # Examples
 *
 * ```c
 * // Check the return value.
 * ASSERT_RES(read(fd, buf, 8), _ret == 8);
 *
 * // Check the return value and the output together.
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
 * Evaluates `expected` once before clearing `errno` and evaluating `expr`.
 * Passes only if `expr` returns `-1` and sets `errno` to `expected`.
 * For functions that report failure in another way,
 * such as `mmap()` returning `MAP_FAILED`, use `ASSERT`.
 *
 * # Example
 *
 * ```c
 * ASSERT_ERRNO(read(-1, buf, 8), EBADF);
 * ```
 */
#define ASSERT_ERRNO(expr, expected)                         \
	__TEST_ERRNO((expr), (expected),                     \
		     __TEST_UNIQUE_VAR(result, __COUNTER__), \
		     __TEST_UNIQUE_VAR(error, __COUNTER__),  \
		     __TEST_UNIQUE_VAR(wanted, __COUNTER__), \
		     #expr " == -1 && errno == " #expected)

/*
 * Give each temporary a unique name so that nested assertions
 * do not hide variables used by the caller's expression or predicate.
 */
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

/*
 * Save `errno` before the predicate can overwrite it.
 * Report the operation's `errno` on failure and restore it on success.
 */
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
