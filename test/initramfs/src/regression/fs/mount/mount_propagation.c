// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <signal.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/by_subsystem/mount_namespace.h"
#include "../../common/test.h"

#define STACK_SIZE (1024 * 1024)

#define WORK_DIR "/tmp/mount_propagation"

static int parent_to_child[2];
static int child_to_parent[2];

struct propagation_info {
	unsigned int shared;
	unsigned int master;
};

static int read_propagation_info(const char *target,
				 struct propagation_info *info)
{
	FILE *mountinfo = fopen("/proc/self/mountinfo", "r");
	if (!mountinfo)
		return -1;

	char line[4096];
	char mountpoint[4096];
	while (fgets(line, sizeof(line), mountinfo)) {
		char *separator = strstr(line, " - ");
		if (!separator)
			continue;
		*separator = '\0';

		if (sscanf(line, "%*u %*u %*s %*s %4095s", mountpoint) != 1 ||
		    strcmp(mountpoint, target) != 0)
			continue;

		info->shared = 0;
		info->master = 0;
		char *shared = strstr(line, " shared:");
		char *master = strstr(line, " master:");
		if (shared)
			sscanf(shared, " shared:%u", &info->shared);
		if (master)
			sscanf(master, " master:%u", &info->master);

		fclose(mountinfo);
		return 0;
	}

	fclose(mountinfo);
	return -1;
}

static void ensure_dir(const char *path)
{
	ASSERT(mkdir(path, 0755) >= 0 || errno == EEXIST);
}

FN_BEFORE_ALL(init)
{
	ASSERT_SUCC(mkdir(WORK_DIR, 0755));
}

static void notify_fd(int fd)
{
	char byte = 'X';
	ASSERT_RES(write(fd, &byte, 1), _ret == 1);
}

static void wait_fd(int fd)
{
	char byte;
	ASSERT_RES(read(fd, &byte, 1), _ret == 1 && byte == 'X');
}

static int propagation_child_fn(void *arg)
{
	(void)arg;
	die_with_worker();
	ASSERT_SUCC(close(parent_to_child[1]));
	wait_fd(parent_to_child[0]);

	ASSERT_SUCC(access(WORK_DIR "/master/from_parent", F_OK));

	/* A slave receives events from its master but cannot send events back. */
	ASSERT_SUCC(mount(NULL, WORK_DIR "/master", NULL, MS_SLAVE, NULL));
	ensure_dir(WORK_DIR "/master/from_child");
	ASSERT_SUCC(mount("child", WORK_DIR "/master/from_child", "tmpfs", 0,
			  NULL));
	int fd = ASSERT_SUCC(open(WORK_DIR "/master/from_child/child_file",
				  O_CREAT | O_WRONLY, 0644));
	ASSERT_SUCC(close(fd));

	notify_fd(child_to_parent[1]);
	pause();
	return 0;
}

FN_TEST(shared_slave_propagation)
{
	ASSERT_SUCC(isolate_mount_namespace());
	ensure_dir(WORK_DIR "/master");

	ASSERT_SUCC(mount("master", WORK_DIR "/master", "tmpfs", 0, NULL));
	ASSERT_SUCC(mount(NULL, WORK_DIR "/master", NULL, MS_SHARED, NULL));

	ASSERT_SUCC(pipe(parent_to_child));
	ASSERT_SUCC(pipe(child_to_parent));

	char *stack = malloc(STACK_SIZE);
	char *stack_top = stack + STACK_SIZE;
	pid_t pid = ASSERT_SUCC(clone(propagation_child_fn, stack_top,
				      CLONE_NEWNS | SIGCHLD, NULL));

	ASSERT_SUCC(close(child_to_parent[1]));

	/* A mount added below the shared master reaches the child namespace. */
	ensure_dir(WORK_DIR "/master/from_parent");
	ASSERT_SUCC(mount("parent", WORK_DIR "/master/from_parent", "tmpfs", 0,
			  NULL));

	notify_fd(parent_to_child[1]);
	wait_fd(child_to_parent[0]);

	ASSERT_ERRNO(access(WORK_DIR "/master/from_child/child_file", F_OK),
		     ENOENT);

	int status;
	ASSERT_SUCC(kill(pid, SIGKILL));
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFSIGNALED(status) &&
			   WTERMSIG(status) == SIGKILL);

	free(stack);
	ASSERT_SUCC(close(parent_to_child[0]));
	ASSERT_SUCC(close(parent_to_child[1]));
	ASSERT_SUCC(close(child_to_parent[0]));
	ASSERT_SUCC(umount(WORK_DIR "/master/from_parent"));
	ASSERT_SUCC(rmdir(WORK_DIR "/master/from_parent"));
	ASSERT_SUCC(rmdir(WORK_DIR "/master/from_child"));
	ASSERT_SUCC(umount(WORK_DIR "/master"));
	ASSERT_SUCC(rmdir(WORK_DIR "/master"));
}

FN_TEST(slave_one_way)
{
	ASSERT_SUCC(isolate_mount_namespace());

	ensure_dir(WORK_DIR "/master");
	ensure_dir(WORK_DIR "/slave");
	ASSERT_SUCC(mount("master", WORK_DIR "/master", "tmpfs", 0, NULL));
	ensure_dir(WORK_DIR "/master/event");
	ASSERT_SUCC(mount(NULL, WORK_DIR "/master", NULL, MS_SHARED, NULL));
	ASSERT_SUCC(mount(WORK_DIR "/master", WORK_DIR "/slave", NULL, MS_BIND,
			  NULL));
	ASSERT_SUCC(mount(NULL, WORK_DIR "/slave", NULL, MS_SLAVE, NULL));

	ASSERT_SUCC(mount("event", WORK_DIR "/master/event", "tmpfs", 0, NULL));

	struct propagation_info master_info;
	struct propagation_info slave_info;
	ASSERT_RES(
		read_propagation_info(WORK_DIR "/master/event", &master_info),
		_ret == 0 && master_info.shared > 0 && master_info.master == 0);
	ASSERT_RES(read_propagation_info(WORK_DIR "/slave/event", &slave_info),
		   _ret == 0 && slave_info.shared == 0 &&
			   slave_info.master == master_info.shared);

	/* Events created under a slave do not propagate back to its master. */
	ensure_dir(WORK_DIR "/slave/event/local");
	ASSERT_SUCC(mount("local", WORK_DIR "/slave/event/local", "tmpfs", 0,
			  NULL));
	int marker_fd = ASSERT_SUCC(open(WORK_DIR "/slave/event/local/marker",
					 O_CREAT | O_WRONLY, 0644));
	ASSERT_SUCC(close(marker_fd));
	ASSERT_ERRNO(access(WORK_DIR "/master/event/local/marker", F_OK),
		     ENOENT);

	ASSERT_SUCC(umount(WORK_DIR "/slave/event/local"));
	ASSERT_SUCC(umount(WORK_DIR "/master/event"));
	ASSERT_SUCC(umount(WORK_DIR "/slave"));
	ASSERT_SUCC(umount(WORK_DIR "/master"));
	ASSERT_SUCC(rmdir(WORK_DIR "/master"));
	ASSERT_SUCC(rmdir(WORK_DIR "/slave"));
}

FN_TEST(propagation_preserves_existing_mounts)
{
	ASSERT_SUCC(isolate_mount_namespace());

	ensure_dir(WORK_DIR "/master");
	ensure_dir(WORK_DIR "/slave");
	ASSERT_SUCC(mount("master", WORK_DIR "/master", "tmpfs", 0, NULL));
	ensure_dir(WORK_DIR "/master/event");
	ASSERT_SUCC(mount(NULL, WORK_DIR "/master", NULL, MS_SHARED, NULL));
	ASSERT_SUCC(mount(WORK_DIR "/master", WORK_DIR "/slave", NULL, MS_BIND,
			  NULL));
	ASSERT_SUCC(mount(NULL, WORK_DIR "/slave", NULL, MS_SLAVE, NULL));

	ASSERT_SUCC(mount("lower", WORK_DIR "/slave/event", "tmpfs", 0, NULL));
	ASSERT_SUCC(mkdir(WORK_DIR "/slave/event/lower_marker", 0755));
	ASSERT_SUCC(
		mount(NULL, WORK_DIR "/slave/event", NULL, MS_SHARED, NULL));
	ASSERT_SUCC(mount("upper", WORK_DIR "/slave/event", "tmpfs", 0, NULL));
	ASSERT_SUCC(mkdir(WORK_DIR "/slave/event/upper_marker", 0755));
	ASSERT_ERRNO(access(WORK_DIR "/master/event/lower_marker", F_OK),
		     ENOENT);
	ASSERT_ERRNO(access(WORK_DIR "/master/event/upper_marker", F_OK),
		     ENOENT);

	ASSERT_SUCC(mount("event", WORK_DIR "/master/event", "tmpfs", 0, NULL));
	ASSERT_SUCC(mkdir(WORK_DIR "/master/event/propagated_marker", 0755));
	ASSERT_ERRNO(access(WORK_DIR "/slave/event/propagated_marker", F_OK),
		     ENOENT);
	ASSERT_SUCC(access(WORK_DIR "/slave/event/upper_marker", F_OK));
	ASSERT_ERRNO(access(WORK_DIR "/slave/event/lower_marker", F_OK),
		     ENOENT);

	ASSERT_SUCC(umount(WORK_DIR "/slave/event"));
	ASSERT_SUCC(access(WORK_DIR "/slave/event/lower_marker", F_OK));
	ASSERT_SUCC(access(WORK_DIR "/master/event/propagated_marker", F_OK));
	ASSERT_SUCC(umount(WORK_DIR "/slave/event"));
	ASSERT_SUCC(access(WORK_DIR "/slave/event/propagated_marker", F_OK));
	ASSERT_SUCC(umount(WORK_DIR "/slave/event"));
	ASSERT_SUCC(umount(WORK_DIR "/master/event"));

	ASSERT_SUCC(umount(WORK_DIR "/slave"));
	ASSERT_SUCC(umount(WORK_DIR "/master"));
	ASSERT_SUCC(rmdir(WORK_DIR "/master"));
	ASSERT_SUCC(rmdir(WORK_DIR "/slave"));
}

FN_TEST(shared_peer_group)
{
	ASSERT_SUCC(isolate_mount_namespace());

	ensure_dir(WORK_DIR "/source");
	ensure_dir(WORK_DIR "/first");
	ensure_dir(WORK_DIR "/second");
	ASSERT_SUCC(mount("source", WORK_DIR "/source", "tmpfs", 0, NULL));
	ensure_dir(WORK_DIR "/source/event");
	ASSERT_SUCC(mount(NULL, WORK_DIR "/source", NULL, MS_SHARED, NULL));
	/* Each bind mount becomes another receiver in the same peer group. */
	ASSERT_SUCC(mount(WORK_DIR "/source", WORK_DIR "/first", NULL, MS_BIND,
			  NULL));
	ASSERT_SUCC(mount(WORK_DIR "/source", WORK_DIR "/second", NULL, MS_BIND,
			  NULL));

	ASSERT_SUCC(mount("event", WORK_DIR "/source/event", "tmpfs", 0, NULL));

	struct propagation_info source_info;
	struct propagation_info first_info;
	struct propagation_info second_info;
	ASSERT_RES(
		read_propagation_info(WORK_DIR "/source/event", &source_info),
		_ret == 0 && source_info.shared > 0 && source_info.master == 0);
	ASSERT_RES(read_propagation_info(WORK_DIR "/first/event", &first_info),
		   _ret == 0 && first_info.shared == source_info.shared &&
			   first_info.master == 0);
	ASSERT_RES(read_propagation_info(WORK_DIR "/second/event",
					 &second_info),
		   _ret == 0 && second_info.shared == source_info.shared &&
			   second_info.master == 0);

	ASSERT_SUCC(umount(WORK_DIR "/source/event"));
	ASSERT_SUCC(umount(WORK_DIR "/second"));
	ASSERT_SUCC(umount(WORK_DIR "/first"));
	ASSERT_SUCC(umount(WORK_DIR "/source"));
	ASSERT_SUCC(rmdir(WORK_DIR "/source"));
	ASSERT_SUCC(rmdir(WORK_DIR "/first"));
	ASSERT_SUCC(rmdir(WORK_DIR "/second"));
}

FN_TEST(move_into_shared)
{
	ASSERT_SUCC(isolate_mount_namespace());

	ensure_dir(WORK_DIR "/source");
	ensure_dir(WORK_DIR "/target");
	ASSERT_SUCC(mount("source", WORK_DIR "/source", "tmpfs", 0, NULL));
	ASSERT_SUCC(mount("target", WORK_DIR "/target", "tmpfs", 0, NULL));
	ensure_dir(WORK_DIR "/target/destination");
	ASSERT_SUCC(mount(NULL, WORK_DIR "/target", NULL, MS_SHARED, NULL));

	struct propagation_info moved_info;
	/* Moving a mount into a shared target enrolls it in that peer group. */
	ASSERT_SUCC(mount(WORK_DIR "/source", WORK_DIR "/target/destination",
			  NULL, MS_MOVE, NULL));
	ASSERT_RES(read_propagation_info(WORK_DIR "/target/destination",
					 &moved_info),
		   _ret == 0 && moved_info.shared > 0 &&
			   moved_info.master == 0);

	ASSERT_SUCC(umount(WORK_DIR "/target/destination"));
	ASSERT_SUCC(umount(WORK_DIR "/target"));
	ASSERT_SUCC(rmdir(WORK_DIR "/source"));
	ASSERT_SUCC(rmdir(WORK_DIR "/target"));
}

FN_TEST(move_shared_peer)
{
	ASSERT_SUCC(isolate_mount_namespace());

	ensure_dir(WORK_DIR "/source");
	ensure_dir(WORK_DIR "/target");
	ensure_dir(WORK_DIR "/peer");
	ASSERT_SUCC(mount("source", WORK_DIR "/source", "tmpfs", 0, NULL));
	int marker_fd = ASSERT_SUCC(
		open(WORK_DIR "/source/marker", O_CREAT | O_WRONLY, 0644));
	ASSERT_SUCC(close(marker_fd));
	ASSERT_SUCC(mount("target", WORK_DIR "/target", "tmpfs", 0, NULL));
	ensure_dir(WORK_DIR "/target/destination");
	ASSERT_SUCC(mount(NULL, WORK_DIR "/target", NULL, MS_SHARED, NULL));
	ASSERT_SUCC(mount(WORK_DIR "/target", WORK_DIR "/peer", NULL, MS_BIND,
			  NULL));

	ASSERT_SUCC(mount(WORK_DIR "/source", WORK_DIR "/target/destination",
			  NULL, MS_MOVE, NULL));
	/* Both peers receive the moved subtree and its marker. */
	ASSERT_SUCC(access(WORK_DIR "/target/destination/marker", F_OK));
	ASSERT_SUCC(access(WORK_DIR "/peer/destination/marker", F_OK));

	struct propagation_info moved_info;
	struct propagation_info copy_info;
	ASSERT_RES(read_propagation_info(WORK_DIR "/target/destination",
					 &moved_info),
		   _ret == 0 && moved_info.shared > 0);
	ASSERT_RES(read_propagation_info(WORK_DIR "/peer/destination",
					 &copy_info),
		   _ret == 0 && copy_info.shared == moved_info.shared);

	ASSERT_SUCC(umount(WORK_DIR "/target/destination"));
	ASSERT_ERRNO(access(WORK_DIR "/target/destination/marker", F_OK),
		     ENOENT);
	ASSERT_ERRNO(access(WORK_DIR "/peer/destination/marker", F_OK), ENOENT);
	ASSERT_SUCC(umount(WORK_DIR "/peer"));
	ASSERT_SUCC(umount(WORK_DIR "/target"));
	ASSERT_SUCC(rmdir(WORK_DIR "/source"));
	ASSERT_SUCC(rmdir(WORK_DIR "/target"));
	ASSERT_SUCC(rmdir(WORK_DIR "/peer"));
}

FN_TEST(move_unbindable_fails)
{
	ASSERT_SUCC(isolate_mount_namespace());

	ensure_dir(WORK_DIR "/source");
	ensure_dir(WORK_DIR "/target");
	ASSERT_SUCC(mount("source", WORK_DIR "/source", "tmpfs", 0, NULL));
	ensure_dir(WORK_DIR "/source/child");
	ASSERT_SUCC(mount("child", WORK_DIR "/source/child", "tmpfs", 0, NULL));
	ASSERT_SUCC(mount(NULL, WORK_DIR "/source/child", NULL, MS_UNBINDABLE,
			  NULL));
	ASSERT_SUCC(mount("target", WORK_DIR "/target", "tmpfs", 0, NULL));
	ensure_dir(WORK_DIR "/target/destination");
	ASSERT_SUCC(mount(NULL, WORK_DIR "/target", NULL, MS_SHARED, NULL));

	/* Shared mounts cannot accept a move containing an unbindable subtree. */
	ASSERT_ERRNO(mount(WORK_DIR "/source", WORK_DIR "/target/destination",
			   NULL, MS_MOVE, NULL),
		     EINVAL);

	ASSERT_SUCC(umount(WORK_DIR "/source/child"));
	ASSERT_SUCC(umount(WORK_DIR "/source"));
	ASSERT_SUCC(umount(WORK_DIR "/target"));
	ASSERT_SUCC(rmdir(WORK_DIR "/source"));
	ASSERT_SUCC(rmdir(WORK_DIR "/target"));
}

FN_TEST(slave_private_after_unmount)
{
	ASSERT_SUCC(isolate_mount_namespace());
	ensure_dir(WORK_DIR "/master");
	ensure_dir(WORK_DIR "/slave");

	ASSERT_SUCC(mount("master", WORK_DIR "/master", "tmpfs", 0, NULL));
	ASSERT_SUCC(mount(NULL, WORK_DIR "/master", NULL, MS_SHARED, NULL));
	ASSERT_SUCC(mount(WORK_DIR "/master", WORK_DIR "/slave", NULL, MS_BIND,
			  NULL));
	ASSERT_SUCC(mount(NULL, WORK_DIR "/slave", NULL, MS_SLAVE, NULL));

	struct propagation_info master_info;
	struct propagation_info slave_info;
	ASSERT_RES(read_propagation_info(WORK_DIR "/master", &master_info),
		   _ret == 0 && master_info.shared > 0 &&
			   master_info.master == 0);
	ASSERT_RES(read_propagation_info(WORK_DIR "/slave", &slave_info),
		   _ret == 0 && slave_info.shared == 0 &&
			   slave_info.master == master_info.shared);

	/* Removing the last master peer leaves the slave private and masterless. */
	ASSERT_SUCC(umount(WORK_DIR "/master"));
	ASSERT_RES(read_propagation_info(WORK_DIR "/slave", &slave_info),
		   _ret == 0 && slave_info.shared == 0 &&
			   slave_info.master == 0);

	ASSERT_SUCC(umount(WORK_DIR "/slave"));
	ASSERT_SUCC(rmdir(WORK_DIR "/master"));
	ASSERT_SUCC(rmdir(WORK_DIR "/slave"));
}

FN_TEST(slave_reparented)
{
	ASSERT_SUCC(isolate_mount_namespace());
	ensure_dir(WORK_DIR "/upstream");
	ensure_dir(WORK_DIR "/master");
	ensure_dir(WORK_DIR "/slave");

	ASSERT_SUCC(mount("upstream", WORK_DIR "/upstream", "tmpfs", 0, NULL));
	ASSERT_SUCC(mount(NULL, WORK_DIR "/upstream", NULL, MS_SHARED, NULL));
	ASSERT_SUCC(mount(WORK_DIR "/upstream", WORK_DIR "/master", NULL,
			  MS_BIND, NULL));
	ASSERT_SUCC(mount(NULL, WORK_DIR "/master", NULL, MS_SLAVE, NULL));
	ASSERT_SUCC(mount(NULL, WORK_DIR "/master", NULL, MS_SHARED, NULL));
	ASSERT_SUCC(mount(WORK_DIR "/master", WORK_DIR "/slave", NULL, MS_BIND,
			  NULL));
	ASSERT_SUCC(mount(NULL, WORK_DIR "/slave", NULL, MS_SLAVE, NULL));

	struct propagation_info upstream_info;
	struct propagation_info master_info;
	struct propagation_info slave_info;
	ASSERT_RES(read_propagation_info(WORK_DIR "/upstream", &upstream_info),
		   _ret == 0 && upstream_info.shared > 0 &&
			   upstream_info.master == 0);
	ASSERT_RES(read_propagation_info(WORK_DIR "/master", &master_info),
		   _ret == 0 && master_info.shared > 0 &&
			   master_info.shared != upstream_info.shared &&
			   master_info.master == upstream_info.shared);
	ASSERT_RES(read_propagation_info(WORK_DIR "/slave", &slave_info),
		   _ret == 0 && slave_info.shared == 0 &&
			   slave_info.master == master_info.shared);

	/* The remaining slave follows the upstream peer group after reparenting. */
	ASSERT_SUCC(umount(WORK_DIR "/master"));
	ASSERT_RES(read_propagation_info(WORK_DIR "/slave", &slave_info),
		   _ret == 0 && slave_info.shared == 0 &&
			   slave_info.master == upstream_info.shared);

	ASSERT_SUCC(umount(WORK_DIR "/slave"));
	ASSERT_SUCC(umount(WORK_DIR "/upstream"));
	ASSERT_SUCC(rmdir(WORK_DIR "/upstream"));
	ASSERT_SUCC(rmdir(WORK_DIR "/master"));
	ASSERT_SUCC(rmdir(WORK_DIR "/slave"));
}

FN_TEST(singleton_slave_fallback)
{
	ASSERT_SUCC(isolate_mount_namespace());

	ensure_dir(WORK_DIR "/upstream");
	ensure_dir(WORK_DIR "/target");
	ASSERT_SUCC(mount("upstream", WORK_DIR "/upstream", "tmpfs", 0, NULL));
	ASSERT_SUCC(mount(NULL, WORK_DIR "/upstream", NULL, MS_SHARED, NULL));
	ASSERT_SUCC(mount(WORK_DIR "/upstream", WORK_DIR "/target", NULL,
			  MS_BIND, NULL));
	ASSERT_SUCC(mount(NULL, WORK_DIR "/target", NULL, MS_SLAVE, NULL));
	ASSERT_SUCC(mount(NULL, WORK_DIR "/target", NULL, MS_SHARED, NULL));

	struct propagation_info upstream_info;
	struct propagation_info singleton_info;
	ASSERT_RES(read_propagation_info(WORK_DIR "/upstream", &upstream_info),
		   _ret == 0 && upstream_info.shared > 0 &&
			   upstream_info.master == 0);
	ASSERT_RES(read_propagation_info(WORK_DIR "/target", &singleton_info),
		   _ret == 0 && singleton_info.shared > 0 &&
			   singleton_info.master == upstream_info.shared);

	/* Dropping shared propagation keeps the upstream master relationship. */
	ASSERT_SUCC(mount(NULL, WORK_DIR "/target", NULL, MS_SLAVE, NULL));
	ASSERT_RES(read_propagation_info(WORK_DIR "/target", &singleton_info),
		   _ret == 0 && singleton_info.shared == 0 &&
			   singleton_info.master == upstream_info.shared);

	ASSERT_SUCC(umount(WORK_DIR "/target"));
	ASSERT_SUCC(umount(WORK_DIR "/upstream"));
	ASSERT_SUCC(rmdir(WORK_DIR "/upstream"));
	ASSERT_SUCC(rmdir(WORK_DIR "/target"));
}

FN_TEST(recursive_slave_no_reuse)
{
	ASSERT_SUCC(isolate_mount_namespace());

	ensure_dir(WORK_DIR "/parent");
	ASSERT_SUCC(mount("parent", WORK_DIR "/parent", "tmpfs", 0, NULL));
	ASSERT_SUCC(mount(NULL, WORK_DIR "/parent", NULL, MS_SHARED, NULL));
	ensure_dir(WORK_DIR "/parent/child");
	ASSERT_SUCC(mount(WORK_DIR "/parent", WORK_DIR "/parent/child", NULL,
			  MS_BIND, NULL));
	ASSERT_SUCC(
		mount(NULL, WORK_DIR "/parent/child", NULL, MS_SLAVE, NULL));

	struct propagation_info parent_info;
	struct propagation_info child_info;
	ASSERT_RES(read_propagation_info(WORK_DIR "/parent", &parent_info),
		   _ret == 0 && parent_info.shared > 0 &&
			   parent_info.master == 0);
	ASSERT_RES(read_propagation_info(WORK_DIR "/parent/child", &child_info),
		   _ret == 0 && child_info.shared == 0 &&
			   child_info.master == parent_info.shared);

	/* Recursive slave conversion must not restore the old peer group. */
	ASSERT_SUCC(
		mount(NULL, WORK_DIR "/parent", NULL, MS_REC | MS_SLAVE, NULL));
	ASSERT_RES(read_propagation_info(WORK_DIR "/parent", &parent_info),
		   _ret == 0 && parent_info.shared == 0 &&
			   parent_info.master == 0);
	ASSERT_RES(read_propagation_info(WORK_DIR "/parent/child", &child_info),
		   _ret == 0 && child_info.shared == 0 &&
			   child_info.master == 0);

	ASSERT_SUCC(umount(WORK_DIR "/parent/child"));
	ASSERT_SUCC(umount(WORK_DIR "/parent"));
	ASSERT_SUCC(rmdir(WORK_DIR "/parent"));
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(rmdir(WORK_DIR));
}
