// SPDX-License-Identifier: MPL-2.0

#include <fcntl.h>
#include <linux/perf_event.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/wait.h>

#include "../../common/capability.h"

static int open_instruction_counter(pid_t pid)
{
	struct perf_event_attr attr = {
		.type = PERF_TYPE_HARDWARE,
		.size = sizeof(attr),
		.config = PERF_COUNT_HW_INSTRUCTIONS,
		.exclude_kernel = 1,
	};

	return syscall(SYS_perf_event_open, &attr, pid, -1, -1, 0UL);
}

static uint64_t read_count(int fd)
{
	uint64_t count;
	CHECK_WITH(read(fd, &count, sizeof(count)), _ret == sizeof(count));
	return count;
}

static void drop_ids(void)
{
	CHECK(setgid(65534));
	CHECK(setuid(65534));
}

static void run_target(int sync_fd)
{
	char ready;
	CHECK_WITH(read(sync_fd, &ready, 1), _ret == 1);
	for (volatile unsigned int i = 0; i < 100000;)
		i = i + 1;
	CHECK_WITH(write(sync_fd, "1", 1), _ret == 1);
	CHECK_WITH(read(sync_fd, &ready, 1), _ret == 1);
	CHECK(close(sync_fd));

	const uint32_t capability = 1U << CAP_NET_BIND_SERVICE;
	struct __user_cap_data_struct caps[2];
	read_cap_data(caps);
	CHECK_WITH(caps[0].effective & capability, _ret != 0);
	caps[0].effective &= ~capability;
	write_cap_data(caps);
	caps[0].effective |= capability;
	write_cap_data(caps);
	drop_ids();
	CHECK(execl("/test/io/perf_event_open/stat_workload", "stat_workload",
		    (char *)NULL));
}

FN_TEST(cross_process_count_continues_through_credential_changes_and_exec)
{
	int sync_fds[2];
	CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, sync_fds));
	pid_t target = CHECK(fork());
	if (target == 0) {
		CHECK(close(sync_fds[0]));
		run_target(sync_fds[1]);
		_exit(EXIT_FAILURE);
	}

	CHECK(close(sync_fds[1]));
	int fd = CHECK(open_instruction_counter(target));
	CHECK_WITH(write(sync_fds[0], "1", 1), _ret == 1);
	char ready;
	CHECK_WITH(read(sync_fds[0], &ready, 1), _ret == 1);
	uint64_t before = read_count(fd);
	TEST_RES(before, _ret >= 100000);

	CHECK_WITH(write(sync_fds[0], "1", 1), _ret == 1);
	TEST_SUCC(close(sync_fds[0]));
	int status;
	TEST_RES(waitpid(target, &status, 0), _ret == target &&
						      WIFEXITED(status) &&
						      WEXITSTATUS(status) == 0);
	uint64_t after = read_count(fd);
	// The exec workload retires far more instructions than the credential calls.
	TEST_RES(after, _ret > before && _ret - before >= 100000);
	TEST_SUCC(close(fd));
}
END_TEST()

static void check_unprivileged_observer(int inherited_fd)
{
	drop_ids();
	int self_fd = CHECK(open_instruction_counter(0));
	CHECK(close(self_fd));

	uint64_t count;
	CHECK_WITH(read(inherited_fd, &count, sizeof(count)),
		   _ret == -1 && errno == EACCES);
	CHECK_WITH(ioctl(inherited_fd, PERF_EVENT_IOC_ENABLE, 0),
		   _ret == -1 && errno == EACCES);
	CHECK(close(inherited_fd));

	int hold_fds[2];
	CHECK(pipe(hold_fds));
	pid_t target = CHECK(fork());
	if (target == 0) {
		CHECK(close(hold_fds[1]));
		char byte;
		CHECK_WITH(read(hold_fds[0], &byte, 1), _ret == 0);
		CHECK(close(hold_fds[0]));
		_exit(EXIT_SUCCESS);
	}

	CHECK(close(hold_fds[0]));
	int fd = open_instruction_counter(target);
	int open_error = errno;
	CHECK(close(hold_fds[1]));
	int status;
	CHECK_WITH(waitpid(target, &status, 0),
		   _ret == target && WIFEXITED(status) &&
			   WEXITSTATUS(status) == 0);
	CHECK_WITH(open_error, fd == -1 && _ret == EACCES);
}

FN_TEST(unprivileged_observer_cannot_measure_another_process)
{
	const char *path = "/proc/sys/kernel/perf_event_paranoid";
	char old_level[16];
	int reader = CHECK(open(path, O_RDONLY));
	ssize_t old_size =
		CHECK_WITH(read(reader, old_level, sizeof(old_level)),
			   _ret > 0 && _ret < sizeof(old_level));
	CHECK(close(reader));
	int writer = CHECK(open(path, O_WRONLY));
	int fd = CHECK(open_instruction_counter(0));
	CHECK_WITH(write(writer, "2\n", 2), _ret == 2);

	pid_t observer = TEST_RES(fork(), _ret >= 0);
	if (observer == 0) {
		CHECK(close(writer));
		check_unprivileged_observer(fd);
		_exit(EXIT_SUCCESS);
	}
	if (observer > 0) {
		int status;
		TEST_RES(waitpid(observer, &status, 0),
			 _ret == observer && WIFEXITED(status) &&
				 WEXITSTATUS(status) == 0);
	}

	TEST_RES(write(writer, old_level, old_size), _ret == old_size);
	TEST_SUCC(close(writer));
	TEST_SUCC(close(fd));
}
END_TEST()
