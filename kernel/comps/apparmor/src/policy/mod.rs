// SPDX-License-Identifier: MPL-2.0

//! AppArmor profiles and copy-on-write policy storage.
//!
//! A [`Profile`] owns its validated metadata, a unique [`SysNodeId`],
//! and the original packed ABI bytes served through `raw_data`.
//! [`PolicyStore`] publishes immutable [`PolicySet`] snapshots via copy-on-write
//! so securityfs queries and future confinement lookups briefly clone the
//! current snapshot handle and then read or traverse without holding the store
//! mutex or blocking policy updates.

use alloc::{string::String, sync::Arc, vec::Vec};
use core::fmt::Write;

use aster_core::prelude::*;
use aster_systree::{SysNodeId, SysStr};
use ostd::sync::Mutex;

mod abi;

// Bounded policy quotas paired with fallible allocations prevent oversized
// or repeated policy uploads from exhausting kernel memory.
pub(super) const MAX_POLICY_BLOB_SIZE: usize = 1024 * 1024;
const MAX_LOADED_PROFILES: usize = 1024;
// Limit policy bytes in the current set; old snapshots and open nodes can retain more.
const MAX_POLICY_STORE_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_PROFILE_NAME_LEN: usize = 255;
const MAX_DIRECTORY_SUFFIX_LEN: usize = 21; // A dot and at most 20 decimal digits.

/// The enforcement mode of a loaded AppArmor [`Profile`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ProfileMode {
    Enforce,
    Complain,
}

impl ProfileMode {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Enforce => "enforce",
            Self::Complain => "complain",
        }
    }
}

/// An immutable AppArmor profile stored in [`PolicySet`].
///
/// Each loaded instance receives a fresh [`SysNodeId`] so securityfs directory
/// entries and future stale-label checks can distinguish profiles that share
/// the same name across remove-and-reload cycles.
#[derive(Debug)]
pub(super) struct Profile {
    name: String,
    mode: ProfileMode,
    raw_data: Vec<u8>,
    id: SysNodeId,
    directory_name: SysStr,
}

impl Profile {
    pub(super) fn name(&self) -> &str {
        &self.name
    }

    pub(super) fn mode(&self) -> ProfileMode {
        self.mode
    }

    pub(super) fn raw_data(&self) -> &[u8] {
        &self.raw_data
    }

    pub(super) fn id(&self) -> &SysNodeId {
        &self.id
    }

    pub(super) fn directory_name(&self) -> &SysStr {
        &self.directory_name
    }

    #[cfg(ktest)]
    pub(super) fn new_for_ktest(
        name: String,
        mode: ProfileMode,
        raw_data: Vec<u8>,
    ) -> Result<Self> {
        Self::new(name, mode, raw_data)
    }

    fn new(name: String, mode: ProfileMode, raw_data: Vec<u8>) -> Result<Self> {
        let id = SysNodeId::new();
        let mut directory_name = String::new();
        directory_name
            .try_reserve_exact(MAX_PROFILE_NAME_LEN)
            .map_err(|_| errno!(ENOMEM))?;
        // Follow Linux's name mangling, but truncate to leave room for the unique ID.
        // Reference: <https://github.com/torvalds/linux/blob/db2ddb87143519e20a95aa36c60b36107b736a58/security/apparmor/apparmorfs.c#L111>.
        for byte in name.trim_start_matches(['/', '.']).bytes() {
            let byte = match byte {
                b'/' => b'.',
                b' ' => b'_',
                byte if byte.is_ascii_alphanumeric() || b"._-".contains(&byte) => byte,
                _ => continue,
            };
            if directory_name.len() == MAX_PROFILE_NAME_LEN - MAX_DIRECTORY_SUFFIX_LEN {
                break;
            }
            directory_name.push(char::from(byte));
        }
        write!(directory_name, ".{}", id.as_u64()).unwrap();
        Ok(Self {
            name,
            mode,
            raw_data,
            id,
            directory_name: directory_name.into(),
        })
    }
}

/// An immutable, name-sorted snapshot of all currently loaded profiles.
///
/// Keeping `profiles` sorted by name gives deterministic `profiles` listings
/// and O(log n) binary search for duplicate detection and removal.
#[derive(Debug)]
pub(super) struct PolicySet {
    profiles: Vec<Arc<Profile>>,
    charged_bytes: usize,
}

impl PolicySet {
    pub(super) fn profiles(&self) -> &[Arc<Profile>] {
        &self.profiles
    }

    fn try_insert(current: Option<&Self>, profile: Profile) -> Result<Self> {
        let current_profiles = current.map_or(&[][..], |set| set.profiles.as_slice());
        let index =
            match current_profiles.binary_search_by(|current| current.name().cmp(profile.name())) {
                Ok(_) => return Err(errno!(EEXIST)),
                Err(index) => index,
            };

        let current_len = current.map_or(0, |set| set.profiles.len());
        let total_len = current_len
            .checked_add(1)
            .filter(|total| *total <= MAX_LOADED_PROFILES)
            .ok_or_else(|| errno!(ENOSPC))?;

        let charge = profile.raw_data().len();
        let current_charge = current.map_or(0, |set| set.charged_bytes);
        let charged_bytes = current_charge
            .checked_add(charge)
            .filter(|total| *total <= MAX_POLICY_STORE_BYTES)
            .ok_or_else(|| errno!(ENOSPC))?;

        let mut profiles = Vec::new();
        profiles
            .try_reserve_exact(total_len)
            .map_err(|_| errno!(ENOMEM))?;
        profiles.extend_from_slice(current_profiles);
        profiles.insert(index, try_new_arc(profile)?);

        Ok(Self {
            profiles,
            charged_bytes,
        })
    }

    fn try_remove(&self, name: &str) -> Result<Option<Self>> {
        let index = self
            .profiles
            .binary_search_by(|profile| profile.name().cmp(name))
            .map_err(|_| errno!(ENOENT))?;
        if self.profiles.len() == 1 {
            return Ok(None);
        }

        let mut profiles = Vec::new();
        profiles
            .try_reserve_exact(self.profiles.len() - 1)
            .map_err(|_| errno!(ENOMEM))?;
        profiles.extend_from_slice(&self.profiles[..index]);
        profiles.extend_from_slice(&self.profiles[index + 1..]);
        Ok(Some(Self {
            profiles,
            charged_bytes: self.charged_bytes - self.profiles[index].raw_data().len(),
        }))
    }
}

/// The global policy store publishing copy-on-write [`PolicySet`] snapshots.
///
/// Parsing and name validation run outside the mutex to minimize lock hold time;
/// readers acquire an [`Arc`] clone via [`PolicyStore::snapshot`] and release
/// the lock immediately before performing any I/O or traversal.
pub(super) struct PolicyStore {
    current: Mutex<Option<Arc<PolicySet>>>,
}

impl PolicyStore {
    /// Decodes a packed policy blob and atomically inserts it into the store.
    pub(super) fn load(&self, blob: Vec<u8>) -> Result<()> {
        if blob.len() > MAX_POLICY_BLOB_SIZE {
            return Err(errno!(E2BIG));
        }

        // Decode outside the mutex so malformed uploads do not stall concurrent readers.
        let profile = abi::decode(blob)?;
        let mut guard = self.current.lock();
        // Publish only after allocation succeeds, leaving the old set intact on error.
        let next = PolicySet::try_insert(guard.as_deref(), profile)?;
        *guard = Some(try_new_arc(next)?);
        Ok(())
    }

    /// Removes the named profile from the store by publishing a new snapshot.
    pub(super) fn remove(&self, name: &[u8]) -> Result<()> {
        let name = name.strip_suffix(&[0]).unwrap_or(name);
        let name = abi::validate_profile_name(name)?;
        let mut guard = self.current.lock();
        let current = guard.as_ref().ok_or_else(|| errno!(ENOENT))?;
        *guard = match current.try_remove(name)? {
            Some(next) => Some(try_new_arc(next)?),
            None => None,
        };
        Ok(())
    }

    /// Briefly locks the store to clone the current [`PolicySet`] snapshot, if non-empty.
    pub(super) fn snapshot(&self) -> Option<Arc<PolicySet>> {
        self.current.lock().clone()
    }

    const fn new() -> Self {
        Self {
            current: Mutex::new(None),
        }
    }
}

pub(super) static POLICY_STORE: PolicyStore = PolicyStore::new();

#[track_caller]
fn try_new_arc<T>(value: T) -> Result<Arc<T>> {
    Arc::try_new(value).map_err(|_| errno!(ENOMEM))
}

#[cfg(ktest)]
mod test {
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn policy_set_derives_and_releases_byte_charges() {
        aster_systree::init_for_ktest();
        let new_profile_fn =
            |name: &str, bytes| Profile::new(name.into(), ProfileMode::Enforce, bytes).unwrap();
        let first = PolicySet::try_insert(None, new_profile_fn("beta", alloc::vec![1; 5])).unwrap();
        assert_eq!(first.charged_bytes, 5);
        let second =
            PolicySet::try_insert(Some(&first), new_profile_fn("alpha", alloc::vec![2; 3]))
                .unwrap();
        assert_eq!(second.charged_bytes, 8);
        assert_eq!(first.charged_bytes, 5);
        assert_eq!(first.profiles.len(), 1);
        let next = PolicySet::try_insert(Some(&second), new_profile_fn("gamma", alloc::vec![3; 2]))
            .unwrap();
        assert_eq!(next.charged_bytes, 10);
        assert_eq!(
            next.profiles
                .iter()
                .map(|profile| profile.name())
                .collect::<Vec<_>>(),
            ["alpha", "beta", "gamma"]
        );
        assert!(matches!(
            PolicySet::try_insert(Some(&next), new_profile_fn("alpha", alloc::vec![4])),
            Err(error) if error.error() == Errno::EEXIST
        ));
        assert!(matches!(next.try_remove("missing"), Err(error) if error.error() == Errno::ENOENT));
        assert_eq!(next.charged_bytes, 10);
        let remaining = next.try_remove("alpha").unwrap().unwrap();
        assert_eq!(remaining.charged_bytes, 7);
        assert_eq!(
            remaining
                .profiles
                .iter()
                .map(|profile| profile.name())
                .collect::<Vec<_>>(),
            ["beta", "gamma"]
        );
        assert_eq!(next.profiles.len(), 3);
        assert_eq!(next.charged_bytes, 10);
        let last = remaining.try_remove("gamma").unwrap().unwrap();
        assert_eq!(last.charged_bytes, 5);
        assert_eq!(last.profiles[0].name(), "beta");
        assert!(last.try_remove("beta").unwrap().is_none());
        assert_eq!(last.charged_bytes, 5);
    }
}
