/* SPDX-License-Identifier: MPL-2.0 */

#ifndef ASTER_REGRESSION_ASSERTIONS_H
#define ASTER_REGRESSION_ASSERTIONS_H

/**
 * Fatal assertions for C regression tests.
 *
 * Tests using `common/test.h` already have these macros. Include this header
 * directly to use them in a program with its own `main()` without starting
 * a test worker.
 *
 * All assertions remain active when `NDEBUG` is defined. On failure they
 * report the expression and its source location, then call `abort()` in
 * the calling process. If a child fails an assertion, its parent must
 * check the child's exit status to detect the failure.
 *
 * # Example
 *
 * If the caller set `FD_CLOEXEC` on file descriptor 100, an exec target
 * in `regression/process/execve/` can check that `execve()` closed it.
 *
 * ```c
 * #include <errno.h>
 * #include <fcntl.h>
 *
 * #include "../../common/assertions.h"
 *
 * int main(void)
 * {
 *     ASSERT_ERRNO(fcntl(100, F_GETFD), EBADF);
 *     return 0;
 * }
 * ```
 */

#include <errno.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>

static const char *aster_test_current_name = "main";

static _Noreturn inline void aster_test_fail(const char *file, int line,
					     const char *expression,
					     intmax_t result, int error)
{
	fprintf(stderr,
		"%s:%d: %s: assertion failed: %s (result=%jd, errno=%d)\n",
		file, line, aster_test_current_name, expression, result, error);
	abort();
}

/**
 * Asserts that `condition` is true.
 *
 * Evaluates `condition` exactly once. Use an explicit condition for pointers,
 * unsigned results, or functions that return positive error numbers.
 *
 * # Examples
 *
 * ```c
 * ASSERT(mapping != MAP_FAILED);
 * ASSERT(pthread_join(thread, NULL) == 0);
 * ```
 */
#define ASSERT(condition)                                                  \
	do {                                                               \
		if (!(condition))                                          \
			aster_test_fail(__FILE__, __LINE__, #condition, 0, \
					errno);                            \
	} while (0)

/**
 * Asserts that `expr` returns a nonnegative signed integer.
 *
 * Clears `errno`, evaluates `expr` once, and captures `errno` immediately
 * afterward. Returns the result with its original type and preserves the
 * captured `errno`. A successful call need not leave `errno` equal to zero.
 *
 * # Example
 *
 * ```c
 * int fd = ASSERT_SUCC(open(path, O_RDONLY));
 * ```
 */
#define ASSERT_SUCC(expr)                                             \
	ASTER_TEST_SUCC((expr), ASTER_TEST_NAME(result, __COUNTER__), \
			#expr " >= 0")

/**
 * Asserts that `expr` succeeds and its result satisfies `pred`.
 *
 * Evaluates `expr` once, as in `ASSERT_SUCC`. A negative result fails the
 * assertion without evaluating `pred`. Otherwise, `pred` is evaluated once
 * with the signed result available as the read-only variable `_ret`.
 *
 * Returns the result with its original type and restores the `errno`
 * captured after `expr`, even if `pred` changes it.
 *
 * # Example
 *
 * ```c
 * ssize_t count = ASSERT_RES(read(fd, buffer, 8), _ret == 8);
 * ```
 */
#define ASSERT_RES(expr, pred)                                               \
	ASTER_TEST_RES((expr), (pred), ASTER_TEST_NAME(result, __COUNTER__), \
		       #expr " >= 0 && (" #pred ")")

/**
 * Asserts that `expr` returns `-1` and sets `errno` to `expected`.
 *
 * Evaluates `expected` once, then clears `errno` and evaluates `expr` once.
 * Both the signed return value and the error number must match. Returns
 * the result with its original type and preserves the captured `errno`.
 *
 * # Example
 *
 * ```c
 * ASSERT_ERRNO(read(-1, buffer, 8), EBADF);
 * ```
 */
#define ASSERT_ERRNO(expr, expected)                           \
	ASTER_TEST_ERRNO((expr), (expected),                   \
			 ASTER_TEST_NAME(result, __COUNTER__), \
			 ASTER_TEST_NAME(error, __COUNTER__),  \
			 ASTER_TEST_NAME(wanted, __COUNTER__), \
			 #expr " == -1 && errno == " #expected)

/* Keep the caller's names visible in nested expressions and predicates. */
#define ASTER_TEST_NAME_(prefix, id) aster_test_##prefix##_##id
#define ASTER_TEST_NAME(prefix, id) ASTER_TEST_NAME_(prefix, id)

#define ASTER_TEST_IS_SIGNED(expr) \
	_Generic((expr),           \
		signed char: 1,    \
		short: 1,          \
		int: 1,            \
		long: 1,           \
		long long: 1,      \
		default: 0)

/* Preserve the original signed type and the call's errno, even if a
 * predicate makes another call. */
#define ASTER_TEST_CALL(expr, result, error, condition, description)     \
	({                                                               \
		_Static_assert(ASTER_TEST_IS_SIGNED(expr),               \
			       "expected a signed integer");             \
		errno = 0;                                               \
		const __auto_type result = (expr);                       \
		const int error = errno;                                 \
		if (!(condition))                                        \
			aster_test_fail(__FILE__, __LINE__, description, \
					result, error);                  \
		errno = error;                                           \
		result;                                                  \
	})

#define ASTER_TEST_SUCC(expr, result, description)                         \
	ASTER_TEST_CALL(expr, result, ASTER_TEST_NAME(error, __COUNTER__), \
			result >= 0, description)

#define ASTER_TEST_RES(expr, pred, result, description)                    \
	ASTER_TEST_CALL(expr, result, ASTER_TEST_NAME(error, __COUNTER__), \
			result >= 0 && ({                                  \
				const __auto_type _ret                     \
					__attribute__((unused)) = result;  \
				!!(pred);                                  \
			}),                                                \
			description)

#define ASTER_TEST_ERRNO(expr, expected, result, error, wanted, description)   \
	({                                                                     \
		const int wanted = (expected);                                 \
		ASTER_TEST_CALL(expr, result, error,                           \
				result == -1 && error == wanted, description); \
	})

#endif /* ASTER_REGRESSION_ASSERTIONS_H */
