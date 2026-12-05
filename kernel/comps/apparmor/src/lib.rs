// SPDX-License-Identifier: MPL-2.0

//! The AppArmor Linux Security Module (LSM).
//!
//! This component registers AppArmor with the kernel LSM framework
//! and exposes its policy-management interface through securityfs.
//! Loaded profiles are validated against the supported ABI v5 subset
//! and stored as immutable snapshots to serve management queries
//! and future confinement and mediation hooks.

#![no_std]
#![deny(unsafe_code)]
#![feature(allocator_ext)]

extern crate alloc;

use aster_core::{
    prelude::*,
    security::lsm::{
        LsmFlags, LsmModule,
        hooks::{LsmAlienAccessHook, LsmCapabilityHook},
    },
};
use component::{ComponentInitError, init_component};

// Set this crate's log prefix for `ostd::log`.
macro_rules! __log_prefix {
    () => {
        "apparmor: "
    };
}

mod policy;
mod securityfs;

static APPARMOR_LSM: AppArmorLsm = AppArmorLsm;

/// The singleton AppArmor LSM descriptor registered with `aster-core`.
struct AppArmorLsm;

impl LsmModule for AppArmorLsm {
    fn name(&self) -> &'static str {
        "apparmor"
    }

    fn flags(&self) -> LsmFlags {
        LsmFlags::LEGACY_MAJOR | LsmFlags::EXCLUSIVE
    }

    fn init(&self) -> Result<()> {
        // Defer securityfs registration until AppArmor is selected by boot parameters
        // so `/sys/kernel/security/apparmor` is not exposed when the LSM is inactive.
        securityfs::register()
    }
}

// Inherit default pass-through hook implementations until task confinement
// and per-hook mediation are wired into the LSM stack.
impl LsmAlienAccessHook for AppArmorLsm {}

impl LsmCapabilityHook for AppArmorLsm {}

// Registers the AppArmor LSM before boot-time module selection seals the registry.
#[init_component]
fn init() -> Result<(), ComponentInitError> {
    if let Err(error) = aster_core::security::lsm::register(&APPARMOR_LSM) {
        ostd::error!("failed to register the AppArmor LSM: {:?}", error);
        return Err(ComponentInitError::Unknown);
    }

    Ok(())
}
