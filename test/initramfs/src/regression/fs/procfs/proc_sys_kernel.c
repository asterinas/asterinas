// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/by_subsystem/capability.h"
#include "../../common/test.h"

#define ARRAY_SIZE(array) (sizeof(array) / sizeof((array)[0]))
#define UTS_FIELD_LEN 65

static void read_file_checked(const char *path, char *buf, size_t buf_len)
{
	int fd = ASSERT_SUCC(open(path, O_RDONLY));
	ssize_t read_len = ASSERT_SUCC(read(fd, buf, buf_len - 1));

	buf[read_len] = '\0';
	ASSERT_SUCC(close(fd));
}

static ssize_t write_file_len(const char *path, const char *buf, size_t buf_len)
{
	int fd = open(path, O_WRONLY);

	if (fd < 0) {
		return -1;
	}

	ssize_t written = write(fd, buf, buf_len);
	int saved_errno = errno;

	if (close(fd) < 0 && written >= 0) {
		return -1;
	}

	errno = saved_errno;
	return written;
}

static ssize_t write_file(const char *path, const char *buf)
{
	return write_file_len(path, buf, strlen(buf));
}

static int proc_field_matches(const char *path, const char *field)
{
	char expected[UTS_FIELD_LEN + 1];
	char actual[UTS_FIELD_LEN + 1];

	snprintf(expected, sizeof(expected), "%s\n", field);
	read_file_checked(path, actual, sizeof(actual));
	return strcmp(actual, expected);
}

static unsigned long long read_tainted(void)
{
	char value[32];

	read_file_checked("/proc/sys/kernel/tainted", value, sizeof(value));
	errno = 0;
	unsigned long long tainted = strtoull(value, NULL, 10);
	ASSERT(errno == 0);
	return tainted;
}

FN_TEST(proc_sys_kernel_uts_files_match_uname)
{
	struct utsname uts_name;

	ASSERT_SUCC(uname(&uts_name));

	ASSERT_RES(proc_field_matches("/proc/sys/kernel/hostname",
				      uts_name.nodename),
		   _ret == 0);
	ASSERT_RES(proc_field_matches("/proc/sys/kernel/domainname",
				      uts_name.domainname),
		   _ret == 0);
	ASSERT_RES(proc_field_matches("/proc/sys/kernel/osrelease",
				      uts_name.release),
		   _ret == 0);
	ASSERT_RES(proc_field_matches("/proc/sys/kernel/version",
				      uts_name.version),
		   _ret == 0);
}

// The worker must restore the original settings even if a check aborts.
// Run the checks in a child and let the worker assert the result afterward.
static bool run_sysctl_checks(void (*check)(void))
{
	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		die_with_worker();
		check();
		_exit(EXIT_SUCCESS);
	}

	return wait_for_child_success(pid);
}

static void check_uts_writes(void)
{
	const char nul_name[] = { 'h', 'e', 'l', 'l', 'o', '\0',
				  'w', 'o', 'r', 'l', 'd' };
	struct utsname updated;
	char expected_long_name[UTS_FIELD_LEN];
	char long_name[1000];

	ASSERT_RES(write_file("/proc/sys/kernel/hostname", "proc-host\n"),
		   _ret == (ssize_t)strlen("proc-host\n"));
	ASSERT_SUCC(uname(&updated));
	ASSERT(strcmp(updated.nodename, "proc-host") == 0);

	ASSERT_RES(write_file("/proc/sys/kernel/hostname", "localhost\n123"),
		   _ret == (ssize_t)strlen("localhost\n123"));
	ASSERT_SUCC(uname(&updated));
	ASSERT(strcmp(updated.nodename, "localhost") == 0);

	memset(long_name, 'a', sizeof(long_name));
	memset(expected_long_name, 'a', UTS_FIELD_LEN - 1);
	expected_long_name[UTS_FIELD_LEN - 1] = '\0';
	ASSERT_RES(write_file_len("/proc/sys/kernel/hostname", long_name,
				  sizeof(long_name)),
		   _ret == (ssize_t)sizeof(long_name));
	ASSERT_SUCC(uname(&updated));
	ASSERT(strcmp(updated.nodename, expected_long_name) == 0);

	ASSERT_RES(write_file_len("/proc/sys/kernel/hostname", nul_name,
				  sizeof(nul_name)),
		   _ret == (ssize_t)sizeof(nul_name));
	ASSERT_SUCC(uname(&updated));
	ASSERT(strcmp(updated.nodename, "hello") == 0);

	ASSERT_SUCC(sethostname("syscall-host", strlen("syscall-host")));
	ASSERT_SUCC(uname(&updated));
	ASSERT_RES(proc_field_matches("/proc/sys/kernel/hostname",
				      updated.nodename),
		   _ret == 0);

	ASSERT_RES(write_file("/proc/sys/kernel/domainname", "proc-domain\n"),
		   _ret == (ssize_t)strlen("proc-domain\n"));
	ASSERT_SUCC(uname(&updated));
	ASSERT(strcmp(updated.domainname, "proc-domain") == 0);

	ASSERT_RES(write_file("/proc/sys/kernel/domainname",
			      "localdomain\n123"),
		   _ret == (ssize_t)strlen("localdomain\n123"));
	ASSERT_SUCC(uname(&updated));
	ASSERT(strcmp(updated.domainname, "localdomain") == 0);

	ASSERT_RES(write_file_len("/proc/sys/kernel/domainname", long_name,
				  sizeof(long_name)),
		   _ret == (ssize_t)sizeof(long_name));
	ASSERT_SUCC(uname(&updated));
	ASSERT(strcmp(updated.domainname, expected_long_name) == 0);

	ASSERT_RES(write_file_len("/proc/sys/kernel/domainname", nul_name,
				  sizeof(nul_name)),
		   _ret == (ssize_t)sizeof(nul_name));
	ASSERT_SUCC(uname(&updated));
	ASSERT(strcmp(updated.domainname, "hello") == 0);

	ASSERT_SUCC(setdomainname("syscall-domain", strlen("syscall-domain")));
	ASSERT_SUCC(uname(&updated));
	ASSERT_RES(proc_field_matches("/proc/sys/kernel/domainname",
				      updated.domainname),
		   _ret == 0);
}

FN_TEST(proc_sys_kernel_uts_files_update_namespace)
{
	struct utsname original;
	ASSERT_SUCC(uname(&original));

	bool ok = run_sysctl_checks(check_uts_writes);
	int host = sethostname(original.nodename, strlen(original.nodename));
	int domain =
		setdomainname(original.domainname, strlen(original.domainname));
	ASSERT(host == 0);
	ASSERT(domain == 0);
	ASSERT(ok);
}

FN_TEST(proc_sys_kernel_tainted_tracks_written_bits)
{
	unsigned long long initial;
	pid_t pid;
	int status;

	initial = read_tainted();

	ASSERT_RES(write_file("/proc/sys/kernel/tainted", "1\n"),
		   _ret == (ssize_t)strlen("1\n"));
	ASSERT(read_tainted() == (initial | 1ULL));

	ASSERT_RES(write_file("/proc/sys/kernel/tainted", "2\n"),
		   _ret == (ssize_t)strlen("2\n"));
	ASSERT(read_tainted() == (initial | 3ULL));

	ASSERT_RES(write_file("/proc/sys/kernel/tainted", "0\n"),
		   _ret == (ssize_t)strlen("0\n"));
	ASSERT(read_tainted() == (initial | 3ULL));

	ASSERT_RES(write_file("/proc/sys/kernel/tainted",
			      "1048576\n"), // 1 << 20
		   _ret == (ssize_t)strlen("1048576\n"));
	ASSERT(read_tainted() == (initial | 3ULL));

	pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		drop_capability(CAP_SYS_ADMIN);

		ASSERT_ERRNO(write_file("/proc/sys/kernel/tainted", "4\n"),
			     EPERM);
		ASSERT(read_tainted() == (initial | 3ULL));

		_exit(0);
	}

	ASSERT_RES(waitpid(pid, &status, 0), _ret == pid && WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);
}

FN_TEST(proc_sys_kernel_overflow_ids_match_default)
{
	ASSERT_RES(proc_field_matches("/proc/sys/kernel/overflowuid", "65534"),
		   _ret == 0);
	ASSERT_RES(proc_field_matches("/proc/sys/kernel/overflowgid", "65534"),
		   _ret == 0);
}

static void check_overflow_id_writes(void)
{
	ASSERT_RES(write_file("/proc/sys/kernel/overflowuid", "123\n"),
		   _ret == (ssize_t)strlen("123\n"));
	ASSERT_RES(proc_field_matches("/proc/sys/kernel/overflowuid", "123"),
		   _ret == 0);
	ASSERT_RES(write_file("/proc/sys/kernel/overflowuid", "65535\n"),
		   _ret == (ssize_t)strlen("65535\n"));
	ASSERT_RES(proc_field_matches("/proc/sys/kernel/overflowuid", "65535"),
		   _ret == 0);

	ASSERT_RES(write_file("/proc/sys/kernel/overflowgid", "456\n"),
		   _ret == (ssize_t)strlen("456\n"));
	ASSERT_RES(proc_field_matches("/proc/sys/kernel/overflowgid", "456"),
		   _ret == 0);
	ASSERT_RES(write_file("/proc/sys/kernel/overflowgid", "65535\n"),
		   _ret == (ssize_t)strlen("65535\n"));
	ASSERT_RES(proc_field_matches("/proc/sys/kernel/overflowgid", "65535"),
		   _ret == 0);
}

FN_TEST(proc_sys_kernel_overflow_ids_update_on_write)
{
	char original_uid[32];
	char original_gid[32];

	read_file_checked("/proc/sys/kernel/overflowuid", original_uid,
			  sizeof(original_uid));
	read_file_checked("/proc/sys/kernel/overflowgid", original_gid,
			  sizeof(original_gid));

	bool ok = run_sysctl_checks(check_overflow_id_writes);
	ssize_t uid_len =
		write_file("/proc/sys/kernel/overflowuid", original_uid);
	ssize_t gid_len =
		write_file("/proc/sys/kernel/overflowgid", original_gid);
	ASSERT(uid_len == (ssize_t)strlen(original_uid));
	ASSERT(gid_len == (ssize_t)strlen(original_gid));
	ASSERT(ok);
}

static void check_rejected_writes(void (*check)(void))
{
	char original_uid[32], original_gid[32], actual_uid[32], actual_gid[32];
	read_file_checked("/proc/sys/kernel/overflowuid", original_uid,
			  sizeof(original_uid));
	read_file_checked("/proc/sys/kernel/overflowgid", original_gid,
			  sizeof(original_gid));

	bool ok = run_sysctl_checks(check);
	read_file_checked("/proc/sys/kernel/overflowuid", actual_uid,
			  sizeof(actual_uid));
	read_file_checked("/proc/sys/kernel/overflowgid", actual_gid,
			  sizeof(actual_gid));

	// Restore any system-wide changes before reporting an unexpected write.
	bool uid_changed = strcmp(actual_uid, original_uid) != 0;
	bool gid_changed = strcmp(actual_gid, original_gid) != 0;
	if (uid_changed)
		ASSERT_RES(write_file("/proc/sys/kernel/overflowuid",
				      original_uid),
			   _ret == (ssize_t)strlen(original_uid));
	if (gid_changed)
		ASSERT_RES(write_file("/proc/sys/kernel/overflowgid",
				      original_gid),
			   _ret == (ssize_t)strlen(original_gid));
	ASSERT(ok);
	ASSERT(!uid_changed && !gid_changed);
}

static void write_invalid_ids(void)
{
	ASSERT_ERRNO(write_file("/proc/sys/kernel/overflowuid", "65536\n"),
		     EINVAL);
	ASSERT_ERRNO(write_file("/proc/sys/kernel/overflowuid", "abc\n"),
		     EINVAL);
	ASSERT_ERRNO(write_file("/proc/sys/kernel/overflowuid", "-1\n"),
		     EINVAL);

	ASSERT_ERRNO(write_file("/proc/sys/kernel/overflowgid", "65536\n"),
		     EINVAL);
	ASSERT_ERRNO(write_file("/proc/sys/kernel/overflowgid", "abc\n"),
		     EINVAL);
	ASSERT_ERRNO(write_file("/proc/sys/kernel/overflowgid", "-1\n"),
		     EINVAL);
}

FN_TEST(proc_sys_kernel_overflow_ids_reject_invalid_values)
{
	check_rejected_writes(write_invalid_ids);
}

static void write_ids_without_cap_sys_admin(void)
{
	drop_capability(CAP_SYS_ADMIN);
	ASSERT_ERRNO(write_file("/proc/sys/kernel/overflowuid", "123\n"),
		     EPERM);
	ASSERT_ERRNO(write_file("/proc/sys/kernel/overflowgid", "123\n"),
		     EPERM);
}

FN_TEST(proc_sys_kernel_overflow_ids_require_cap_sys_admin)
{
	check_rejected_writes(write_ids_without_cap_sys_admin);
}
