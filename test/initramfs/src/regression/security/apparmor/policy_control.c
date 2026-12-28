// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <linux/capability.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/capability.h"
#include "../../common/lsm_cmdline.h"

static const char *APPARMOR_DIR = "/sys/kernel/security/apparmor";
static const char *APPARMOR_LOAD = "/sys/kernel/security/apparmor/.load";
static const char *APPARMOR_REMOVE = "/sys/kernel/security/apparmor/.remove";
static const char *APPARMOR_PROFILES = "/sys/kernel/security/apparmor/profiles";
static const char *APPARMOR_V5 =
	"/sys/kernel/security/apparmor/features/policy/versions/v5";

static const char *TEST_PROFILE_NAME = "regression_test";

enum {
	AA_U32 = 2,
	AA_NAME = 4,
	AA_STRING = 5,
	AA_STRUCT = 7,
	AA_STRUCTEND = 8,
};

static bool is_apparmor_enabled(void)
{
	char param[CMDLINE_BUFFER_SIZE] = "";

	if (find_last_cmdline_param("lsm=", param)) {
		return lsm_list_contains(param, "apparmor");
	}

	if (find_last_cmdline_param("security=", param)) {
		return strcmp(trim_whitespace(param), "apparmor") == 0;
	}
	return false;
}

static size_t append_u8(uint8_t *buf, size_t off, uint8_t value)
{
	buf[off] = value;
	return off + 1;
}

static size_t append_u16_le(uint8_t *buf, size_t off, uint16_t value)
{
	buf[off] = (uint8_t)(value & 0xff);
	buf[off + 1] = (uint8_t)((value >> 8) & 0xff);
	return off + 2;
}

static size_t append_u32_tag(uint8_t *buf, size_t off, uint32_t value)
{
	off = append_u8(buf, off, AA_U32);
	buf[off] = (uint8_t)(value & 0xff);
	buf[off + 1] = (uint8_t)((value >> 8) & 0xff);
	buf[off + 2] = (uint8_t)((value >> 16) & 0xff);
	buf[off + 3] = (uint8_t)((value >> 24) & 0xff);
	return off + 4;
}

static size_t append_chunk(uint8_t *buf, size_t off, uint8_t code,
			   const char *str)
{
	size_t len = strlen(str) + 1;

	off = append_u8(buf, off, code);
	off = append_u16_le(buf, off, (uint16_t)len);
	memcpy(buf + off, str, len);
	return off + len;
}

static size_t build_minimal_profile(uint8_t *buf, const char *name,
				    uint32_t cap0)
{
	size_t off = 0;

	off = append_chunk(buf, off, AA_NAME, "version");
	off = append_u32_tag(buf, off, 5);
	off = append_chunk(buf, off, AA_NAME, "profile");
	off = append_u8(buf, off, AA_STRUCT);
	off = append_chunk(buf, off, AA_STRING, name);
	off = append_chunk(buf, off, AA_NAME, "flags");
	off = append_u8(buf, off, AA_STRUCT);
	off = append_u32_tag(buf, off, 0);
	off = append_u32_tag(buf, off, 0);
	off = append_u32_tag(buf, off, 0);
	off = append_u8(buf, off, AA_STRUCTEND);
	off = append_u32_tag(buf, off, cap0);
	for (int i = 1; i < 4; i++) {
		off = append_u32_tag(buf, off, 0);
	}
	off = append_chunk(buf, off, AA_NAME, "caps64");
	off = append_u8(buf, off, AA_STRUCT);
	for (int i = 0; i < 4; i++) {
		off = append_u32_tag(buf, off, 0);
	}
	off = append_u8(buf, off, AA_STRUCTEND);
	off = append_u8(buf, off, AA_STRUCTEND);
	return off;
}

FN_TEST(securityfs_mount_and_apparmor_visibility)
{
	struct stat st;

	TEST_RES(stat("/sys/kernel/security", &st), S_ISDIR(st.st_mode));

	if (!is_apparmor_enabled()) {
		TEST_ERRNO(stat(APPARMOR_DIR, &st), ENOENT);
	} else {
		int fd = TEST_SUCC(open(APPARMOR_V5, O_RDONLY));
		char buf[16] = { 0 };
		TEST_RES(read(fd, buf, sizeof(buf) - 1),
			 _ret == 4 && strcmp(buf, "yes\n") == 0);
		TEST_SUCC(close(fd));
	}
}
END_TEST()

FN_TEST(abi_malformed_and_unsupported_rejected)
{
	SKIP_TEST_IF(!is_apparmor_enabled());

	uint8_t bad_cap[256];
	size_t bad_cap_len =
		build_minimal_profile(bad_cap, TEST_PROFILE_NAME, 1);
	int load_fd = TEST_SUCC(open(APPARMOR_LOAD, O_WRONLY));

	TEST_ERRNO(write(load_fd, "bad", 3), EPROTO);
	TEST_ERRNO(write(load_fd, bad_cap, bad_cap_len), EOPNOTSUPP);
	TEST_SUCC(close(load_fd));
}
END_TEST()

FN_TEST(control_files_require_cap_mac_admin)
{
	SKIP_TEST_IF(!is_apparmor_enabled());

	uint8_t blob[256];
	size_t blob_len = build_minimal_profile(blob, TEST_PROFILE_NAME, 0);
	ssize_t name_len = (ssize_t)strlen(TEST_PROFILE_NAME);

	int inherited_fd = CHECK(open(APPARMOR_PROFILES, O_RDONLY));
	pid_t child = CHECK(fork());
	if (child == 0) {
		drop_capability(CAP_MAC_ADMIN);

		int load_fd = CHECK(open(APPARMOR_LOAD, O_WRONLY));
		CHECK_WITH(write(load_fd, blob, blob_len),
			   _ret == -1 && errno == EACCES);
		CHECK(close(load_fd));

		int remove_fd = CHECK(open(APPARMOR_REMOVE, O_WRONLY));
		CHECK_WITH(write(remove_fd, TEST_PROFILE_NAME, name_len),
			   _ret == -1 && errno == EACCES);
		CHECK(close(remove_fd));

		// An open file must not retain the caller's former privileges.
		char buf[64] = { 0 };
		CHECK_WITH(read(inherited_fd, buf, sizeof(buf) - 1),
			   _ret == -1 && errno == EACCES);
		CHECK(close(inherited_fd));

		int profiles_fd = CHECK(open(APPARMOR_PROFILES, O_RDONLY));
		CHECK_WITH(read(profiles_fd, buf, sizeof(buf) - 1),
			   _ret == -1 && errno == EACCES);
		CHECK(close(profiles_fd));

		int v5_fd = CHECK(open(APPARMOR_V5, O_RDONLY));
		char v5_buf[16] = { 0 };
		CHECK_WITH(read(v5_fd, v5_buf, sizeof(v5_buf) - 1),
			   _ret == 4 && strcmp(v5_buf, "yes\n") == 0);
		CHECK(close(v5_fd));

		_exit(EXIT_SUCCESS);
	}

	TEST_SUCC(close(inherited_fd));
	int status = 0;
	TEST_RES(waitpid(child, &status, 0),
		 WIFEXITED(status) && WEXITSTATUS(status) == 0);
}
END_TEST()

FN_TEST(control_files_load_list_remove_and_offsets)
{
	SKIP_TEST_IF(!is_apparmor_enabled());

	uint8_t blob[256];
	size_t blob_len = build_minimal_profile(blob, TEST_PROFILE_NAME, 0);
	ssize_t name_len = (ssize_t)strlen(TEST_PROFILE_NAME);

	int load_fd = CHECK(open(APPARMOR_LOAD, O_WRONLY));
	int remove_fd = CHECK(open(APPARMOR_REMOVE, O_WRONLY));

	TEST_RES(lseek(remove_fd, 0, SEEK_CUR), _ret == 0);
	for (int i = 0; i < 2; i++) {
		// Only remove a profile that this test successfully loaded.
		if (TEST_RES(write(load_fd, blob, blob_len),
			     _ret == (ssize_t)blob_len) != (ssize_t)blob_len) {
			goto close_controls;
		}
		TEST_RES(lseek(load_fd, 0, SEEK_CUR), _ret == 0);
		TEST_ERRNO(write(load_fd, blob, blob_len), EEXIST);

		int profiles_fd = TEST_SUCC(open(APPARMOR_PROFILES, O_RDONLY));
		char list_buf[256] = { 0 };
		TEST_SUCC(read(profiles_fd, list_buf, sizeof(list_buf) - 1));
		TEST_RES(strstr(list_buf, "regression_test (enforce)\n"),
			 _ret != NULL);
		TEST_SUCC(close(profiles_fd));

		TEST_RES(write(remove_fd, TEST_PROFILE_NAME, name_len),
			 _ret == name_len);
		TEST_ERRNO(write(remove_fd, TEST_PROFILE_NAME, name_len),
			   ENOENT);
	}

	TEST_ERRNO(pwrite(load_fd, blob, blob_len, 1), ESPIPE);
	if (TEST_RES(pwrite(load_fd, blob, blob_len, 0),
		     _ret == (ssize_t)blob_len) != (ssize_t)blob_len) {
		goto close_controls;
	}
	TEST_RES(lseek(load_fd, 0, SEEK_CUR), _ret == 0);

	TEST_ERRNO(pwrite(remove_fd, TEST_PROFILE_NAME, name_len, 1), ESPIPE);
	TEST_RES(pwrite(remove_fd, TEST_PROFILE_NAME, name_len, 0),
		 _ret == name_len);
	TEST_RES(lseek(remove_fd, 0, SEEK_CUR), _ret == 0);

	int profiles_fd = TEST_SUCC(open(APPARMOR_PROFILES, O_RDONLY));
	char list_buf[256] = { 0 };
	TEST_SUCC(read(profiles_fd, list_buf, sizeof(list_buf) - 1));
	TEST_RES(strstr(list_buf, TEST_PROFILE_NAME), _ret == NULL);
	TEST_SUCC(close(profiles_fd));

close_controls:
	TEST_SUCC(close(load_fd));
	TEST_SUCC(close(remove_fd));
}
END_TEST()
