/* SPDX-License-Identifier: MPL-2.0 */

#ifndef SETID_H
#define SETID_H

#include <stdbool.h>
#include <sys/fsuid.h>
#include <unistd.h>

#include "../../common/test.h"

/* Passing -1 to setfsuid or setfsgid queries the ID without changing it. */
static inline bool uids_match(uid_t ruid, uid_t euid, uid_t suid, uid_t fsuid)
{
	uid_t real, effective, saved;

	CHECK(getresuid(&real, &effective, &saved));
	return real == ruid && effective == euid && saved == suid &&
	       (uid_t)setfsuid((uid_t)-1) == fsuid;
}

static inline bool gids_match(gid_t rgid, gid_t egid, gid_t sgid, gid_t fsgid)
{
	gid_t real, effective, saved;

	CHECK(getresgid(&real, &effective, &saved));
	return real == rgid && effective == egid && saved == sgid &&
	       (gid_t)setfsgid((gid_t)-1) == fsgid;
}

#endif /* SETID_H */
