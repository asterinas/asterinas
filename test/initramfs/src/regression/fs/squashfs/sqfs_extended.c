// SPDX-License-Identifier: MPL-2.0

/*
 * Squashfs extended functional tests: LZ4 compressed images, large directories
 * and directory mmap rejection, and concurrent multi-threaded reads.
 */

#define _GNU_SOURCE

#include <pthread.h>
#include <sys/mman.h>

#include "sqfs_test.h"

FN_TEST(lz4_reads)
{
	static struct sqfs_dirent entries[512];
	struct statfs fs;
	struct stat status;
	char xattr_val[16];
	ssize_t xattr_len;
	size_t count = 0;
	size_t index;
	size_t visible;

	/* 128 KiB blocks with one fragment block. */
	TEST_SUCC(sqfs_mount(SQFS_IMG_LZ4_FRAG));
	TEST_SUCC(statfs(SQFS_MOUNT_POINT, &fs));
	TEST_RES(fs.f_bsize, _ret == SQFS_BLOCK_SIZE_128K);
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
	for (index = 0;
	     index < sizeof(sqfs_frag_shared) / sizeof(sqfs_frag_shared[0]);
	     index++)
		TEST_RES(sqfs_check_pattern(sqfs_frag_shared[index].path, 0,
					    sqfs_frag_shared[index].size,
					    sqfs_frag_shared[index].tag),
			 _ret == 0);
	TEST_RES(sqfs_stat_is("/t_empty.bin", (S_IFREG | 0644), 0, 1, 0, 0),
		 _ret == 0);
	TEST_RES(sqfs_check_eof("/t_empty.bin", 0), _ret == 0);
	TEST_SUCC(sqfs_readdir("/", entries, 512, &count));
	TEST_RES(count, _ret == 8);
	TEST_SUCC(sqfs_umount());

	/* High-compression LZ4 (-Xhc) changes only the options word. */
	TEST_SUCC(sqfs_mount(SQFS_IMG_LZ4_HC_FRAG));
	TEST_RES(sqfs_check_pattern("/t_multi.bin", 0, SQFS_MULTI_SIZE,
				    SQFS_TAG_MULTI),
		 _ret == 0);
	TEST_RES(sqfs_check_pattern("/t_shared_c.txt", 0, 300,
				    SQFS_TAG_SHARED_C),
		 _ret == 0);
	TEST_SUCC(sqfs_umount());

	/* 4 KiB compressed data blocks, no fragments. */
	TEST_SUCC(sqfs_mount(SQFS_IMG_LZ4_B4K_SPARSE));
	TEST_SUCC(statfs(SQFS_MOUNT_POINT, &fs));
	TEST_RES(fs.f_bsize, _ret == SQFS_BLOCK_SIZE_4K);
	TEST_RES(sqfs_check_fill("/f_eof5000", 0, 5000, 'E'), _ret == 0);
	TEST_RES(sqfs_check_eof("/f_eof5000", 5000), _ret == 0);
	TEST_RES(sqfs_check_fill("/f_midhole16k", 0, 4096, 'M'), _ret == 0);
	TEST_RES(sqfs_check_fill("/f_midhole16k", 4096, 8192, 0), _ret == 0);
	TEST_RES(sqfs_check_fill("/f_midhole16k", 12288, 4096, 'N'), _ret == 0);
	TEST_SUCC(sqfs_umount());

	/* 1 MiB compressed data blocks; the decode must span 1 MiB. */
	TEST_SUCC(sqfs_mount(SQFS_IMG_LZ4_B1M_SPARSE));
	TEST_SUCC(statfs(SQFS_MOUNT_POINT, &fs));
	TEST_RES(fs.f_bsize, _ret == SQFS_BLOCK_SIZE_1M);
	TEST_RES(sqfs_check_fill("/f_bighole12m", 0, 4096, 'G'), _ret == 0);
	TEST_RES(sqfs_check_fill("/f_bighole12m", SQFS_BLOCK_SIZE_1M, 4096, 0),
		 _ret == 0);
	TEST_RES(sqfs_check_eof("/f_bighole12m", 12582912), _ret == 0);
	TEST_SUCC(sqfs_umount());

	/*
	 * Uncompressed inode and xattr tables (-noI -noX), LZ4 directory
	 * metadata and data blocks, plus a 400-entry multi-block directory.
	 */
	TEST_SUCC(sqfs_mount(SQFS_IMG_LZ4_MIXED_NOIX));
	TEST_SUCC(statfs(SQFS_MOUNT_POINT, &fs));
	TEST_RES(fs.f_bsize, _ret == SQFS_BLOCK_SIZE_4K);
	visible = 0;
	if (TEST_SUCC(sqfs_readdir("/bigdir", entries, 512, &count)) == 0) {
		for (index = 0; index < count; index++) {
			if (strcmp(entries[index].name, ".") != 0 &&
			    strcmp(entries[index].name, "..") != 0)
				visible++;
		}
	}
	TEST_RES(visible, _ret == 400);
	TEST_RES(sqfs_check_text("/bigdir/d399", "e\n", 2), _ret == 0);
	TEST_RES(sqfs_check_text("/a.txt", "alpha\n", 6), _ret == 0);
	TEST_RES(lstat(SQFS_MOUNT_POINT "/a.txt", &status), _ret == 0);
	TEST_RES(status.st_size, _ret == 6);
	TEST_RES((unsigned int)status.st_mode, _ret == (S_IFREG | 0644));
	xattr_len = TEST_SUCC(lgetxattr(SQFS_MOUNT_POINT "/a.txt", "user.short",
					xattr_val, sizeof(xattr_val)));
	TEST_RES(xattr_len, _ret == 5);
	TEST_RES(memcmp(xattr_val, "hello", 5), _ret == 0);
	TEST_SUCC(sqfs_umount());
}
END_TEST()

/*
 * Squashfs on-disk directory file_size includes 3 bytes for "." and "..",
 * and large_dir entries use a 234-'x' suffix matching gen_images.sh.
 */
#define SQFS_DIR_SIZE_OFFSET 3
#define SQFS_LARGE_DIR_THRESHOLD 65536
#define SQFS_MEDIUM_DIR_MIN 40000
#define SQFS_LARGE_ENTRY_SUFFIX_LEN 234

static int sqfs_build_large_entry_path(char *out, size_t capacity,
				       const char *dir, unsigned int index)
{
	int prefix_len = snprintf(out, capacity, "%s/e%04u_", dir, index);

	if (prefix_len < 0 ||
	    (size_t)prefix_len + SQFS_LARGE_ENTRY_SUFFIX_LEN + 1 > capacity) {
		errno = ENAMETOOLONG;
		return -1;
	}
	memset(out + prefix_len, 'x', SQFS_LARGE_ENTRY_SUFFIX_LEN);
	out[prefix_len + SQFS_LARGE_ENTRY_SUFFIX_LEN] = '\0';
	return 0;
}

/*
 * Walks an open directory stream to EOF, counting non-dot entries and
 * capturing the telldir() position immediately before the 100th and 250th
 * non-dot entries so a subsequent seekdir() lands on those exact names.
 */
static int sqfs_scan_large_dir(DIR *dir, long *off100, char *name100,
			       long *off250, char *name250, size_t cap,
			       size_t *total_out)
{
	struct dirent *entry;
	size_t total = 0;

	*off100 = -1;
	*off250 = -1;
	name100[0] = '\0';
	name250[0] = '\0';
	for (;;) {
		long pos = telldir(dir);

		if (pos < 0)
			return -1;
		errno = 0;
		entry = readdir(dir);
		if (entry == NULL)
			break;
		if (strcmp(entry->d_name, ".") == 0 ||
		    strcmp(entry->d_name, "..") == 0)
			continue;
		total++;
		if (total == 100) {
			*off100 = pos;
			snprintf(name100, cap, "%.*s", (int)cap - 1,
				 entry->d_name);
		} else if (total == 250) {
			*off250 = pos;
			snprintf(name250, cap, "%.*s", (int)cap - 1,
				 entry->d_name);
		}
	}
	if (errno != 0)
		return -1;
	*total_out = total;
	errno = 0;
	return 0;
}

static int sqfs_read_from_seek(DIR *dir, long offset, char *first_name,
			       size_t cap, size_t *remaining_out)
{
	struct dirent *entry;
	size_t remaining = 0;

	seekdir(dir, offset);
	first_name[0] = '\0';
	for (;;) {
		errno = 0;
		entry = readdir(dir);
		if (entry == NULL)
			break;
		if (strcmp(entry->d_name, ".") == 0 ||
		    strcmp(entry->d_name, "..") == 0)
			continue;
		if (remaining == 0)
			snprintf(first_name, cap, "%.*s", (int)cap - 1,
				 entry->d_name);
		remaining++;
	}
	if (errno != 0)
		return -1;
	*remaining_out = remaining;
	errno = 0;
	return 0;
}

FN_TEST(large_dir_and_mmap)
{
	static const char *const mmap_dirs[] = { "/", "/medium", "/large" };
	static const struct {
		const char *dir;
		unsigned int indices[3];
		unsigned int missing;
	} lookup_cases[] = {
		{ "/large", { 0, 150, 299 }, 300 },
		{ "/medium", { 0, 100, 199 }, 200 },
	};
	char path[SQFS_PATH_LEN];
	struct stat status;
	size_t index;
	DIR *dir;

	TEST_SUCC(sqfs_mount(SQFS_IMG_GZIP_LARGE_DIR));

	TEST_SUCC(sqfs_lstat("/large", &status));
	TEST_RES(status.st_size - SQFS_DIR_SIZE_OFFSET,
		 _ret > SQFS_LARGE_DIR_THRESHOLD);
	TEST_SUCC(sqfs_lstat("/medium", &status));
	TEST_RES(status.st_size - SQFS_DIR_SIZE_OFFSET,
		 _ret <= SQFS_LARGE_DIR_THRESHOLD &&
			 _ret > SQFS_MEDIUM_DIR_MIN);

	for (index = 0; index < 3; index++) {
		int fd;

		TEST_SUCC(sqfs_path(path, sizeof(path), mmap_dirs[index]));
		fd = TEST_SUCC(open(path, O_RDONLY | O_DIRECTORY));
		if (fd >= 0) {
			TEST(mmap(NULL, 4096, PROT_READ, MAP_PRIVATE, fd, 0),
			     ENODEV, _ret == MAP_FAILED);
			TEST_SUCC(close(fd));
		}
	}

	for (index = 0; index < 2; index++) {
		size_t k;

		for (k = 0; k < 3; k++) {
			TEST_SUCC(sqfs_build_large_entry_path(
				path, sizeof(path), lookup_cases[index].dir,
				lookup_cases[index].indices[k]));
			TEST_SUCC(sqfs_lstat(path, &status));
			TEST_RES(S_ISREG(status.st_mode), _ret == 1);
		}
		TEST_SUCC(sqfs_build_large_entry_path(
			path, sizeof(path), lookup_cases[index].dir,
			lookup_cases[index].missing));
		TEST_ERRNO(sqfs_lstat(path, &status), ENOENT);
		snprintf(path, sizeof(path), "%s/e0000",
			 lookup_cases[index].dir);
		TEST_ERRNO(sqfs_lstat(path, &status), ENOENT);
		snprintf(path, sizeof(path), "%s/z_missing",
			 lookup_cases[index].dir);
		TEST_ERRNO(sqfs_lstat(path, &status), ENOENT);
	}

	TEST_SUCC(sqfs_path(path, sizeof(path), "/large"));
	dir = TEST_RES(opendir(path), _ret != NULL);
	if (dir != NULL) {
		long off100 = -1;
		long off250 = -1;
		char name100[SQFS_DIRENT_NAME_LEN];
		char name250[SQFS_DIRENT_NAME_LEN];
		char resumed[SQFS_DIRENT_NAME_LEN];
		size_t total = 0;
		size_t remaining = 0;

		TEST_SUCC(sqfs_scan_large_dir(dir, &off100, name100, &off250,
					      name250, sizeof(name100),
					      &total));
		TEST_RES(total, _ret == 300);
		TEST_RES(off100, _ret >= 0);
		TEST_RES(off250, _ret >= 0);

		TEST_SUCC(sqfs_read_from_seek(dir, off100, resumed,
					      sizeof(resumed), &remaining));
		TEST_RES(strcmp(resumed, name100), _ret == 0);
		TEST_RES(remaining, _ret == 201);

		TEST_SUCC(sqfs_read_from_seek(dir, off250, resumed,
					      sizeof(resumed), &remaining));
		TEST_RES(strcmp(resumed, name250), _ret == 0);
		TEST_RES(remaining, _ret == 51);

		TEST_SUCC(closedir(dir));
	}

	TEST_SUCC(sqfs_umount());
}
END_TEST()

#define THREAD_COUNT 8
#define DIR_ROUNDS 64

static const size_t chunk_sizes[THREAD_COUNT] = {
	SQFS_BLOCK_SIZE_4K,
	8192,
	65536,
	SQFS_BLOCK_SIZE_128K - 1,
	SQFS_BLOCK_SIZE_128K,
	SQFS_BLOCK_SIZE_128K + 1,
	SQFS_BLOCK_SIZE_1M,
	2 * SQFS_BLOCK_SIZE_1M,
};

static const char *const frag_dir_names[] = { ".",
					      "..",
					      "t_empty.bin",
					      "t_exact128k.bin",
					      "t_multi.bin",
					      "t_shared_a.txt",
					      "t_shared_b.txt",
					      "t_shared_c.txt" };

struct sqfs_reader {
	const char *path;
	size_t chunk;
	pthread_barrier_t *barrier;
	long long total;
	int mismatch;
	int error;
};

struct sqfs_dir_walker {
	int error;
	int consistent;
};

static void *sqfs_reader_thread(void *argument)
{
	struct sqfs_reader *job = argument;
	unsigned char *buffer;
	int fd;

	/*
	 * Every thread holding a barrier slot must reach the barrier even if
	 * the allocation or open below fails; otherwise the remaining threads
	 * wait forever and pthread_join never returns.
	 */
	if (job->barrier != NULL)
		pthread_barrier_wait(job->barrier);
	buffer = malloc(job->chunk);
	if (buffer == NULL) {
		job->error = ENOMEM;
		return NULL;
	}
	fd = open(job->path, O_RDONLY);
	if (fd < 0) {
		job->error = errno;
		free(buffer);
		return NULL;
	}
	for (;;) {
		ssize_t got = read(fd, buffer, job->chunk);

		if (got < 0) {
			if (errno == EINTR)
				continue;
			job->error = errno;
			break;
		}
		if (got == 0)
			break;
		if (!sqfs_pattern_match(buffer, (size_t)got, job->total,
					SQFS_TAG_MULTI))
			job->mismatch = 1;
		job->total += got;
	}
	close(fd);
	free(buffer);
	return NULL;
}

static void *sqfs_dir_thread(void *argument)
{
	struct sqfs_dir_walker *job = argument;
	int round;

	for (round = 0; round < DIR_ROUNDS; round++) {
		struct sqfs_dirent entries[16];
		size_t count;
		size_t index;

		if (sqfs_readdir("/", entries, 16, &count) != 0) {
			job->error = errno;
			return NULL;
		}
		if (count != 8) {
			job->consistent = 0;
			return NULL;
		}
		for (index = 0; index < count; index++) {
			if (strcmp(entries[index].name,
				   frag_dir_names[index]) != 0) {
				job->consistent = 0;
				return NULL;
			}
		}
	}
	return NULL;
}

FN_TEST(concurrent_reads)
{
	struct sqfs_reader readers[THREAD_COUNT];
	struct sqfs_reader mixed;
	struct sqfs_dir_walker walker;
	pthread_t threads[THREAD_COUNT];
	pthread_t dir_thread;
	pthread_t mixed_thread;
	pthread_barrier_t barrier;
	size_t index;

	TEST_SUCC(sqfs_mount(SQFS_IMG_GZIP_FRAG));

	/*
	 * Abort immediately if barrier setup or thread creation fails so already
	 * started workers cannot block forever on barrier and pthread_join
	 * never receives an uninitialized thread handle.
	 */
	CHECK_WITH(pthread_barrier_init(&barrier, NULL, THREAD_COUNT),
		   _ret == 0);
	for (index = 0; index < THREAD_COUNT; index++) {
		memset(&readers[index], 0, sizeof(readers[index]));
		readers[index].path = SQFS_MOUNT_POINT "/t_multi.bin";
		readers[index].chunk = chunk_sizes[index];
		readers[index].barrier = &barrier;
		CHECK_WITH(pthread_create(&threads[index], NULL,
					  sqfs_reader_thread, &readers[index]),
			   _ret == 0);
	}
	for (index = 0; index < THREAD_COUNT; index++)
		TEST_SUCC(pthread_join(threads[index], NULL));
	TEST_SUCC(pthread_barrier_destroy(&barrier));
	for (index = 0; index < THREAD_COUNT; index++) {
		TEST_RES(readers[index].error, _ret == 0);
		TEST_RES(readers[index].mismatch, _ret == 0);
		TEST_RES(readers[index].total, _ret == SQFS_MULTI_SIZE);
	}

	memset(&mixed, 0, sizeof(mixed));
	mixed.path = SQFS_MOUNT_POINT "/t_multi.bin";
	mixed.chunk = 65536;
	memset(&walker, 0, sizeof(walker));
	walker.consistent = 1;
	CHECK_WITH(pthread_create(&mixed_thread, NULL, sqfs_reader_thread,
				  &mixed),
		   _ret == 0);
	CHECK_WITH(pthread_create(&dir_thread, NULL, sqfs_dir_thread, &walker),
		   _ret == 0);
	TEST_SUCC(pthread_join(mixed_thread, NULL));
	TEST_SUCC(pthread_join(dir_thread, NULL));
	TEST_RES(mixed.error, _ret == 0);
	TEST_RES(mixed.mismatch, _ret == 0);
	TEST_RES(mixed.total, _ret == SQFS_MULTI_SIZE);
	TEST_RES(walker.error, _ret == 0);
	TEST_RES(walker.consistent, _ret == 1);

	TEST_SUCC(sqfs_umount());
}
END_TEST()
