// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/sem.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

#define STACK_SIZE (1024 * 1024)

// A unique key for semaphore creation.
#define SEM_KEY_BASE 0x1234
#define SETNS_PARENT_SEM_KEY (SEM_KEY_BASE + 100)
#define SETNS_CHILD_SEM_KEY (SEM_KEY_BASE + 101)
#define SETNS_NSFS_PARENT_SEM_KEY (SEM_KEY_BASE + 102)
#define SETNS_NSFS_CHILD_SEM_KEY (SEM_KEY_BASE + 103)

union semun {
	int val;
	struct semid_ds *buf;
	unsigned short *array;
};

// --- Helper functions ---

// Creates a semaphore set with 1 semaphore and returns its ID.
// Returns -1 on failure.
static int create_sem(int key)
{
	return semget(key, 1, IPC_CREAT | IPC_EXCL | 0666);
}

// Tries to get an existing semaphore set by key.
// Returns the semaphore ID, or -1 if not found.
static int get_sem(int key)
{
	return semget(key, 1, 0666);
}

// Removes a semaphore set by ID.
static int remove_sem(int semid)
{
	union semun arg;
	return semctl(semid, 0, IPC_RMID, arg);
}

// Sets the value of a semaphore.
static int set_sem_val(int semid, int val)
{
	union semun arg;
	arg.val = val;
	return semctl(semid, 0, SETVAL, arg);
}

// Gets the value of a semaphore.
static int get_sem_val(int semid)
{
	return semctl(semid, 0, GETVAL);
}

// --- Test: Semaphore sharing within the same IPC namespace ---
//
// A parent creates a semaphore, then forks a child (without CLONE_NEWIPC).
// The child should be able to see and modify the same semaphore.

FN_TEST(sem_shared_in_same_ipc_ns)
{
	int key = SEM_KEY_BASE + 1;
	int semid = ASSERT_SUCC(create_sem(key));
	ASSERT_SUCC(set_sem_val(semid, 10));

	pid_t pid = ASSERT_SUCC(fork());

	if (pid == 0) {
		// Child: should see the same semaphore
		int child_semid = ASSERT_SUCC(get_sem(key));
		ASSERT_RES(semctl(child_semid, 0, GETVAL), _ret == 10);

		// Modify the value
		union semun arg;
		arg.val = 20;
		ASSERT_SUCC(semctl(child_semid, 0, SETVAL, arg));
		_exit(0);
	}

	int status;
	ASSERT_RES(waitpid(pid, &status, 0),
		   WIFEXITED(status) && WEXITSTATUS(status) == 0);

	// Parent: verify the child's modification is visible
	ASSERT_RES(get_sem_val(semid), _ret == 20);

	ASSERT_SUCC(remove_sem(semid));
}

// --- Test: Semaphore isolation via unshare(CLONE_NEWIPC) ---
//
// A parent creates a semaphore, then the child calls unshare(CLONE_NEWIPC).
// After unshare, the child should NOT see the parent's semaphore,
// and a semaphore created by the child should NOT be visible to the parent.

FN_TEST(sem_isolation_via_unshare)
{
	int parent_key = SEM_KEY_BASE + 2;
	int child_key = SEM_KEY_BASE + 3;

	int parent_semid = ASSERT_SUCC(create_sem(parent_key));
	ASSERT_SUCC(set_sem_val(parent_semid, 42));

	pid_t pid = ASSERT_SUCC(fork());

	if (pid == 0) {
		// Child: unshare IPC namespace
		ASSERT_SUCC(unshare(CLONE_NEWIPC));

		// The parent's semaphore should NOT be visible
		ASSERT_ERRNO(get_sem(parent_key), ENOENT);

		// Create a new semaphore in the child's IPC namespace
		int child_semid = ASSERT_SUCC(create_sem(child_key));

		union semun arg;
		arg.val = 99;
		ASSERT_SUCC((semctl(child_semid, 0, SETVAL, arg)));

		// Clean up child's semaphore
		ASSERT_SUCC(semctl(child_semid, 0, IPC_RMID, arg));
		_exit(0);
	}

	int status;
	ASSERT_RES(waitpid(pid, &status, 0),
		   WIFEXITED(status) && WEXITSTATUS(status) == 0);

	// Parent: the child's semaphore should NOT be visible
	ASSERT_ERRNO(get_sem(child_key), ENOENT);

	// Parent: own semaphore should still be accessible
	ASSERT_RES(get_sem_val(parent_semid), _ret == 42);

	ASSERT_SUCC(remove_sem(parent_semid));
}

// --- Test: Semaphore isolation via clone(CLONE_NEWIPC) ---
//
// Clone a child into a new IPC namespace. The child should start with
// an empty set of IPC resources and should not see the parent's semaphore.

static int clone_newipc_child_fn(void *arg)
{
	int parent_key = *(int *)arg;

	// The parent's semaphore should NOT be visible
	ASSERT_ERRNO(get_sem(parent_key), ENOENT);

	// Create a new semaphore in the child's own namespace
	int child_key = SEM_KEY_BASE + 5;
	int child_semid = ASSERT_SUCC(create_sem(child_key));

	union semun sarg;
	sarg.val = 77;
	ASSERT_SUCC(semctl(child_semid, 0, SETVAL, sarg));

	// Clean up
	ASSERT_SUCC(semctl(child_semid, 0, IPC_RMID, sarg));
	return 0;
}

FN_TEST(sem_isolation_via_clone)
{
	int parent_key = SEM_KEY_BASE + 4;
	int parent_semid = ASSERT_SUCC(create_sem(parent_key));
	ASSERT_SUCC(set_sem_val(parent_semid, 55));

	char *stack = malloc(STACK_SIZE);
	char *stack_top = stack + STACK_SIZE;

	pid_t pid = ASSERT_SUCC(clone(clone_newipc_child_fn, stack_top,
				      CLONE_NEWIPC | SIGCHLD, &parent_key));

	int status;
	ASSERT_RES(waitpid(pid, &status, 0),
		   WIFEXITED(status) && WEXITSTATUS(status) == 0);

	// Parent: own semaphore should still be intact
	ASSERT_RES(get_sem_val(parent_semid), _ret == 55);

	// Parent: the child's semaphore (key SEM_KEY_BASE + 5) should NOT be visible
	int child_key = SEM_KEY_BASE + 5;
	ASSERT_ERRNO(get_sem(child_key), ENOENT);

	free(stack);
	ASSERT_SUCC(remove_sem(parent_semid));
}

// --- Test: Independent semaphore keys across IPC namespaces ---
//
// Two children in separate IPC namespaces should be able to create semaphores
// with the same key without conflict.

static int clone_independent_child_fn(void *arg)
{
	int key = *(int *)arg;

	int semid = ASSERT_SUCC(create_sem(key));

	union semun sarg;
	sarg.val = 123;
	ASSERT_SUCC(semctl(semid, 0, SETVAL, sarg));

	// Clean up
	ASSERT_SUCC(semctl(semid, 0, IPC_RMID, sarg));
	return 0;
}

FN_TEST(sem_same_key_across_namespaces)
{
	int shared_key = SEM_KEY_BASE + 6;

	char *stack1 = malloc(STACK_SIZE);
	char *stack1_top = stack1 + STACK_SIZE;
	char *stack2 = malloc(STACK_SIZE);
	char *stack2_top = stack2 + STACK_SIZE;

	// Clone two children, each in a new IPC namespace
	pid_t pid1 = ASSERT_SUCC(clone(clone_independent_child_fn, stack1_top,
				       CLONE_NEWIPC | SIGCHLD, &shared_key));

	pid_t pid2 = ASSERT_SUCC(clone(clone_independent_child_fn, stack2_top,
				       CLONE_NEWIPC | SIGCHLD, &shared_key));

	int status;
	ASSERT_RES(waitpid(pid1, &status, 0),
		   WIFEXITED(status) && WEXITSTATUS(status) == 0);

	ASSERT_RES(waitpid(pid2, &status, 0),
		   WIFEXITED(status) && WEXITSTATUS(status) == 0);

	free(stack1);
	free(stack2);
}

FN_TEST(sem_setns_via_pidfd)
{
	int initial_ipc_ns_fd =
		ASSERT_SUCC(open("/proc/self/ns/ipc", O_RDONLY));

	int parent_semid = ASSERT_SUCC(create_sem(SETNS_PARENT_SEM_KEY));
	ASSERT_SUCC(set_sem_val(parent_semid, 33));

	int pipefd[2];
	ASSERT_SUCC(pipe(pipefd));

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		ASSERT_SUCC(close(pipefd[0]));
		ASSERT_SUCC(unshare(CLONE_NEWIPC));

		int child_semid = ASSERT_SUCC(create_sem(SETNS_CHILD_SEM_KEY));
		ASSERT_SUCC(set_sem_val(child_semid, 88));

		char ok = 'K';
		ASSERT_SUCC(write(pipefd[1], &ok, 1));
		ASSERT_SUCC(close(pipefd[1]));

		die_with_worker();
		pause();
		_exit(0);
	}

	ASSERT_SUCC(close(pipefd[1]));
	char ok;
	ASSERT_RES(read(pipefd[0], &ok, 1), _ret == 1 && ok == 'K');
	ASSERT_SUCC(close(pipefd[0]));

	ASSERT_ERRNO(get_sem(SETNS_CHILD_SEM_KEY), ENOENT);

	int pidfd = ASSERT_SUCC(syscall(SYS_pidfd_open, pid, 0));
	ASSERT_SUCC(setns(pidfd, CLONE_NEWIPC));

	ASSERT_ERRNO(get_sem(SETNS_PARENT_SEM_KEY), ENOENT);
	int joined_child_semid = ASSERT_SUCC(get_sem(SETNS_CHILD_SEM_KEY));
	ASSERT_RES(get_sem_val(joined_child_semid), _ret == 88);
	ASSERT_SUCC(remove_sem(joined_child_semid));

	ASSERT_SUCC(setns(initial_ipc_ns_fd, CLONE_NEWIPC));
	ASSERT_RES(get_sem_val(parent_semid), _ret == 33);

	ASSERT_SUCC(remove_sem(parent_semid));
	ASSERT_SUCC(close(pidfd));
	ASSERT_SUCC(close(initial_ipc_ns_fd));
	ASSERT_SUCC(kill(pid, SIGKILL));

	int status;
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFSIGNALED(status) &&
			   WTERMSIG(status) == SIGKILL);
}

FN_TEST(sem_setns_via_nsfs)
{
	int initial_ipc_ns_fd =
		ASSERT_SUCC(open("/proc/self/ns/ipc", O_RDONLY));

	int parent_semid = ASSERT_SUCC(create_sem(SETNS_NSFS_PARENT_SEM_KEY));
	ASSERT_SUCC(set_sem_val(parent_semid, 44));

	int pipefd[2];
	ASSERT_SUCC(pipe(pipefd));

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		ASSERT_SUCC(close(pipefd[0]));
		ASSERT_SUCC(unshare(CLONE_NEWIPC));

		int child_semid =
			ASSERT_SUCC(create_sem(SETNS_NSFS_CHILD_SEM_KEY));
		ASSERT_SUCC(set_sem_val(child_semid, 99));

		char ok = 'K';
		ASSERT_SUCC(write(pipefd[1], &ok, 1));
		ASSERT_SUCC(close(pipefd[1]));

		die_with_worker();
		pause();
		_exit(0);
	}

	ASSERT_SUCC(close(pipefd[1]));
	char ok;
	ASSERT_RES(read(pipefd[0], &ok, 1), _ret == 1 && ok == 'K');
	ASSERT_SUCC(close(pipefd[0]));

	ASSERT_ERRNO(get_sem(SETNS_NSFS_CHILD_SEM_KEY), ENOENT);

	char ns_path[64];
	snprintf(ns_path, sizeof(ns_path), "/proc/%d/ns/ipc", pid);
	int child_ipc_ns_fd = ASSERT_SUCC(open(ns_path, O_RDONLY));
	ASSERT_SUCC(setns(child_ipc_ns_fd, CLONE_NEWIPC));

	ASSERT_ERRNO(get_sem(SETNS_NSFS_PARENT_SEM_KEY), ENOENT);
	int joined_child_semid = ASSERT_SUCC(get_sem(SETNS_NSFS_CHILD_SEM_KEY));
	ASSERT_RES(get_sem_val(joined_child_semid), _ret == 99);
	ASSERT_SUCC(remove_sem(joined_child_semid));

	ASSERT_SUCC(setns(initial_ipc_ns_fd, CLONE_NEWIPC));
	ASSERT_RES(get_sem_val(parent_semid), _ret == 44);

	ASSERT_SUCC(remove_sem(parent_semid));
	ASSERT_SUCC(close(child_ipc_ns_fd));
	ASSERT_SUCC(close(initial_ipc_ns_fd));
	ASSERT_SUCC(kill(pid, SIGKILL));

	int status;
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFSIGNALED(status) &&
			   WTERMSIG(status) == SIGKILL);
}

// --- Test: Semaphore operations (semop) work correctly in a new IPC namespace ---
//
// Clone a child into a new IPC namespace. The child creates a semaphore, performs
// semop (V then P operations), and verifies values.

static int clone_semop_child_fn(void *arg)
{
	(void)arg;

	int key = SEM_KEY_BASE + 7;
	int semid = ASSERT_SUCC(create_sem(key));

	// Initialize semaphore value to 0
	union semun sarg;
	sarg.val = 0;
	ASSERT_SUCC(semctl(semid, 0, SETVAL, sarg));

	// Perform V operation (increment by 3)
	struct sembuf sop;
	sop.sem_num = 0;
	sop.sem_op = 3;
	sop.sem_flg = 0;
	ASSERT_SUCC(semop(semid, &sop, 1));

	// Verify value is 3
	ASSERT_RES(semctl(semid, 0, GETVAL), _ret == 3);

	// Perform P operation (decrement by 1)
	sop.sem_op = -1;
	ASSERT_SUCC(semop(semid, &sop, 1));

	// Verify value is 2
	ASSERT_RES(semctl(semid, 0, GETVAL), _ret == 2);

	// Clean up
	ASSERT_SUCC(semctl(semid, 0, IPC_RMID, sarg));
	return 0;
}

FN_TEST(sem_operations_in_new_ipc_ns)
{
	char *stack = malloc(STACK_SIZE);
	char *stack_top = stack + STACK_SIZE;

	pid_t pid = ASSERT_SUCC(clone(clone_semop_child_fn, stack_top,
				      CLONE_NEWIPC | SIGCHLD, NULL));

	int status;
	ASSERT_RES(waitpid(pid, &status, 0),
		   WIFEXITED(status) && WEXITSTATUS(status) == 0);
	free(stack);
}

// --- Test: Parent IPC namespace is unaffected by child namespace exit ---
//
// A child creates a semaphore in a new IPC namespace and exits without
// explicitly removing it. This test verifies only that the parent's IPC
// namespace remains unaffected after the child exits.

FN_TEST(sem_parent_namespace_unaffected_on_child_ns_exit)
{
	int parent_key = SEM_KEY_BASE + 8;
	int parent_semid = ASSERT_SUCC(create_sem(parent_key));
	ASSERT_SUCC(set_sem_val(parent_semid, 100));

	pid_t pid = ASSERT_SUCC(fork());

	if (pid == 0) {
		ASSERT_SUCC(unshare(CLONE_NEWIPC));

		// Create a semaphore in the new namespace and intentionally
		// do not remove it before exit.
		int child_key = SEM_KEY_BASE + 9;
		int child_semid = ASSERT_SUCC(create_sem(child_key));

		union semun arg;
		arg.val = 50;
		ASSERT_SUCC(semctl(child_semid, 0, SETVAL, arg));

		// Exit without cleaning up
		_exit(0);
	}

	int status;
	ASSERT_RES(waitpid(pid, &status, 0),
		   WIFEXITED(status) && WEXITSTATUS(status) == 0);

	// Parent's semaphore should still be intact
	ASSERT_RES(get_sem_val(parent_semid), _ret == 100);

	ASSERT_SUCC(remove_sem(parent_semid));
}
