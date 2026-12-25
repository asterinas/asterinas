// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

/* The lower layer sits on its own tmpfs superblock, which keeps the mount non-samefs. */
#define LOWER_BASE "/ovl_xino_lower"
#define BASE_DIR "/ovl_xino_identity"
#define LOWER_DIR LOWER_BASE "/lower"

#include "ovl_common.h"

#include <stdint.h>
#include <sys/syscall.h>

#define LOWER_CONTENT "lower-data"

#define DIRENT_BUF_SIZE 4096

struct linux_dirent64 {
	uint64_t d_ino;
	int64_t d_off;
	unsigned short d_reclen;
	unsigned char d_type;
	char d_name[];
};

struct merged_dinos {
	ino_t lfile;
	ino_t ufile;
	ino_t ldir;
	ino_t parent;
	int lfile_count;
	int ufile_count;
	int ldir_count;
	int parent_count;
};

static int scan_merged_dinos(struct merged_dinos *out)
{
	memset(out, 0, sizeof(*out));

	int fd = open(MERGED_DIR, O_RDONLY | O_DIRECTORY);
	if (fd < 0)
		return -1;

	char buf[DIRENT_BUF_SIZE];
	for (;;) {
		int nread = syscall(SYS_getdents64, fd, buf, sizeof(buf));
		if (nread < 0) {
			close(fd);
			return -1;
		}
		if (nread == 0)
			break;

		for (int pos = 0; pos < nread;) {
			struct linux_dirent64 *d =
				(struct linux_dirent64 *)(buf + pos);
			const char *name = d->d_name;

			if (strcmp(name, "lfile") == 0) {
				out->lfile = d->d_ino;
				out->lfile_count++;
			} else if (strcmp(name, "ufile") == 0) {
				out->ufile = d->d_ino;
				out->ufile_count++;
			} else if (strcmp(name, "ldir") == 0) {
				out->ldir = d->d_ino;
				out->ldir_count++;
			} else if (strcmp(name, "..") == 0) {
				out->parent = d->d_ino;
				out->parent_count++;
			}

			pos += d->d_reclen;
		}
	}

	if (close(fd) < 0)
		return -1;
	return 0;
}

static void setup_overlay_tree(void)
{
	create_dir(LOWER_BASE);
	create_dir(BASE_DIR);

	ASSERT_SUCC(mount("tmpfs", LOWER_BASE, "tmpfs", 0, NULL));
	ASSERT_SUCC(mount("tmpfs", BASE_DIR, "tmpfs", 0, NULL));

	create_dir(LOWER_DIR);
	create_dir(UPPER_DIR);
	create_dir(WORK_DIR);
	create_dir(MERGED_DIR);

	write_file(LOWER_DIR "/lfile", LOWER_CONTENT);
	create_dir(LOWER_DIR "/ldir");
	write_file(LOWER_DIR "/ldir/inner", "inner-data");
	write_file(UPPER_DIR "/ufile", "upper-data");
}

static void cleanup_overlay_tree(void)
{
	ASSERT_SUCC(unlink(UPPER_DIR "/ufile"));
	/* `lfile` reached the upper layer through copy-up. */
	ASSERT_SUCC(unlink(UPPER_DIR "/lfile"));

	remove_overlay_dirs();

	ASSERT_SUCC(unlink(LOWER_DIR "/lfile"));
	ASSERT_SUCC(unlink(LOWER_DIR "/ldir/inner"));
	ASSERT_SUCC(rmdir(LOWER_DIR "/ldir"));
	ASSERT_SUCC(rmdir(LOWER_DIR));
}

FN_BEFORE_ALL(init)
{
	setup_overlay_tree();
	mount_overlay_with(",xino=on");
}

FN_TEST(xino_publishes_uniform_dev_and_encoded_ino)
{
	struct stat st_lfile, st_ufile, st_ldir, st_lower_lfile;

	ASSERT_SUCC(stat(MERGED_DIR "/lfile", &st_lfile));
	ASSERT_SUCC(stat(MERGED_DIR "/ufile", &st_ufile));
	ASSERT_SUCC(stat(MERGED_DIR "/ldir", &st_ldir));
	ASSERT_SUCC(stat(LOWER_DIR "/lfile", &st_lower_lfile));

	ASSERT_RES(st_lfile.st_dev, _ret == st_ufile.st_dev);
	ASSERT_RES(st_ufile.st_dev, _ret == st_ldir.st_dev);
	ASSERT_RES(st_lfile.st_dev, _ret != st_lower_lfile.st_dev);

	ASSERT_RES(st_lfile.st_ino, _ret != st_lower_lfile.st_ino);
}

FN_TEST(dino_matches_stat_and_is_stable)
{
	struct stat st_lfile, st_ufile, st_ldir, st_root;
	struct merged_dinos first_pass, second_pass;

	ASSERT_SUCC(stat(MERGED_DIR "/lfile", &st_lfile));
	ASSERT_SUCC(stat(MERGED_DIR "/ufile", &st_ufile));
	ASSERT_SUCC(stat(MERGED_DIR "/ldir", &st_ldir));
	ASSERT_SUCC(stat(MERGED_DIR, &st_root));

	ASSERT_SUCC(scan_merged_dinos(&first_pass));
	ASSERT_SUCC(scan_merged_dinos(&second_pass));

	ASSERT_RES(first_pass.lfile_count, _ret == 1);
	ASSERT_RES(first_pass.ufile_count, _ret == 1);
	ASSERT_RES(first_pass.ldir_count, _ret == 1);
	ASSERT_RES(first_pass.parent_count, _ret == 1);
	ASSERT_RES(second_pass.lfile_count, _ret == 1);
	ASSERT_RES(second_pass.ufile_count, _ret == 1);
	ASSERT_RES(second_pass.ldir_count, _ret == 1);
	ASSERT_RES(second_pass.parent_count, _ret == 1);

	ASSERT_RES(first_pass.lfile, _ret == st_lfile.st_ino);
	ASSERT_RES(first_pass.ufile, _ret == st_ufile.st_ino);
	ASSERT_RES(first_pass.ldir, _ret == st_ldir.st_ino);
	ASSERT_RES(first_pass.parent, _ret == st_root.st_ino);

	ASSERT_RES(second_pass.lfile, _ret == first_pass.lfile);
	ASSERT_RES(second_pass.ufile, _ret == first_pass.ufile);
	ASSERT_RES(second_pass.ldir, _ret == first_pass.ldir);
	ASSERT_RES(second_pass.parent, _ret == first_pass.parent);
}

FN_TEST(ino_stable_across_copyup)
{
	char buf[16];
	struct stat st_before, st_after;

	ASSERT_SUCC(stat(MERGED_DIR "/lfile", &st_before));

	int fd = ASSERT_SUCC(open(MERGED_DIR "/lfile", O_WRONLY));
	ASSERT_SUCC(lseek(fd, 0, SEEK_SET));
	ASSERT_RES(write(fd, "H", 1), _ret == 1);
	ASSERT_SUCC(close(fd));

	ASSERT_SUCC(stat(MERGED_DIR "/lfile", &st_after));
	ASSERT_RES(st_after.st_ino, _ret == st_before.st_ino);
	ASSERT_RES(st_after.st_dev, _ret == st_before.st_dev);

	fd = ASSERT_SUCC(open(MERGED_DIR "/lfile", O_RDONLY));
	ASSERT_RES(read(fd, buf, sizeof(buf)), _ret == strlen(LOWER_CONTENT));
	ASSERT_SUCC(close(fd));
	ASSERT_RES(memcmp(buf, "Hower-data", strlen("Hower-data")), _ret == 0);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(umount(MERGED_DIR));
	cleanup_overlay_tree();
	ASSERT_SUCC(umount(BASE_DIR));
	ASSERT_SUCC(umount(LOWER_BASE));
	ASSERT_SUCC(rmdir(BASE_DIR));
	ASSERT_SUCC(rmdir(LOWER_BASE));
}
