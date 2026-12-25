// SPDX-License-Identifier: MPL-2.0

#include "../../common/test.h"
#include "common.h"

static int card_fd = -1;
static drmModeResPtr resources;
static drmModePlaneResPtr legacy_planes;
static drmModePlaneResPtr universal_planes;

static int has_required_resources(void)
{
	return resources->count_crtcs > 0 && resources->count_encoders > 0 &&
			       resources->count_connectors > 0 &&
			       resources->min_width <= resources->max_width &&
			       resources->min_height <= resources->max_height &&
			       resources->max_width > 0 &&
			       resources->max_height > 0 ?
		       0 :
		       -1;
}

static int has_universal_planes(void)
{
	return universal_planes->count_planes > legacy_planes->count_planes ?
		       0 :
		       -1;
}

static int id_set_contains(const uint32_t *set, uint32_t set_count,
			   const uint32_t *subset, uint32_t subset_count)
{
	for (uint32_t i = 0; i < subset_count; i++) {
		if (!drm_id_in_array(set, set_count, subset[i])) {
			return 0;
		}
	}

	return 1;
}

static int id_sets_are_equal(const uint32_t *first, uint32_t first_count,
			     const uint32_t *second, uint32_t second_count)
{
	return first_count == second_count &&
	       id_set_contains(first, first_count, second, second_count);
}

FN_BEFORE_ALL(load_kms_resources)
{
	card_fd = open_drm_node_or_skip(DRM_CARD_DEVICE);
	resources = get_kms_resources_or_skip(card_fd);
	ASSERT_RES(has_required_resources(), _ret == 0);

	legacy_planes = drmModeGetPlaneResources(card_fd);
	ASSERT(legacy_planes != NULL);
	ASSERT_SUCC(
		drmSetClientCap(card_fd, DRM_CLIENT_CAP_UNIVERSAL_PLANES, 1));
	universal_planes = drmModeGetPlaneResources(card_fd);
	ASSERT(universal_planes != NULL);
	ASSERT_RES(has_universal_planes(), _ret == 0);
}

FN_TEST(universal_plane_capability)
{
	ASSERT(id_set_contains(
		universal_planes->planes, universal_planes->count_planes,
		legacy_planes->planes, legacy_planes->count_planes));

	int default_fd = ASSERT_SUCC(open(DRM_CARD_DEVICE, O_RDWR));
	drmModePlaneResPtr default_planes =
		drmModeGetPlaneResources(default_fd);
	ASSERT(default_planes != NULL);
	ASSERT(id_sets_are_equal(
		legacy_planes->planes, legacy_planes->count_planes,
		default_planes->planes, default_planes->count_planes));
	drmModeFreePlaneResources(default_planes);
	ASSERT_SUCC(close(default_fd));
}

FN_TEST(resource_topology)
{
	drmModeCrtcPtr crtc = drmModeGetCrtc(card_fd, resources->crtcs[0]);
	ASSERT(crtc != NULL && crtc->crtc_id == resources->crtcs[0]);
	drmModeFreeCrtc(crtc);

	drmModeEncoderPtr encoder =
		drmModeGetEncoder(card_fd, resources->encoders[0]);
	ASSERT(encoder != NULL &&
	       encoder->encoder_id == resources->encoders[0] &&
	       encoder->possible_crtcs != 0);
	drmModeFreeEncoder(encoder);

	drmModeConnectorPtr connector =
		drmModeGetConnector(card_fd, resources->connectors[0]);
	ASSERT(connector != NULL &&
	       connector->connector_id == resources->connectors[0] &&
	       connector->count_encoders > 0 &&
	       drm_id_in_array(resources->encoders, resources->count_encoders,
			       connector->encoders[0]));
	drmModeFreeConnector(connector);

	drmModePlanePtr plane =
		drmModeGetPlane(card_fd, universal_planes->planes[0]);
	ASSERT(plane != NULL &&
	       plane->plane_id == universal_planes->planes[0] &&
	       plane->possible_crtcs != 0 && plane->count_formats > 0);
	drmModeFreePlane(plane);
}

FN_TEST(array_pointer_semantics)
{
	struct drm_mode_get_plane_res plane_args = { 0 };
	uint32_t first_plane = 0;

	ASSERT_RES(ioctl(card_fd, DRM_IOCTL_MODE_GETPLANERESOURCES,
			 &plane_args),
		   _ret == 0 && plane_args.count_planes ==
					universal_planes->count_planes);

	uint32_t total_planes = plane_args.count_planes;
	plane_args.count_planes = 1;
	ASSERT_ERRNO(ioctl(card_fd, DRM_IOCTL_MODE_GETPLANERESOURCES,
			   &plane_args),
		     EFAULT);

	plane_args.plane_id_ptr = (uintptr_t)&first_plane;
	ASSERT_RES(ioctl(card_fd, DRM_IOCTL_MODE_GETPLANERESOURCES,
			 &plane_args),
		   _ret == 0 && plane_args.count_planes == total_planes &&
			   drm_id_in_array(universal_planes->planes,
					   universal_planes->count_planes,
					   first_plane));

	struct drm_mode_card_res resource_args = { 0 };
	ASSERT_SUCC(
		ioctl(card_fd, DRM_IOCTL_MODE_GETRESOURCES, &resource_args));
	resource_args.count_crtcs = 1;
	resource_args.count_connectors = 0;
	resource_args.count_encoders = 0;
	resource_args.count_fbs = 0;
	ASSERT_ERRNO(ioctl(card_fd, DRM_IOCTL_MODE_GETRESOURCES,
			   &resource_args),
		     EFAULT);
}

FN_TEST(invalid_object_ids)
{
	errno = 0;
	ASSERT(drmModeGetCrtc(card_fd, UINT32_MAX) == NULL && errno == ENOENT);
	errno = 0;
	ASSERT(drmModeGetEncoder(card_fd, UINT32_MAX) == NULL &&
	       errno == ENOENT);
	errno = 0;
	ASSERT(drmModeGetConnector(card_fd, UINT32_MAX) == NULL &&
	       errno == ENOENT);
	errno = 0;
	ASSERT(drmModeGetPlane(card_fd, UINT32_MAX) == NULL && errno == ENOENT);
}

FN_AFTER_ALL(release_kms_resources)
{
	drmModeFreePlaneResources(universal_planes);
	drmModeFreePlaneResources(legacy_planes);
	drmModeFreeResources(resources);
	ASSERT_SUCC(close(card_fd));
}
