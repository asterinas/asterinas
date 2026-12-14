// SPDX-License-Identifier: MPL-2.0

#include "../../common/test.h"
#include "common.h"

static int card_fd = -1;

FN_BEFORE_ALL(open_card)
{
	card_fd = open_drm_node_or_skip(DRM_CARD_DEVICE);
}

FN_TEST(version)
{
	drmVersionPtr version = drmGetVersion(card_fd);
	ASSERT(version != NULL && version->name != NULL &&
	       version->date != NULL && version->desc != NULL);

	ASSERT(version->name_len > 0 &&
	       (size_t)version->name_len == strlen(version->name));
	ASSERT(version->date_len > 0 &&
	       (size_t)version->date_len == strlen(version->date));
	ASSERT(version->desc_len > 0 &&
	       (size_t)version->desc_len == strlen(version->desc));
	drmFreeVersion(version);
}

FN_TEST(capabilities)
{
	uint64_t prime = 0;
	uint64_t timestamp_monotonic = 0;
	uint64_t syncobj = 0;
	uint64_t syncobj_timeline = 0;
	uint64_t invalid_cap = 0;

	ASSERT_RES(drmGetCap(card_fd, DRM_CAP_PRIME, &prime),
		   (prime & ~(DRM_PRIME_CAP_IMPORT | DRM_PRIME_CAP_EXPORT)) ==
			   0);

	ASSERT_RES(drmGetCap(card_fd, DRM_CAP_TIMESTAMP_MONOTONIC,
			     &timestamp_monotonic),
		   timestamp_monotonic == 1);

	ASSERT_RES(drmGetCap(card_fd, DRM_CAP_SYNCOBJ, &syncobj),
		   is_boolean_drm_cap(syncobj));

	ASSERT_RES(drmGetCap(card_fd, DRM_CAP_SYNCOBJ_TIMELINE,
			     &syncobj_timeline),
		   is_boolean_drm_cap(syncobj_timeline) &&
			   (!syncobj_timeline || syncobj));

	ASSERT_ERRNO(drmGetCap(card_fd, UINT64_MAX, &invalid_cap), EINVAL);
}

FN_TEST(enable_universal_planes_capability)
{
	ASSERT_SUCC(
		drmSetClientCap(card_fd, DRM_CLIENT_CAP_UNIVERSAL_PLANES, 1));
}

FN_AFTER_ALL(close_card)
{
	ASSERT_SUCC(close(card_fd));
}
