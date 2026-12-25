// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/vfs.h>
#include <unistd.h>

#include "../../common/test.h"

static char base_dir[PATH_MAX];
static char valid_file[PATH_MAX];
static char orig_cwd[PATH_MAX];

static size_t name_max;
static char name_valid[PATH_MAX];
static char name_valid2[PATH_MAX];
static char name_too_long[PATH_MAX];
static char name_large[PATH_MAX * 2];

static const char *get_test_tmpdir(void)
{
	const char *dir = getenv("TEST_TMPDIR");
	return dir ? dir : "/tmp";
}

static void ensure_dir(const char *path)
{
	ASSERT_RES(mkdir(path, 0755), _ret >= 0 || errno == EEXIST);
}

static void remove_file_if_exists(const char *path)
{
	ASSERT_RES(unlink(path), _ret >= 0 || errno == ENOENT);
}

static void remove_dir_if_exists(const char *path)
{
	ASSERT_RES(rmdir(path), _ret >= 0 || errno == ENOENT);
}

FN_BEFORE_ALL(prepare_name_max_env)
{
	const char *tmpdir = get_test_tmpdir();
	fprintf(stderr, "fixture=%s\n", tmpdir);

	ASSERT_RES(snprintf(base_dir, sizeof(base_dir), "%s/name_max", tmpdir),
		   _ret > 0 && (size_t)_ret < sizeof(base_dir));
	ASSERT_RES(snprintf(valid_file, sizeof(valid_file), "%s/valid_file",
			    base_dir),
		   _ret > 0 && (size_t)_ret < sizeof(valid_file));

	remove_file_if_exists(valid_file);
	remove_dir_if_exists(base_dir);

	ensure_dir(base_dir);
	int fd = ASSERT_SUCC(creat(valid_file, 0644));
	ASSERT_SUCC(close(fd));

	struct statfs st;
	ASSERT_RES(statfs(base_dir, &st), _ret == 0);
	name_max = (size_t)st.f_namelen;
	ASSERT_RES(name_max, name_max > 0 && name_max < PATH_MAX);

	memset(name_valid, 'a', name_max);
	name_valid[name_max] = '\0';

	memset(name_valid2, 'b', name_max);
	name_valid2[name_max] = '\0';

	memset(name_too_long, 'c', name_max + 1);
	name_too_long[name_max + 1] = '\0';

	memset(name_large, 'd', name_max + 256);
	name_large[name_max + 256] = '\0';

	ASSERT_RES(getcwd(orig_cwd, sizeof(orig_cwd)), _ret != NULL);
	ASSERT_SUCC(chdir(base_dir));
}

FN_TEST(creation_name_too_long)
{
	ASSERT_ERRNO(open(name_too_long, O_CREAT | O_WRONLY, 0644),
		     ENAMETOOLONG);
	ASSERT_ERRNO(creat(name_too_long, 0644), ENAMETOOLONG);
	ASSERT_ERRNO(mkdir(name_too_long, 0755), ENAMETOOLONG);
	ASSERT_ERRNO(mknod(name_too_long, S_IFREG | 0644, 0), ENAMETOOLONG);
	ASSERT_ERRNO(symlink("target", name_too_long), ENAMETOOLONG);
	ASSERT_ERRNO(link(valid_file, name_too_long), ENAMETOOLONG);
}

FN_TEST(removal_name_too_long)
{
	ASSERT_ERRNO(unlink(name_too_long), ENAMETOOLONG);
	ASSERT_ERRNO(rmdir(name_too_long), ENAMETOOLONG);

	char slash_path[PATH_MAX + 16];
	ASSERT_RES(snprintf(slash_path, sizeof(slash_path), "%s/",
			    name_too_long),
		   _ret > 0 && (size_t)_ret < sizeof(slash_path));
	ASSERT_ERRNO(rmdir(slash_path), ENAMETOOLONG);
	ASSERT_ERRNO(unlink(slash_path), ENAMETOOLONG);
}

FN_TEST(lookup_and_access_name_too_long)
{
	struct stat st;
	ASSERT_ERRNO(open(name_too_long, O_RDONLY), ENAMETOOLONG);
	ASSERT_ERRNO(stat(name_too_long, &st), ENAMETOOLONG);
	ASSERT_ERRNO(lstat(name_too_long, &st), ENAMETOOLONG);
	ASSERT_ERRNO(access(name_too_long, F_OK), ENAMETOOLONG);

	ASSERT_ERRNO(rename(name_too_long, valid_file), ENAMETOOLONG);
	ASSERT_ERRNO(rename(valid_file, name_too_long), ENAMETOOLONG);
}

FN_TEST(path_variants_and_dirfd_name_too_long)
{
	char abs_path[PATH_MAX + 512];
	ASSERT_RES(snprintf(abs_path, sizeof(abs_path), "%s/%s", base_dir,
			    name_too_long),
		   _ret > 0 && (size_t)_ret < sizeof(abs_path));
	ASSERT_ERRNO(open(abs_path, O_CREAT | O_WRONLY, 0644), ENAMETOOLONG);
	ASSERT_ERRNO(mkdir(abs_path, 0755), ENAMETOOLONG);
	ASSERT_ERRNO(unlink(abs_path), ENAMETOOLONG);
	ASSERT_ERRNO(rmdir(abs_path), ENAMETOOLONG);

	char sub_dir[PATH_MAX + 64];
	ASSERT_RES(snprintf(sub_dir, sizeof(sub_dir), "%s/sub_dir", base_dir),
		   _ret > 0 && (size_t)_ret < sizeof(sub_dir));
	remove_dir_if_exists(sub_dir);
	ASSERT_SUCC(mkdir(sub_dir, 0755));

	char prefixed_path[PATH_MAX + 512];
	ASSERT_RES(snprintf(prefixed_path, sizeof(prefixed_path), "%s/%s",
			    sub_dir, name_too_long),
		   _ret > 0 && (size_t)_ret < sizeof(prefixed_path));
	ASSERT_ERRNO(unlink(prefixed_path), ENAMETOOLONG);
	ASSERT_ERRNO(rmdir(prefixed_path), ENAMETOOLONG);

	int dirfd = ASSERT_SUCC(open(sub_dir, O_RDONLY | O_DIRECTORY));
	ASSERT_ERRNO(openat(dirfd, name_too_long, O_CREAT | O_WRONLY, 0644),
		     ENAMETOOLONG);
	ASSERT_ERRNO(mkdirat(dirfd, name_too_long, 0755), ENAMETOOLONG);
	ASSERT_ERRNO(unlinkat(dirfd, name_too_long, 0), ENAMETOOLONG);
	ASSERT_ERRNO(unlinkat(dirfd, name_too_long, AT_REMOVEDIR),
		     ENAMETOOLONG);
	ASSERT_SUCC(close(dirfd));

	ASSERT_SUCC(rmdir(sub_dir));

	char inter_path[PATH_MAX + 512];
	ASSERT_RES(snprintf(inter_path, sizeof(inter_path), "%s/%s/child",
			    base_dir, name_too_long),
		   _ret > 0 && (size_t)_ret < sizeof(inter_path));
	ASSERT_ERRNO(open(inter_path, O_RDONLY), ENAMETOOLONG);
	ASSERT_ERRNO(unlink(inter_path), ENAMETOOLONG);
	ASSERT_ERRNO(rmdir(inter_path), ENAMETOOLONG);

	char large_path[PATH_MAX + 1024];
	ASSERT_RES(snprintf(large_path, sizeof(large_path), "%s/%s", base_dir,
			    name_large),
		   _ret > 0 && (size_t)_ret < sizeof(large_path));
	ASSERT_ERRNO(open(large_path, O_CREAT | O_WRONLY, 0644), ENAMETOOLONG);
	ASSERT_ERRNO(unlink(large_path), ENAMETOOLONG);
	ASSERT_ERRNO(rmdir(large_path), ENAMETOOLONG);
}

FN_TEST(boundary_name_max)
{
	int fd = ASSERT_SUCC(creat(name_valid, 0644));
	ASSERT_SUCC(close(fd));

	struct stat st;
	ASSERT_SUCC(stat(name_valid, &st));
	int fd_ro = ASSERT_SUCC(open(name_valid, O_RDONLY));
	ASSERT_SUCC(close(fd_ro));

	ASSERT_SUCC(rename(name_valid, name_valid2));
	ASSERT_SUCC(unlink(name_valid2));

	ASSERT_SUCC(mkdir(name_valid, 0755));
	ASSERT_SUCC(stat(name_valid, &st));
	ASSERT_SUCC(rename(name_valid, name_valid2));
	ASSERT_SUCC(rmdir(name_valid2));
}

FN_AFTER_ALL(cleanup_name_max_env)
{
	if (orig_cwd[0] != '\0') {
		ASSERT_SUCC(chdir(orig_cwd));
	}
	remove_file_if_exists(valid_file);

	char sub_dir[PATH_MAX + 64];
	ASSERT_RES(snprintf(sub_dir, sizeof(sub_dir), "%s/sub_dir", base_dir),
		   _ret > 0 && (size_t)_ret < sizeof(sub_dir));
	remove_dir_if_exists(sub_dir);

	remove_dir_if_exists(base_dir);
}
