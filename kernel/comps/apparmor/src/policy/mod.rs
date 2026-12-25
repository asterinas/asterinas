// SPDX-License-Identifier: MPL-2.0

//! AppArmor profiles and copy-on-write policy storage.
//!
//! [`PolicyStore`] publishes immutable [`PolicySet`] snapshots via copy-on-write
//! so securityfs queries briefly clone the current snapshot handle and then read
//! without holding the store mutex or blocking policy updates.

use alloc::{string::String, sync::Arc, vec::Vec};

use aster_core::prelude::*;
use ostd::sync::Mutex;

mod abi;

// Limit each upload separately from the number of names kept in the store.
pub(super) const MAX_POLICY_BLOB_SIZE: usize = 1024 * 1024;
const MAX_LOADED_PROFILES: usize = 1024;
pub(super) const MAX_PROFILE_NAME_LEN: usize = 255;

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
#[derive(Debug)]
pub(super) struct Profile {
    name: String,
    mode: ProfileMode,
}

impl Profile {
    pub(super) fn name(&self) -> &str {
        &self.name
    }

    pub(super) fn mode(&self) -> ProfileMode {
        self.mode
    }

    fn new(name: String, mode: ProfileMode) -> Self {
        Self { name, mode }
    }
}

/// An immutable, name-sorted snapshot of all currently loaded profiles.
///
/// Keeping `profiles` sorted by name gives deterministic `profiles` listings
/// and O(log n) binary search for duplicate detection and removal.
#[derive(Debug)]
pub(super) struct PolicySet {
    profiles: Vec<Arc<Profile>>,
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

        let total_len = current_profiles
            .len()
            .checked_add(1)
            .filter(|total| *total <= MAX_LOADED_PROFILES)
            .ok_or_else(|| errno!(ENOSPC))?;

        let mut profiles = Vec::new();
        profiles
            .try_reserve_exact(total_len)
            .map_err(|_| errno!(ENOMEM))?;
        profiles.extend_from_slice(current_profiles);
        profiles.insert(index, Arc::try_new(profile).map_err(|_| errno!(ENOMEM))?);

        Ok(Self { profiles })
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
        Ok(Some(Self { profiles }))
    }
}

/// The global policy store publishing copy-on-write [`PolicySet`] snapshots.
///
/// Parsing and name validation run outside the mutex to minimize lock hold time;
/// readers acquire an [`Arc`] clone via [`PolicyStore::snapshot`] and release
/// the lock immediately before performing any I/O.
pub(super) struct PolicyStore {
    current: Mutex<Option<Arc<PolicySet>>>,
}

impl PolicyStore {
    /// Decodes a packed policy blob and atomically inserts it into the store.
    pub(super) fn load(&self, blob: &[u8]) -> Result<()> {
        // Decode outside the mutex so malformed uploads do not stall concurrent readers.
        let profile = abi::decode(blob)?;
        let mut guard = self.current.lock();
        let next = PolicySet::try_insert(guard.as_deref(), profile)?;
        *guard = Some(Arc::try_new(next).map_err(|_| errno!(ENOMEM))?);
        Ok(())
    }

    /// Removes the named profile from the store by publishing a new snapshot.
    pub(super) fn remove(&self, name: &[u8]) -> Result<()> {
        let name = name.strip_suffix(&[0]).unwrap_or(name);
        let name = abi::validate_profile_name(name)?;
        let mut guard = self.current.lock();
        let current = guard.as_ref().ok_or_else(|| errno!(ENOENT))?;
        *guard = current
            .try_remove(name)?
            .map(Arc::try_new)
            .transpose()
            .map_err(|_| errno!(ENOMEM))?;
        Ok(())
    }

    /// Returns the current policy snapshot, if any.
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

#[cfg(ktest)]
mod test {
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn policy_set_maintains_sorted_profiles_across_insert_and_remove() {
        let new_profile_fn = |name: &str| Profile::new(name.into(), ProfileMode::Enforce);
        let first = PolicySet::try_insert(None, new_profile_fn("beta")).unwrap();
        let second = PolicySet::try_insert(Some(&first), new_profile_fn("alpha")).unwrap();
        assert_eq!(first.profiles.len(), 1);
        let next = PolicySet::try_insert(Some(&second), new_profile_fn("gamma")).unwrap();
        assert_eq!(
            next.profiles
                .iter()
                .map(|profile| profile.name())
                .collect::<Vec<_>>(),
            ["alpha", "beta", "gamma"]
        );
        assert!(matches!(
            PolicySet::try_insert(Some(&next), new_profile_fn("alpha")),
            Err(error) if error.error() == Errno::EEXIST
        ));
        assert!(matches!(
            next.try_remove("missing"),
            Err(error) if error.error() == Errno::ENOENT
        ));
        let remaining = next.try_remove("alpha").unwrap().unwrap();
        assert_eq!(
            remaining
                .profiles
                .iter()
                .map(|profile| profile.name())
                .collect::<Vec<_>>(),
            ["beta", "gamma"]
        );
        assert_eq!(next.profiles.len(), 3);
        let last = remaining.try_remove("gamma").unwrap().unwrap();
        assert_eq!(last.profiles[0].name(), "beta");
        assert!(last.try_remove("beta").unwrap().is_none());
    }
}
