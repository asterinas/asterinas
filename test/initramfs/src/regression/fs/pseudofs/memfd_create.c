// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#include "../../common/test.h"

FN_TEST(name_too_long)
{
	char name[251];
	int fd;

	memset(name, 'X', sizeof(name));

	name[250] = '\0';
	ASSERT_ERRNO(memfd_create(name, MFD_CLOEXEC), EINVAL);

	name[249] = '\0';
	fd = ASSERT_SUCC(memfd_create(name, MFD_CLOEXEC));
	ASSERT_SUCC(close(fd));
}
