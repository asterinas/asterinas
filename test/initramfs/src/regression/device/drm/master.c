// SPDX-License-Identifier: MPL-2.0

#include "../../common/by_subsystem/capability.h"
#include "common.h"

#include <sys/wait.h>

static int get_drm_magic(int fd, uint32_t *magic)
{
	struct drm_auth auth = { 0 };
	int ret = ioctl(fd, DRM_IOCTL_GET_MAGIC, &auth);

	*magic = auth.magic;
	return ret;
}

static int auth_drm_magic(int fd, uint32_t magic)
{
	struct drm_auth auth = {
		.magic = magic,
	};

	return ioctl(fd, DRM_IOCTL_AUTH_MAGIC, &auth);
}

FN_BEFORE_ALL(check_primary_node_available)
{
	int fd = open_drm_node_or_skip(DRM_CARD_DEVICE);

	ASSERT_SUCC(close(fd));
}

FN_TEST(master_ownership)
{
	int first_fd = ASSERT_SUCC(open(DRM_CARD_DEVICE, O_RDWR));
	int second_fd = ASSERT_SUCC(open(DRM_CARD_DEVICE, O_RDWR));

	ASSERT_SUCC(ioctl(first_fd, DRM_IOCTL_SET_MASTER));
	ASSERT_ERRNO(ioctl(second_fd, DRM_IOCTL_SET_MASTER), EBUSY);
	ASSERT_ERRNO(ioctl(second_fd, DRM_IOCTL_DROP_MASTER), EINVAL);

	ASSERT_SUCC(ioctl(first_fd, DRM_IOCTL_DROP_MASTER));
	ASSERT_ERRNO(ioctl(first_fd, DRM_IOCTL_DROP_MASTER), EINVAL);
	ASSERT_SUCC(ioctl(second_fd, DRM_IOCTL_SET_MASTER));
	ASSERT_ERRNO(ioctl(first_fd, DRM_IOCTL_SET_MASTER), EBUSY);
	ASSERT_SUCC(ioctl(second_fd, DRM_IOCTL_DROP_MASTER));
	ASSERT_SUCC(ioctl(first_fd, DRM_IOCTL_SET_MASTER));

	ASSERT_SUCC(close(second_fd));
	ASSERT_SUCC(close(first_fd));
}

FN_TEST(magic_authentication)
{
	int master_fd = ASSERT_SUCC(open(DRM_CARD_DEVICE, O_RDWR));
	int client_fd = ASSERT_SUCC(open(DRM_CARD_DEVICE, O_RDWR));
	uint32_t first_magic = 0;
	uint32_t second_magic = 0;

	ASSERT_RES(get_drm_magic(client_fd, &first_magic), first_magic != 0);
	ASSERT_RES(get_drm_magic(client_fd, &second_magic),
		   second_magic == first_magic);

	ASSERT_ERRNO(auth_drm_magic(client_fd, first_magic), EACCES);
	ASSERT_ERRNO(auth_drm_magic(master_fd, 0), EINVAL);
	ASSERT_SUCC(auth_drm_magic(master_fd, first_magic));
	ASSERT_ERRNO(auth_drm_magic(master_fd, first_magic), EINVAL);

	ASSERT_SUCC(close(client_fd));
	ASSERT_SUCC(close(master_fd));
}

FN_TEST(magic_ids_are_unique_per_client)
{
	int master_fd = ASSERT_SUCC(open(DRM_CARD_DEVICE, O_RDWR));
	int first_client_fd = ASSERT_SUCC(open(DRM_CARD_DEVICE, O_RDWR));
	int second_client_fd = ASSERT_SUCC(open(DRM_CARD_DEVICE, O_RDWR));
	uint32_t first_magic = 0;
	uint32_t second_magic = 0;

	ASSERT_RES(get_drm_magic(first_client_fd, &first_magic),
		   first_magic != 0);
	ASSERT_RES(get_drm_magic(second_client_fd, &second_magic),
		   second_magic != 0 && second_magic != first_magic);

	ASSERT_SUCC(auth_drm_magic(master_fd, first_magic));
	ASSERT_SUCC(auth_drm_magic(master_fd, second_magic));

	ASSERT_SUCC(close(second_client_fd));
	ASSERT_SUCC(close(first_client_fd));
	ASSERT_SUCC(close(master_fd));
}

FN_TEST(pending_magic_removed_on_close)
{
	int master_fd = ASSERT_SUCC(open(DRM_CARD_DEVICE, O_RDWR));
	int client_fd = ASSERT_SUCC(open(DRM_CARD_DEVICE, O_RDWR));
	uint32_t magic = 0;

	ASSERT_SUCC(get_drm_magic(client_fd, &magic));
	ASSERT_SUCC(close(client_fd));
	ASSERT_ERRNO(auth_drm_magic(master_fd, magic), EINVAL);

	ASSERT_SUCC(close(master_fd));
}

FN_TEST(master_context_survives_reacquisition)
{
	int master_fd = ASSERT_SUCC(open(DRM_CARD_DEVICE, O_RDWR));
	int client_fd = ASSERT_SUCC(open(DRM_CARD_DEVICE, O_RDWR));
	uint32_t magic = 0;

	ASSERT_SUCC(get_drm_magic(client_fd, &magic));
	ASSERT_SUCC(ioctl(master_fd, DRM_IOCTL_DROP_MASTER));
	ASSERT_SUCC(ioctl(master_fd, DRM_IOCTL_SET_MASTER));
	ASSERT_SUCC(auth_drm_magic(master_fd, magic));

	ASSERT_SUCC(close(client_fd));
	ASSERT_SUCC(close(master_fd));
}

FN_TEST(first_time_master_replaces_inherited_context)
{
	int old_master_fd = ASSERT_SUCC(open(DRM_CARD_DEVICE, O_RDWR));
	int new_master_fd = ASSERT_SUCC(open(DRM_CARD_DEVICE, O_RDWR));
	uint32_t old_magic = 0;

	ASSERT_SUCC(get_drm_magic(new_master_fd, &old_magic));
	ASSERT_SUCC(ioctl(old_master_fd, DRM_IOCTL_DROP_MASTER));
	ASSERT_SUCC(ioctl(new_master_fd, DRM_IOCTL_SET_MASTER));
	ASSERT_ERRNO(auth_drm_magic(new_master_fd, old_magic), EINVAL);

	/* Closing the new master must not release old_magic in its new context. */
	ASSERT_SUCC(close(new_master_fd));
	ASSERT_SUCC(ioctl(old_master_fd, DRM_IOCTL_SET_MASTER));
	ASSERT_SUCC(close(old_master_fd));
}

FN_TEST(master_context_is_isolated_during_handoff)
{
	int old_master_fd = ASSERT_SUCC(open(DRM_CARD_DEVICE, O_RDWR));
	int client_fd = ASSERT_SUCC(open(DRM_CARD_DEVICE, O_RDWR));
	int new_master_fd = ASSERT_SUCC(open(DRM_CARD_DEVICE, O_RDWR));
	uint32_t old_magic = 0;

	ASSERT_SUCC(get_drm_magic(client_fd, &old_magic));
	ASSERT_SUCC(ioctl(old_master_fd, DRM_IOCTL_DROP_MASTER));
	ASSERT_SUCC(ioctl(new_master_fd, DRM_IOCTL_SET_MASTER));

	ASSERT_ERRNO(auth_drm_magic(old_master_fd, old_magic), EACCES);
	ASSERT_ERRNO(auth_drm_magic(new_master_fd, old_magic), EINVAL);

	ASSERT_SUCC(ioctl(new_master_fd, DRM_IOCTL_DROP_MASTER));
	ASSERT_SUCC(ioctl(old_master_fd, DRM_IOCTL_SET_MASTER));
	ASSERT_SUCC(auth_drm_magic(old_master_fd, old_magic));

	ASSERT_SUCC(close(new_master_fd));
	ASSERT_SUCC(close(client_fd));
	ASSERT_SUCC(close(old_master_fd));
}

FN_TEST(master_control_requires_owner_or_sys_admin)
{
	int master_fd = ASSERT_SUCC(open(DRM_CARD_DEVICE, O_RDWR));
	pid_t child = ASSERT_SUCC(fork());
	int status;

	if (child == 0) {
		drop_capability(CAP_SYS_ADMIN);

		errno = 0;
		ASSERT_RES(ioctl(master_fd, DRM_IOCTL_SET_MASTER),
			   _ret == -1 && errno == EACCES);
		errno = 0;
		ASSERT_RES(ioctl(master_fd, DRM_IOCTL_DROP_MASTER),
			   _ret == -1 && errno == EACCES);
		_exit(EXIT_SUCCESS);
	}

	ASSERT_RES(waitpid(child, &status, 0),
		   _ret == child && WIFEXITED(status) &&
			   WEXITSTATUS(status) == EXIT_SUCCESS);
	ASSERT_SUCC(ioctl(master_fd, DRM_IOCTL_DROP_MASTER));
	ASSERT_SUCC(close(master_fd));
}

FN_TEST(master_owner_can_control_without_sys_admin)
{
	pid_t child = ASSERT_SUCC(fork());
	int status;

	if (child == 0) {
		int master_fd = ASSERT_SUCC(open(DRM_CARD_DEVICE, O_RDWR));

		drop_capability(CAP_SYS_ADMIN);
		ASSERT_SUCC(ioctl(master_fd, DRM_IOCTL_DROP_MASTER));
		ASSERT_SUCC(ioctl(master_fd, DRM_IOCTL_SET_MASTER));
		ASSERT_SUCC(close(master_fd));
		_exit(EXIT_SUCCESS);
	}

	ASSERT_RES(waitpid(child, &status, 0),
		   _ret == child && WIFEXITED(status) &&
			   WEXITSTATUS(status) == EXIT_SUCCESS);
}
