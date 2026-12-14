// SPDX-License-Identifier: MPL-2.0

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/test.h"
#include "fs_test.h"

#define BASE_DIR EXT_TEST_ROOT "/readdir_test"

FN_BEFORE_ALL(setup_base_dir)
{
	ASSERT_SUCC(mkdir(BASE_DIR, 0755));
}

FN_TEST(readdir_seekdir_resume)
{
	const char *dir = BASE_DIR "/seekdir_test";
	char path[256];
	const int num_files = 6;

	ASSERT_SUCC(mkdir(dir, 0755));
	for (int i = 0; i < num_files; i++) {
		snprintf(path, sizeof(path), "%s/file_%03d", dir, i);
		int fd = ASSERT_SUCC(open(path, O_CREAT | O_WRONLY, 0644));
		ASSERT_SUCC(close(fd));
	}

	DIR *dp = ASSERT_SUCC(opendir(dir));

	struct dirent *ent;
	int skip = 3;
	for (int i = 0; i < skip; i++)
		ent = ASSERT_RES(readdir(dp), _ret != NULL);

	long saved_pos = ASSERT_RES(telldir(dp), _ret >= 0);

	char first_remaining[256] = { 0 };
	ent = ASSERT_RES(readdir(dp), _ret != NULL);
	snprintf(first_remaining, sizeof(first_remaining), "%s", ent->d_name);
	ASSERT_SUCC(closedir(dp));

	dp = ASSERT_SUCC(opendir(dir));

	seekdir(dp, saved_pos);
	ASSERT_RES(readdir(dp),
		   _ret != NULL && strcmp(_ret->d_name, first_remaining) == 0);
	ASSERT_SUCC(closedir(dp));

	for (int i = num_files - 1; i >= 0; i--) {
		snprintf(path, sizeof(path), "%s/file_%03d", dir, i);
		ASSERT_SUCC(unlink(path));
	}
	ASSERT_SUCC(rmdir(dir));
}

FN_TEST(mkdir_contains_dot_dotdot)
{
	const char *dir = BASE_DIR "/dot_dotdot";

	ASSERT_SUCC(mkdir(dir, 0755));

	DIR *dp = ASSERT_SUCC(opendir(dir));

	struct dirent *ent;
	int count = 0;
	int found_dot = 0, found_dotdot = 0;
	while ((ent = readdir(dp)) != NULL) {
		if (strcmp(ent->d_name, ".") == 0)
			found_dot = 1;
		else if (strcmp(ent->d_name, "..") == 0)
			found_dotdot = 1;
		count++;
	}
	ASSERT_SUCC(closedir(dp));

	ASSERT_RES(count, _ret == 2);
	ASSERT_RES(found_dot, _ret == 1);
	ASSERT_RES(found_dotdot, _ret == 1);

	ASSERT_SUCC(rmdir(dir));
}

FN_TEST(dir_growth_many_files)
{
	const char *dir = BASE_DIR "/many_files";
	const int num_files = 200;
	char path[256];

	ASSERT_SUCC(mkdir(dir, 0755));

	for (int i = 0; i < num_files; i++) {
		snprintf(path, sizeof(path), "%s/file_%03d", dir, i);
		int fd = ASSERT_SUCC(open(path, O_CREAT | O_WRONLY, 0644));
		ASSERT_SUCC(close(fd));
	}

	DIR *dp = ASSERT_SUCC(opendir(dir));

	int count = 0;
	while (readdir(dp) != NULL)
		count++;
	ASSERT_SUCC(closedir(dp));

	ASSERT_RES(count, _ret == num_files + 2);

	for (int i = num_files - 1; i >= 0; i--) {
		snprintf(path, sizeof(path), "%s/file_%03d", dir, i);
		ASSERT_SUCC(unlink(path));
	}
	ASSERT_SUCC(rmdir(dir));
}

FN_TEST(dot_dotdot_semantics)
{
	const char *parent = BASE_DIR "/parent";
	const char *child = BASE_DIR "/parent/child";
	struct stat st_parent, st_child, st_dot, st_dotdot;
	char dot_path[256], dotdot_path[256];

	ASSERT_SUCC(mkdir(parent, 0755));
	ASSERT_SUCC(mkdir(child, 0755));

	ASSERT_SUCC(stat(parent, &st_parent));
	ASSERT_SUCC(stat(child, &st_child));

	snprintf(dot_path, sizeof(dot_path), "%s/.", child);
	snprintf(dotdot_path, sizeof(dotdot_path), "%s/..", child);

	ASSERT_RES(stat(dot_path, &st_dot),
		   (ino_t)st_dot.st_ino == (ino_t)st_child.st_ino);
	ASSERT_RES(stat(dotdot_path, &st_dotdot),
		   (ino_t)st_dotdot.st_ino == (ino_t)st_parent.st_ino);

	ASSERT_SUCC(rmdir(child));
	ASSERT_SUCC(rmdir(parent));
}

FN_AFTER_ALL(cleanup_base_dir)
{
	ASSERT_SUCC(rmdir(BASE_DIR));
}
