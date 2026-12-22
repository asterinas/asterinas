// SPDX-License-Identifier: MPL-2.0

/*
 * Squashfs core functional tests: mount and superblock, directory walking,
 * uncompressed and compressed reads, fragments, sparse files, special inodes,
 * and extended attributes.
 */

#define _GNU_SOURCE

#include <sys/sysmacros.h>
#include <sys/wait.h>

#include "../../common/capability.h"
#include "sqfs_test.h"

FN_TEST(mount_and_superblock)
{
	struct stat status;
	struct statfs fs;

	TEST_SUCC(sqfs_mount(SQFS_IMG_BASE_PLAIN));

	TEST_SUCC(statfs(SQFS_MOUNT_POINT, &fs));
	TEST_RES(fs.f_type, _ret == SQFS_MAGIC);
	TEST_RES(fs.f_bsize, _ret == SQFS_BLOCK_SIZE_128K);
	TEST_RES(fs.f_blocks, _ret == 1);
	TEST_RES(fs.f_bfree, _ret == 0);
	TEST_RES(fs.f_bavail, _ret == 0);
	TEST_RES(fs.f_files, _ret == 8);
	TEST_RES(fs.f_ffree, _ret == 0);
	TEST_RES(fs.f_namelen, _ret == 256);

	TEST_SUCC(sqfs_lstat("/", &status));
	TEST_RES(status.st_mode, _ret == (S_IFDIR | 0755));
	TEST_RES(status.st_size, _ret == 120);
	TEST_RES(status.st_nlink, _ret == 3);
	TEST_RES(status.st_blocks, _ret == 0);
	TEST_RES(status.st_uid, _ret == 0);
	TEST_RES(status.st_gid, _ret == 0);
	TEST_RES(status.st_atime, _ret == SQFS_EPOCH);
	TEST_RES(status.st_mtime, _ret == SQFS_EPOCH);
	TEST_RES(status.st_ctime, _ret == SQFS_EPOCH);
	TEST_RES(status.st_atim.tv_nsec, _ret == 0);
	TEST_RES(status.st_mtim.tv_nsec, _ret == 0);
	TEST_RES(status.st_ctim.tv_nsec, _ret == 0);

	TEST_ERRNO(open(SQFS_MOUNT_POINT "/f_root.txt", O_WRONLY), EROFS);
	TEST_ERRNO(open(SQFS_MOUNT_POINT "/f_new.txt", O_CREAT | O_WRONLY,
			0644),
		   EROFS);
	TEST_ERRNO(mkdir(SQFS_MOUNT_POINT "/d_new", 0755), EROFS);
	TEST_ERRNO(unlink(SQFS_MOUNT_POINT "/f_root.txt"), EROFS);
	TEST_ERRNO(rename(SQFS_MOUNT_POINT "/f_root.txt",
			  SQFS_MOUNT_POINT "/f_renamed.txt"),
		   EROFS);
	TEST_ERRNO(truncate(SQFS_MOUNT_POINT "/f_root.txt", 0), EROFS);

	TEST_SUCC(sqfs_umount());
}
END_TEST()

FN_TEST(readdir_and_lookup)
{
	static const char *const names[] = { ".",
					     "..",
					     "f_4k.bin",
					     "f_empty.bin",
					     "f_oneblock.bin",
					     "f_root.txt",
					     "f_small.txt",
					     "sub" };
	static const unsigned char types[] = { DT_DIR, DT_DIR, DT_REG, DT_REG,
					       DT_REG, DT_REG, DT_REG, DT_DIR };
	struct sqfs_dirent entries[16];
	struct stat root;
	struct stat status;
	size_t count = 0;
	size_t index;
	int fd;

	TEST_SUCC(sqfs_mount(SQFS_IMG_BASE_PLAIN));

	TEST_SUCC(sqfs_readdir("/", entries, 16, &count));
	TEST_RES(count, _ret == 8);
	for (index = 0; index < 8 && index < count; index++) {
		char path[SQFS_PATH_LEN];

		TEST_RES(strcmp(entries[index].name, names[index]), _ret == 0);
		TEST_RES(entries[index].type, _ret == types[index]);
		if (index == 1)
			continue;
		snprintf(path, sizeof(path), "/%.*s",
			 (int)sizeof(entries[index].name) - 1,
			 entries[index].name);
		TEST_SUCC(sqfs_lstat(path, &status));
		TEST_RES(entries[index].ino,
			 _ret == (unsigned long long)status.st_ino);
	}
	TEST_SUCC(sqfs_lstat("/", &root));
	TEST_RES(entries[0].ino, _ret == (unsigned long long)root.st_ino);
	TEST_RES(sqfs_stat_is("/sub", (S_IFDIR | 0750), 35, 2, 0, 0),
		 _ret == 0);
	TEST_RES(sqfs_owner_is("/sub", 1000, 1001), _ret == 0);

	fd = TEST_SUCC(open(SQFS_MOUNT_POINT "/f_4k.bin", O_RDONLY));
	TEST_SUCC(fstat(fd, &status));
	TEST_RES(S_ISREG(status.st_mode), _ret == 1);
	close(fd);
	TEST_ERRNO(sqfs_lstat("/absent.txt", &status), ENOENT);

	TEST_SUCC(sqfs_umount());
}
END_TEST()

FN_TEST(file_reads)
{
	struct stat status;

	TEST_SUCC(sqfs_mount(SQFS_IMG_BASE_PLAIN));

	TEST_SUCC(sqfs_lstat("/f_empty.bin", &status));
	TEST_RES(status.st_size, _ret == 0);
	TEST_RES(status.st_blocks, _ret == 0);
	TEST_RES(sqfs_check_eof("/f_empty.bin", 0), _ret == 0);

	TEST_RES(sqfs_stat_is("/f_small.txt", (S_IFREG | 0600), 27, 1, 1, 0),
		 _ret == 0);
	TEST_RES(sqfs_owner_is("/f_small.txt", 1234, 5678), _ret == 0);
	TEST_RES(sqfs_check_text("/f_small.txt", "squashfs zero slice corpus\n",
				 27),
		 _ret == 0);

	TEST_RES(sqfs_stat_is("/f_4k.bin", (S_IFREG | 0644), 4096, 1, 8, 0),
		 _ret == 0);
	TEST_RES(sqfs_check_pattern("/f_4k.bin", 0, 4096, SQFS_TAG_F_4K),
		 _ret == 0);

	TEST_RES(sqfs_stat_is("/f_oneblock.bin", (S_IFREG | 0644), 100000, 1,
			      196, 0),
		 _ret == 0);
	TEST_RES(sqfs_check_pattern("/f_oneblock.bin", 0, 100000,
				    SQFS_TAG_F_ONEBLOCK),
		 _ret == 0);
	TEST_RES(sqfs_check_pattern("/f_oneblock.bin", 99990, 10,
				    SQFS_TAG_F_ONEBLOCK),
		 _ret == 0);
	TEST_RES(sqfs_check_eof("/f_oneblock.bin", 100000), _ret == 0);

	TEST_SUCC(sqfs_umount());
}
END_TEST()

FN_TEST(fragment_reads)
{
	size_t index;

	TEST_SUCC(sqfs_mount(SQFS_IMG_GZIP_FRAG));

	for (index = 0;
	     index < sizeof(sqfs_frag_shared) / sizeof(sqfs_frag_shared[0]);
	     index++)
		TEST_RES(sqfs_check_pattern(sqfs_frag_shared[index].path, 0,
					    sqfs_frag_shared[index].size,
					    sqfs_frag_shared[index].tag),
			 _ret == 0);

	TEST_RES(sqfs_stat_is("/t_exact128k.bin", (S_IFREG | 0644),
			      SQFS_BLOCK_SIZE_128K, 1, 256, 0),
		 _ret == 0);
	TEST_RES(sqfs_check_pattern("/t_exact128k.bin", 0, SQFS_BLOCK_SIZE_128K,
				    SQFS_TAG_EXACT128K),
		 _ret == 0);

	TEST_RES(sqfs_stat_is("/t_multi.bin", (S_IFREG | 0644), SQFS_MULTI_SIZE,
			      1, 522, 0),
		 _ret == 0);
	TEST_RES(sqfs_check_pattern("/t_multi.bin", 0, SQFS_MULTI_SIZE,
				    SQFS_TAG_MULTI),
		 _ret == 0);
	TEST_RES(sqfs_check_pattern("/t_multi.bin", 262144, 5000,
				    SQFS_TAG_MULTI),
		 _ret == 0);
	TEST_RES(sqfs_check_eof("/t_multi.bin", SQFS_MULTI_SIZE), _ret == 0);

	TEST_SUCC(sqfs_umount());
}
END_TEST()

FN_TEST(sparse_reads)
{
	TEST_SUCC(sqfs_mount(SQFS_IMG_GZIP_B4K_SPARSE));
	TEST_RES(sqfs_stat_is("/f_hole100", (S_IFREG | 0644), 100, 1, 1, 0),
		 _ret == 0);
	TEST_RES(sqfs_check_fill("/f_hole100", 0, 100, 0), _ret == 0);
	TEST_RES(sqfs_stat_is("/f_hole5000", (S_IFREG | 0644), 5000, 1, 1, 0),
		 _ret == 0);
	TEST_RES(sqfs_stat_is("/f_hole10000", (S_IFREG | 0644), 10000, 1, 1, 0),
		 _ret == 0);
	TEST_RES(sqfs_stat_is("/f_hole64k", (S_IFREG | 0644), 65536, 1, 1, 0),
		 _ret == 0);
	TEST_RES(sqfs_check_fill("/f_hole64k", 0, 65536, 0), _ret == 0);
	TEST_RES(sqfs_stat_is("/f_hole100001", (S_IFREG | 0644), 100001, 1, 1,
			      0),
		 _ret == 0);
	TEST_RES(sqfs_check_fill("/f_midhole16k", 0, 4096, 'M'), _ret == 0);
	TEST_RES(sqfs_check_fill("/f_midhole16k", 4096, 8192, 0), _ret == 0);
	TEST_RES(sqfs_check_fill("/f_midhole16k", 12288, 4096, 'N'), _ret == 0);
	TEST_RES(sqfs_check_fill("/f_tailhole16000", 0, 4096, 'T'), _ret == 0);
	TEST_RES(sqfs_check_fill("/f_tailhole16000", 12288, 3712, 0),
		 _ret == 0);
	TEST_RES(sqfs_check_fill("/f_bighole12m", 8388608, 4096, 0), _ret == 0);
	TEST_RES(sqfs_check_fill("/f_bighole12m", 12578816, 4096, 0),
		 _ret == 0);
	TEST_SUCC(sqfs_umount());

	TEST_SUCC(sqfs_mount(SQFS_IMG_LZ4_B1M_SPARSE));
	TEST_RES(sqfs_stat_is("/f_hole5g", (S_IFREG | 0644), 5368709120LL, 1, 1,
			      0),
		 _ret == 0);
	TEST_RES(sqfs_check_fill("/f_hole5g", 1073745920LL, 4096, 0),
		 _ret == 0);
	TEST_SUCC(sqfs_umount());
}
END_TEST()

FN_TEST(special_inodes)
{
	struct stat status;
	char target[32];
	char xattr_val[16];
	ssize_t got;

	TEST_SUCC(sqfs_mount(SQFS_IMG_GZIP_MIXED));

	TEST_RES(sqfs_stat_is("/link", (S_IFLNK | 0777), 9, 1, 0, 0),
		 _ret == 0);
	got = TEST_SUCC(
		readlink(SQFS_MOUNT_POINT "/link", target, sizeof(target)));
	TEST_RES(got, _ret == 9);
	TEST_RES(memcmp(target, "plain.txt", 9), _ret == 0);
	memset(target, 0, sizeof(target));
	got = TEST_SUCC(readlink(SQFS_MOUNT_POINT "/link", target, 4));
	TEST_RES(got, _ret == 4);
	TEST_RES(memcmp(target, "plai", 4), _ret == 0);

	TEST_RES(sqfs_stat_is("/dev", (S_IFCHR | 0644), 0, 1, 0, makedev(5, 1)),
		 _ret == 0);
	TEST_RES(sqfs_stat_is("/ldev", (S_IFCHR | 0644), 0, 1, 1,
			      makedev(5, 2)),
		 _ret == 0);
	got = TEST_SUCC(lgetxattr(SQFS_MOUNT_POINT "/ldev",
				  "trusted.overlay.opaque", xattr_val,
				  sizeof(xattr_val)));
	TEST_RES(got, _ret == 1);
	TEST_RES(xattr_val[0], _ret == 'y');
	TEST_RES(sqfs_stat_is("/fifo", (S_IFIFO | 0644), 0, 1, 0, 0),
		 _ret == 0);
	TEST_RES(sqfs_stat_is("/lfifo", (S_IFIFO | 0644), 0, 1, 1, 0),
		 _ret == 0);
	TEST_RES(sqfs_stat_is("/sock", (S_IFSOCK | 0755), 0, 1, 0, 0),
		 _ret == 0);

	TEST_RES(sqfs_stat_is("/hard1.txt", (S_IFREG | 0644), 5, 2, 1, 0),
		 _ret == 0);
	{
		struct stat other;

		TEST_SUCC(sqfs_lstat("/hard1.txt", &status));
		TEST_SUCC(sqfs_lstat("/hard2.txt", &other));
		TEST_RES(status.st_ino, _ret == other.st_ino);
	}
	TEST_RES(sqfs_stat_is("/sparse.bin", (S_IFREG | 0644), 100, 1, 1, 0),
		 _ret == 0);

	TEST_SUCC(sqfs_umount());
}
END_TEST()

FN_TEST(xattrs)
{
	static const char *const root_names[] = {
		"user.short",
		"user.empty",
		"user.long",
		"security.selinux",
		"trusted.overlay.opaque",
	};
	char list[128];
	char value[1024];
	ssize_t got;
	size_t index;
	int entries;
	int mismatch;
	pid_t pid;

	TEST_SUCC(sqfs_mount(SQFS_IMG_GZIP_MIXED));

	got = TEST_SUCC(llistxattr(SQFS_MOUNT_POINT "/a.txt", NULL, 0));
	TEST_RES(got, _ret == 72);
	got = TEST_SUCC(
		llistxattr(SQFS_MOUNT_POINT "/a.txt", list, sizeof(list)));
	TEST_RES(got, _ret == 72);
	entries = 0;
	for (index = 0; index < 72; index++)
		entries += list[index] == '\0';
	TEST_RES(entries, _ret == 5);
	for (index = 0; index < 5; index++)
		TEST_RES(sqfs_xattr_list_has(list, 72, root_names[index]),
			 _ret == 1);

	pid = TEST_SUCC(fork());
	if (pid == 0) {
		drop_capability(CAP_SYS_ADMIN);

		CHECK_WITH(llistxattr(SQFS_MOUNT_POINT "/a.txt", NULL, 0),
			   _ret == 49);
		CHECK_WITH(llistxattr(SQFS_MOUNT_POINT "/a.txt", list,
				      sizeof(list)),
			   _ret == 49);
		CHECK_WITH(memmem(list, 49, "trusted.", 8), _ret == NULL);
		for (index = 0; index < 4; index++)
			CHECK_WITH(sqfs_xattr_list_has(list, 49,
						       root_names[index]),
				   _ret == 1);
		_exit(EXIT_SUCCESS);
	}
	if (pid > 0) {
		int wstatus;

		TEST_RES(waitpid(pid, &wstatus, 0),
			 _ret == pid && WIFEXITED(wstatus) &&
				 WEXITSTATUS(wstatus) == EXIT_SUCCESS);
	}

	got = TEST_SUCC(lgetxattr(SQFS_MOUNT_POINT "/a.txt", "user.short",
				  value, sizeof(value)));
	TEST_RES(got, _ret == 5);
	TEST_RES(memcmp(value, "hello", 5), _ret == 0);
	got = TEST_SUCC(lgetxattr(SQFS_MOUNT_POINT "/a.txt", "user.empty",
				  value, sizeof(value)));
	TEST_RES(got, _ret == 0);
	got = TEST_SUCC(lgetxattr(SQFS_MOUNT_POINT "/a.txt", "user.long", value,
				  sizeof(value)));
	TEST_RES(got, _ret == 900);
	mismatch = 0;
	for (index = 0; index < 900; index++) {
		if (value[index] != 'L')
			mismatch = 1;
	}
	TEST_RES(mismatch, _ret == 0);
	got = TEST_SUCC(lgetxattr(SQFS_MOUNT_POINT "/a.txt", "security.selinux",
				  value, sizeof(value)));
	TEST_RES(got, _ret == 26);
	TEST_RES(memcmp(value, "system_u:object_r:etc_t:s0", 26), _ret == 0);
	got = TEST_SUCC(lgetxattr(SQFS_MOUNT_POINT "/a.txt",
				  "trusted.overlay.opaque", value,
				  sizeof(value)));
	TEST_RES(got, _ret == 1);
	TEST_RES(value[0], _ret == 'y');
	TEST_ERRNO(lgetxattr(SQFS_MOUNT_POINT "/a.txt", "user.nope", value,
			     sizeof(value)),
		   ENODATA);

	TEST_RES(sqfs_stat_is("/a.txt", (S_IFREG | 0644), 6, 1, 3, 0),
		 _ret == 0);
	TEST_RES(sqfs_stat_is("/longselinux.txt", (S_IFREG | 0644), 2, 1, 2, 0),
		 _ret == 0);

	TEST_ERRNO(lsetxattr(SQFS_MOUNT_POINT "/a.txt", "user.new", "hello", 5,
			     0),
		   EROFS);
	TEST_ERRNO(lremovexattr(SQFS_MOUNT_POINT "/a.txt", "user.short"),
		   EROFS);

	TEST_SUCC(sqfs_umount());
}
END_TEST()
