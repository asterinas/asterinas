// SPDX-License-Identifier: MPL-2.0

//! A subsystem for character devices (or char devices for short).
//!
//! Number reservations do not register device objects or create device nodes.

use alloc::collections::btree_map::Entry;
use core::{cmp::Ordering, ops::Range};

use device_id::{DeviceId, MajorId, MinorId};

use crate::{
    device::{CharDevice, Device, DeviceType},
    fs::devtmpfs::{self, DevtmpfsNode},
    prelude::*,
};

static DEVICE_REGISTRY: Mutex<BTreeMap<u32, Arc<dyn Device>>> = Mutex::new(BTreeMap::new());

/// Registers a new char device.
pub fn register(device: Arc<dyn CharDevice>) -> Result<()> {
    let id = device.id();
    if !matches!(device.type_(), DeviceType::Char) || !device.id_owner().contains(id) {
        return Err(errno!(EINVAL, "the char device is invalid"));
    }

    let mut registry = DEVICE_REGISTRY.lock();
    let Entry::Vacant(entry) = registry.entry(id.to_raw()) else {
        return Err(errno!(EEXIST, "the char device already exists"));
    };
    entry.insert(device.clone());

    if let Some(meta) = device.devtmpfs_meta()
        && let Err(error) = devtmpfs::create_node(DevtmpfsNode::new(DeviceType::Char, id, meta))
    {
        registry.remove(&id.to_raw());
        return Err(error);
    }
    Ok(())
}

/// Unregisters an existing char device, returning the device if found.
pub fn unregister(id: DeviceId) -> Result<Arc<dyn Device>> {
    let mut registry = DEVICE_REGISTRY.lock();
    let device = registry
        .remove(&id.to_raw())
        .ok_or_else(|| errno!(ENOENT, "the char device does not exist"))?;

    if let Some(meta) = device.devtmpfs_meta()
        && let Err(error) = devtmpfs::delete_node(DevtmpfsNode::new(DeviceType::Char, id, meta))
    {
        warn!(
            "failed to delete devtmpfs node for char device {:?}: {:?}",
            id, error
        );
    }
    Ok(device)
}

/// Looks up a char device of a given device ID.
pub(super) fn lookup(id: DeviceId) -> Option<Arc<dyn Device>> {
    DEVICE_REGISTRY.lock().get(&id.to_raw()).cloned()
}

/// The maximum value of the major device ID of a char device.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.13/source/fs/char_dev.c#L104>.
pub(crate) const MAX_MAJOR: u16 = 511;

/// The maximum value of the minor device ID of a char device.
const MAX_MINOR: u32 = MinorId::MAX.get();

/// The ranges of free char majors.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.13/source/include/linux/fs.h#L2840>.
const DYNAMIC_MAJOR_ID_RANGES: [Range<u16>; 2] = [234..255, 384..512];

// Each entry describes a named range of minors within one major.
// Entries are ordered by major and starting minor, and ranges within a
// major never overlap.
static REGIONS: Mutex<BTreeMap<Region, String>> = Mutex::new(BTreeMap::new());

/// Acquires an entire major and associates a registration name with it.
///
/// The major remains reserved until the returned owner is dropped.
pub fn acquire_major(major: MajorId, name: &str) -> Result<DeviceIdRegionOwner> {
    acquire_region(major, 0..MAX_MINOR + 1, name)
}

/// Acquires a nonempty minor interval within one major.
///
/// Disjoint intervals may share a major, including when their names differ.
/// Overlapping reservations fail without changing the registry.
pub(crate) fn acquire_region(
    major: MajorId,
    minors: Range<u32>,
    name: &str,
) -> Result<DeviceIdRegionOwner> {
    if major.get() > MAX_MAJOR || minors.start >= minors.end || minors.end > MAX_MINOR + 1 {
        return Err(errno!(EINVAL, "the char device region is invalid"));
    }

    let mut regions = REGIONS.lock();
    let candidates = Region::new(major, 0..0)..Region::new(major, minors.end..minors.end);
    let last_candidate = regions.range(candidates).next_back();
    if last_candidate.is_some_and(|(region, _)| region.minor_range.end > minors.start) {
        return Err(errno!(EEXIST, "the char device region is already occupied"));
    }

    let region = Region::new(major, minors);
    regions.insert(region.clone(), name.to_string());
    Ok(DeviceIdRegionOwner(region))
}

/// Acquires a device ID and associates a registration name with it.
pub(crate) fn acquire_device_id(id: DeviceId, name: &str) -> Result<DeviceIdRegionOwner> {
    let minor = id.minor().get();
    acquire_region(id.major(), minor..minor + 1, name)
}

/// Allocates an unused major and associates a registration name with it.
///
/// Only majors with no reserved minors are eligible.
/// The entire major remains reserved until the returned owner is dropped.
#[cfg_attr(not(ktest), expect(dead_code))]
pub(crate) fn allocate_major(name: &str) -> Result<DeviceIdRegionOwner> {
    let mut regions = REGIONS.lock();

    for id in DYNAMIC_MAJOR_ID_RANGES
        .iter()
        .flat_map(|range| range.clone().rev())
    {
        let major = MajorId::new(id);
        let candidates = Region::new(major, 0..0)..Region::new(major, MAX_MINOR + 1..MAX_MINOR + 1);
        if regions.range(candidates).next().is_some() {
            continue;
        }

        let region = Region::new(major, 0..MAX_MINOR + 1);
        regions.insert(region.clone(), name.to_string());
        return Ok(DeviceIdRegionOwner(region));
    }

    Err(errno!(ENOSPC, "no more major IDs are available"))
}

/// Returns a snapshot of `(major_number, registration_name)` pairs,
/// sorted by major number and starting minor in ascending order.
///
/// Each reserved interval contributes one entry.
/// Entries with the same major remain separate even if their names match.
pub(crate) fn major_devices() -> Vec<(u16, String)> {
    REGIONS
        .lock()
        .iter()
        .map(|(region, name)| (region.major.get(), name.clone()))
        .collect()
}

/// An owned character device number interval.
///
/// Dropping the owner releases the number reservation.
#[must_use]
pub struct DeviceIdRegionOwner(Region);

impl DeviceIdRegionOwner {
    /// Returns the major ID of the reserved device IDs.
    pub(in crate::device) fn major(&self) -> MajorId {
        self.0.major
    }

    /// Returns whether the region contains the device ID.
    fn contains(&self, id: DeviceId) -> bool {
        self.major() == id.major() && self.0.minor_range.contains(&id.minor().get())
    }
}

impl Drop for DeviceIdRegionOwner {
    fn drop(&mut self) {
        REGIONS.lock().remove(&self.0);
    }
}

/// A minor range within one major.
///
/// The range is half-open: `minor_range.end` is the exclusive upper bound.
/// Regions are ordered by major and then by the starting minor.
#[derive(Clone, Eq, PartialEq)]
struct Region {
    major: MajorId,
    minor_range: Range<u32>,
}

impl Ord for Region {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor_range.start.cmp(&other.minor_range.start))
            .then_with(|| self.minor_range.end.cmp(&other.minor_range.end))
    }
}

impl PartialOrd for Region {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Region {
    fn new(major: MajorId, minor_range: Range<u32>) -> Self {
        Self { major, minor_range }
    }
}

#[cfg(ktest)]
mod tests {
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn disjoint_regions_share_a_major_and_release_independently() {
        let major = MajorId::new(509);

        let second = acquire_region(major, 8..16, "second").unwrap();
        let first = acquire_region(major, 0..8, "first").unwrap();

        let rows_fn = || {
            major_devices()
                .into_iter()
                .filter(|(id, _)| *id == major.get())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            rows_fn(),
            vec![(509, "first".to_string()), (509, "second".to_string())]
        );

        for range in [0..1, 7..9, 8..16, 0..17] {
            assert_eq!(
                acquire_region(major, range, "overlap")
                    .err()
                    .unwrap()
                    .error(),
                Errno::EEXIST
            );
        }
        assert!(acquire_major(major, "whole").is_err());

        drop(first);
        assert_eq!(rows_fn(), vec![(509, "second".to_string())]);

        let replacement = acquire_region(major, 0..8, "replacement").unwrap();
        drop(second);
        drop(replacement);
        assert!(rows_fn().is_empty());

        let whole = acquire_major(major, "whole").unwrap();
        assert_eq!(whole.major(), major);
        assert!(acquire_region(major, 0..1, "conflict").is_err());
    }

    #[ktest]
    fn minor_boundaries_and_major_owners_release_reservations() {
        let major = MajorId::new(507);
        let last_id = DeviceId::new(major, MinorId::MAX);

        let last = acquire_device_id(last_id, "last").unwrap();
        let first = acquire_device_id(DeviceId::new(major, MinorId::new(0)), "first").unwrap();
        assert!(acquire_major(major, "whole").is_err());
        assert!(acquire_device_id(last_id, "overlap").is_err());
        drop(last);
        drop(first);

        let whole = acquire_major(major, "whole").unwrap();
        assert!(acquire_device_id(last_id, "overlap").is_err());
        assert!(acquire_major(major, "overlap").is_err());
        drop(whole);
        let _replacement = acquire_major(major, "replacement").unwrap();
    }

    #[ktest]
    fn interval_neighbors_and_distinct_majors_are_independent() {
        let major = MajorId::new(505);

        let middle = acquire_region(major, 8..16, "same").unwrap();
        let last = acquire_region(major, 24..32, "same").unwrap();
        let first = acquire_region(major, 0..8, "same").unwrap();
        let gap = acquire_region(major, 16..24, "same").unwrap();
        let other = acquire_region(MajorId::new(504), 0..32, "other").unwrap();

        for range in [1..7, 4..28, 7..9, 23..25] {
            assert!(acquire_region(major, range, "overlap").is_err());
        }
        assert_eq!(
            major_devices()
                .iter()
                .filter(|(id, _)| *id == major.get())
                .count(),
            4
        );

        drop((first, middle, gap, last, other));
        let _whole = acquire_major(major, "whole").unwrap();
    }

    #[ktest]
    fn dynamic_major_owner_reserves_and_releases_all_minors() {
        let owner = allocate_major("dynamic").unwrap();
        let major = owner.major();
        assert!(acquire_device_id(DeviceId::new(major, MinorId::new(0)), "conflict").is_err());
        drop(owner);

        let partial = acquire_device_id(DeviceId::new(major, MinorId::MAX), "partial").unwrap();
        let other = allocate_major("other").unwrap();
        assert_ne!(other.major(), major);
        drop((partial, other));
        let _whole = acquire_major(major, "whole").unwrap();
    }

    #[ktest]
    fn invalid_regions_do_not_reserve_numbers() {
        let major = MajorId::new(508);

        for (start, end) in [(0, 0), (4, 3), (0, MAX_MINOR + 2)] {
            let range = start..end;
            assert_eq!(
                acquire_region(major, range, "invalid")
                    .err()
                    .unwrap()
                    .error(),
                Errno::EINVAL
            );
        }
        assert_eq!(
            acquire_major(MajorId::new(MAX_MAJOR + 1), "invalid")
                .err()
                .unwrap()
                .error(),
            Errno::EINVAL
        );

        let last = acquire_region(major, MinorId::MAX.get()..MAX_MINOR + 1, "last").unwrap();
        drop(last);
        let _whole = acquire_major(major, "whole").unwrap();
    }
}
