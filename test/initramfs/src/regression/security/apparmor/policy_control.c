// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <ctype.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/capability.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/inotify.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/capability.h"

#define CMDLINE_BUFFER_SIZE 4096

static const char *CMDLINE_PATH = "/proc/cmdline";
static const char *APPARMOR_DIR = "/sys/kernel/security/apparmor";
static const char *APPARMOR_LOAD = "/sys/kernel/security/apparmor/.load";
static const char *APPARMOR_REMOVE = "/sys/kernel/security/apparmor/.remove";
static const char *APPARMOR_PROFILES = "/sys/kernel/security/apparmor/profiles";
static const char *APPARMOR_V5 =
	"/sys/kernel/security/apparmor/features/policy/versions/v5";
static const char *APPARMOR_POLICY_PROFILES =
	"/sys/kernel/security/apparmor/policy/profiles";

static const char *TEST_PROFILE_NAME = "regression_test";

enum {
	AA_U32 = 2,
	AA_NAME = 4,
	AA_STRING = 5,
	AA_STRUCT = 7,
	AA_STRUCTEND = 8,
};

static void read_cmdline(char cmdline[CMDLINE_BUFFER_SIZE])
{
	int fd = CHECK(open(CMDLINE_PATH, O_RDONLY));
	ssize_t len = CHECK(read(fd, cmdline, CMDLINE_BUFFER_SIZE - 1));

	cmdline[len] = '\0';
	CHECK(close(fd));
}

static char *trim(char *string)
{
	char *end;

	while (isspace((unsigned char)*string)) {
		string++;
	}

	end = string + strlen(string);
	while (end > string && isspace((unsigned char)*(end - 1))) {
		end--;
	}
	*end = '\0';

	return string;
}

static bool find_last_kv_param(const char *prefix,
			       char value[CMDLINE_BUFFER_SIZE])
{
	char cmdline[CMDLINE_BUFFER_SIZE];
	char *saveptr = NULL;
	bool found = false;
	size_t prefix_len = strlen(prefix);

	read_cmdline(cmdline);
	for (char *token = strtok_r(cmdline, " \n", &saveptr); token;
	     token = strtok_r(NULL, " \n", &saveptr)) {
		if (strncmp(token, prefix, prefix_len) != 0) {
			continue;
		}
		CHECK_WITH(snprintf(value, CMDLINE_BUFFER_SIZE, "%s",
				    token + prefix_len),
			   _ret >= 0 && _ret < CMDLINE_BUFFER_SIZE);
		found = true;
	}

	return found;
}

static bool module_list_contains(const char *list, const char *module_name)
{
	char list_copy[CMDLINE_BUFFER_SIZE];
	char *saveptr = NULL;

	CHECK_WITH(snprintf(list_copy, sizeof(list_copy), "%s", list),
		   _ret >= 0 && _ret < (int)sizeof(list_copy));
	for (char *module = strtok_r(list_copy, ",", &saveptr); module;
	     module = strtok_r(NULL, ",", &saveptr)) {
		if (strcmp(trim(module), module_name) == 0) {
			return true;
		}
	}

	return false;
}

static bool is_apparmor_enabled(void)
{
	char param[CMDLINE_BUFFER_SIZE] = "";

	if (find_last_kv_param("lsm=", param)) {
		return module_list_contains(param, "apparmor");
	}
	if (find_last_kv_param("security=", param)) {
		return strcmp(trim(param), "apparmor") == 0;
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

static void find_profile_dir(const char *prefix, char *out, size_t out_size)
{
	DIR *dir = CHECK_WITH(opendir(APPARMOR_POLICY_PROFILES), _ret != NULL);
	size_t prefix_len = strlen(prefix);
	bool found = false;

	for (;;) {
		struct dirent *ent = readdir(dir);
		if (!ent) {
			break;
		}
		if (strncmp(ent->d_name, prefix, prefix_len) == 0 &&
		    ent->d_name[prefix_len] == '.') {
			CHECK_WITH(snprintf(out, out_size, "%s/%s",
					    APPARMOR_POLICY_PROFILES,
					    ent->d_name),
				   _ret >= 0 && _ret < (int)out_size);
			found = true;
			break;
		}
	}

	CHECK(closedir(dir));
	CHECK_WITH(found ? 0 : -1, _ret == 0);
}

static size_t load_minimal_test_profile(uint8_t *blob, char *profile_dir,
					size_t dir_size, char *raw_path,
					size_t raw_size)
{
	size_t blob_len = build_minimal_profile(blob, TEST_PROFILE_NAME, 0);
	int load_fd = CHECK(open(APPARMOR_LOAD, O_WRONLY));

	CHECK_WITH(write(load_fd, blob, blob_len), _ret == (ssize_t)blob_len);
	CHECK(close(load_fd));

	find_profile_dir(TEST_PROFILE_NAME, profile_dir, dir_size);
	CHECK_WITH(snprintf(raw_path, raw_size, "%s/raw_data", profile_dir),
		   _ret >= 0 && _ret < (int)raw_size);
	return blob_len;
}

static void remove_test_profile_best_effort(void)
{
	int fd = open(APPARMOR_REMOVE, O_WRONLY);
	if (fd >= 0) {
		ssize_t ignored =
			write(fd, TEST_PROFILE_NAME, strlen(TEST_PROFILE_NAME));
		(void)ignored;
		close(fd);
	}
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

FN_TEST(policy_tree_requires_cap_mac_admin)
{
	SKIP_TEST_IF(!is_apparmor_enabled());

	DIR *privileged_dir =
		TEST_RES(opendir(APPARMOR_POLICY_PROFILES), _ret != NULL);
	pid_t child = TEST_SUCC(fork());
	if (child == 0) {
		drop_capability(CAP_MAC_ADMIN);

		errno = 0;
		CHECK_WITH(readdir(privileged_dir),
			   _ret == NULL && errno == EACCES);
		errno = 0;
		CHECK_WITH(opendir(APPARMOR_POLICY_PROFILES),
			   _ret == NULL && errno == EACCES);

		char missing_path[256];
		snprintf(missing_path, sizeof(missing_path), "%s/missing",
			 APPARMOR_POLICY_PROFILES);
		struct stat st;
		errno = 0;
		CHECK_WITH(stat(missing_path, &st),
			   _ret == -1 && errno == EACCES);
		_exit(EXIT_SUCCESS);
	}

	int status = 0;
	TEST_RES(waitpid(child, &status, 0),
		 WIFEXITED(status) && WEXITSTATUS(status) == 0);
	TEST_SUCC(closedir(privileged_dir));
}
END_TEST()

FN_TEST(raw_data_mode_preservation_and_inotify)
{
	SKIP_TEST_IF(!is_apparmor_enabled());

	uint8_t blob[256];
	char profile_dir[512];
	char raw_path[560];

	load_minimal_test_profile(blob, profile_dir, sizeof(profile_dir),
				  raw_path, sizeof(raw_path));

	TEST_SUCC(chmod(profile_dir, 0500));
	TEST_SUCC(chmod(raw_path, 0400));
	struct stat st;
	TEST_RES(stat(profile_dir, &st), (st.st_mode & 0777) == 0500);
	TEST_RES(stat(raw_path, &st), (st.st_mode & 0777) == 0400);

	int ifd = TEST_SUCC(inotify_init1(IN_NONBLOCK));
	int wd = TEST_SUCC(inotify_add_watch(ifd, raw_path, IN_OPEN));
	TEST_RES(inotify_add_watch(ifd, raw_path, IN_OPEN), _ret == wd);

	int data_fd = TEST_SUCC(open(raw_path, O_RDONLY));
	uint8_t event_buf[4096]
		__attribute__((aligned(__alignof__(struct inotify_event))));
	memset(event_buf, 0, sizeof(event_buf));
	ssize_t n = TEST_RES(read(ifd, event_buf, sizeof(event_buf)),
			     _ret >= (ssize_t)sizeof(struct inotify_event));
	if (n >= (ssize_t)sizeof(struct inotify_event)) {
		struct inotify_event ev;
		memcpy(&ev, event_buf, sizeof(ev));
		TEST_RES(ev.wd, _ret == wd && (ev.mask & IN_OPEN));
	}

	TEST_SUCC(close(data_fd));
	TEST_SUCC(inotify_rm_watch(ifd, wd));
	TEST_SUCC(close(ifd));
	remove_test_profile_best_effort();
}
END_TEST()

FN_TEST(raw_data_procfs_and_o_path_require_cap_mac_admin)
{
	SKIP_TEST_IF(!is_apparmor_enabled());

	uint8_t blob[256];
	char profile_dir[512];
	char raw_path[560];

	load_minimal_test_profile(blob, profile_dir, sizeof(profile_dir),
				  raw_path, sizeof(raw_path));

	int data_fd = TEST_SUCC(open(raw_path, O_RDONLY));
	TEST_SUCC(chmod(raw_path, 0444));
	int path_fd = TEST_SUCC(open(raw_path, O_PATH));
	int ifd = TEST_SUCC(inotify_init1(IN_NONBLOCK));

	pid_t child = TEST_SUCC(fork());
	if (child == 0) {
		CHECK(setuid(65534));
		int fds[2] = { data_fd, path_fd };
		for (int i = 0; i < 2; i++) {
			char fd_path[64];
			snprintf(fd_path, sizeof(fd_path), "/proc/self/fd/%d",
				 fds[i]);
			errno = 0;
			CHECK_WITH(access(fd_path, R_OK),
				   _ret == -1 && errno == EACCES);
			errno = 0;
			CHECK_WITH(inotify_add_watch(ifd, fd_path, IN_OPEN),
				   _ret == -1 && errno == EACCES);
		}
		_exit(EXIT_SUCCESS);
	}

	int status = 0;
	TEST_RES(waitpid(child, &status, 0),
		 WIFEXITED(status) && WEXITSTATUS(status) == 0);
	TEST_SUCC(close(ifd));
	TEST_SUCC(close(path_fd));
	TEST_SUCC(close(data_fd));
	remove_test_profile_best_effort();
}
END_TEST()

FN_TEST(raw_data_fd_pins_snapshot_across_remove)
{
	SKIP_TEST_IF(!is_apparmor_enabled());

	uint8_t blob[256];
	char profile_dir[512];
	char raw_path[560];
	size_t blob_len = load_minimal_test_profile(blob, profile_dir,
						    sizeof(profile_dir),
						    raw_path, sizeof(raw_path));

	int data_fd = TEST_SUCC(open(raw_path, O_RDONLY));
	DIR *pdir = TEST_RES(opendir(profile_dir), _ret != NULL);
	char rel_raw[64];
	snprintf(rel_raw, sizeof(rel_raw), "/proc/self/fd/%d/raw_data",
		 dirfd(pdir));
	struct stat st;
	TEST_SUCC(stat(rel_raw, &st));

	uint8_t read_buf[256];
	TEST_RES(read(data_fd, read_buf, sizeof(read_buf)),
		 _ret == (ssize_t)blob_len &&
			 memcmp(read_buf, blob, blob_len) == 0);
	TEST_RES(lseek(data_fd, 0, SEEK_END), _ret == (off_t)blob_len);

	int remove_fd = TEST_SUCC(open(APPARMOR_REMOVE, O_WRONLY));
	ssize_t name_len = (ssize_t)strlen(TEST_PROFILE_NAME);
	TEST_RES(write(remove_fd, TEST_PROFILE_NAME, name_len),
		 _ret == name_len);
	TEST_SUCC(close(remove_fd));

	rewinddir(pdir);
	bool saw_raw = false;
	for (;;) {
		struct dirent *ent = readdir(pdir);
		if (!ent) {
			break;
		}
		if (strcmp(ent->d_name, "raw_data") == 0) {
			saw_raw = true;
		}
	}
	TEST_RES(saw_raw ? 1 : 0, _ret == 0);
	TEST_ERRNO(stat(rel_raw, &st), ENOENT);
	TEST_ERRNO(open(raw_path, O_RDONLY), ENOENT);

	TEST_RES(lseek(data_fd, 0, SEEK_SET), _ret == 0);
	memset(read_buf, 0, sizeof(read_buf));
	TEST_RES(read(data_fd, read_buf, sizeof(read_buf)),
		 _ret == (ssize_t)blob_len &&
			 memcmp(read_buf, blob, blob_len) == 0);
	TEST_RES(lseek(data_fd, -1, SEEK_END), _ret == (off_t)(blob_len - 1));
	uint8_t last_byte = 0;
	TEST_RES(read(data_fd, &last_byte, 1),
		 _ret == 1 && last_byte == blob[blob_len - 1]);

	TEST_SUCC(closedir(pdir));
	TEST_SUCC(close(data_fd));
	remove_test_profile_best_effort();
}
END_TEST()

FN_TEST(control_files_transactional_write_offsets_and_pwrite)
{
	SKIP_TEST_IF(!is_apparmor_enabled());

	uint8_t blob[256];
	size_t blob_len = build_minimal_profile(blob, TEST_PROFILE_NAME, 0);
	ssize_t name_len = (ssize_t)strlen(TEST_PROFILE_NAME);

	int load_fd = TEST_SUCC(open(APPARMOR_LOAD, O_WRONLY));
	int remove_fd = TEST_SUCC(open(APPARMOR_REMOVE, O_WRONLY));

	TEST_RES(lseek(remove_fd, 0, SEEK_CUR), _ret == 0);
	for (int i = 0; i < 2; i++) {
		TEST_RES(write(load_fd, blob, blob_len),
			 _ret == (ssize_t)blob_len);
		TEST_RES(lseek(load_fd, 0, SEEK_CUR), _ret == 0);
		TEST_RES(write(remove_fd, TEST_PROFILE_NAME, name_len),
			 _ret == name_len);
	}

	TEST_ERRNO(pwrite(load_fd, blob, blob_len, 1), ESPIPE);
	TEST_RES(lseek(load_fd, 1, SEEK_SET), _ret == 1);
	TEST_RES(pwrite(load_fd, blob, blob_len, 0), _ret == (ssize_t)blob_len);
	TEST_RES(lseek(load_fd, 0, SEEK_CUR), _ret == 1);
	TEST_ERRNO(write(load_fd, blob, blob_len), ESPIPE);
	TEST_RES(lseek(load_fd, 0, SEEK_END), _ret == 0);

	TEST_RES(lseek(remove_fd, 1, SEEK_SET), _ret == 1);
	TEST_RES(pwrite(remove_fd, TEST_PROFILE_NAME, name_len, 0),
		 _ret == name_len);
	TEST_RES(lseek(remove_fd, 0, SEEK_CUR), _ret == 1);
	TEST_ERRNO(write(remove_fd, TEST_PROFILE_NAME, name_len), ESPIPE);

	TEST_SUCC(close(load_fd));
	TEST_SUCC(close(remove_fd));

	int profiles_fd = TEST_SUCC(open(APPARMOR_PROFILES, O_RDONLY));
	char list_buf[256] = { 0 };
	TEST_SUCC(read(profiles_fd, list_buf, sizeof(list_buf) - 1));
	TEST_RES(strstr(list_buf, TEST_PROFILE_NAME), _ret == NULL);
	TEST_SUCC(close(profiles_fd));

	remove_test_profile_best_effort();
}
END_TEST()
