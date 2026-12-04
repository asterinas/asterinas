// SPDX-License-Identifier: MPL-2.0

//! LSM module registration and boot-time selection.
//!
//! The kernel always enables mandatory LSMs first. The capability module is
//! mandatory because ordinary capability enforcement must not depend on boot
//! parameters.
//! All other built-in and component-registered LSM modules are optional
//! and selected according to boot parameters.
//!
//! Linux provides two kernel command-line parameters for choosing additional
//! LSM modules: `lsm=` is the modern ordered module list, while `security=` is
//! the legacy selector for one major LSM.
//!
//! When `lsm=` is specified, its comma-separated module names are appended after
//! the mandatory modules in that order. Unknown module names are ignored with a
//! warning, and duplicate names are ignored after their first selection.
//!
//! Exclusive modules listed in `lsm=` are processed in order: the first selected
//! exclusive module is kept, and later exclusive entries are ignored.
//!
//! When only `security=` is specified, the default optional LSM stack is selected
//! after the mandatory modules. The named module is then selected if it is a
//! legacy major LSM; if it is also exclusive, it replaces the currently selected
//! exclusive module.
//!
//! If both parameters are specified, `security=` is ignored because `lsm=`
//! describes the optional enabled stack. If neither parameter is specified, the
//! mandatory modules plus the default optional stack are used.

mod capability;
pub(crate) mod yama;

use spin::Once;

use super::{LsmFlags, LsmModule};
use crate::prelude::*;

static LSM_PARAM: Once<String> = Once::new();
static LEGACY_SECURITY_PARAM: Once<String> = Once::new();

aster_cmdline::define_kv_param!("lsm", LSM_PARAM);
aster_cmdline::define_kv_param!("security", LEGACY_SECURITY_PARAM);

/// LSM modules that are always enabled before boot-selected modules.
static MANDATORY_MODULES: [&'static dyn LsmModule; 1] = [&capability::CAPABILITY_LSM];

/// LSM modules provided by `aster-core`; components register separately.
static ALL_BUILTIN_MODULES: [&'static dyn LsmModule; 2] =
    [&capability::CAPABILITY_LSM, &yama::YAMA_LSM];

/// The fallback optional LSM stack used when no boot-time selector is specified.
pub(super) static DEFAULT_OPTIONAL_MODULES: [&'static dyn LsmModule; 1] = [&yama::YAMA_LSM];

static ALL_MODULES_BY_NAME: Once<BTreeMap<&'static str, &'static dyn LsmModule>> = Once::new();
static ACTIVE_MODULES: Once<Box<[&'static dyn LsmModule]>> = Once::new();
static MODULE_REGISTRY: SpinLock<ModuleRegistry> = SpinLock::new(ModuleRegistry::new());

/// Boot-time registry collecting component-provided LSM modules prior to selection.
///
/// Once boot-time selection begins in [`active_modules`], the registry is sealed
/// and frozen into [`Once`]-backed tables so hook dispatch remains lock-free.
enum ModuleRegistry {
    Open(Vec<&'static dyn LsmModule>),
    Sealed,
}

impl ModuleRegistry {
    const fn new() -> Self {
        Self::Open(Vec::new())
    }

    fn register(&mut self, module: &'static dyn LsmModule) -> Result<()> {
        let Self::Open(modules) = self else {
            return Err(errno!(EBUSY, "the LSM registry is sealed"));
        };

        let name = module.name();
        if name.is_empty() || name.contains(',') || name.chars().any(char::is_whitespace) {
            return Err(errno!(EINVAL, "invalid LSM module name"));
        }

        if ALL_BUILTIN_MODULES
            .iter()
            .chain(modules.iter())
            .any(|registered| registered.name() == name)
        {
            return Err(errno!(EEXIST, "the LSM module is already registered"));
        }

        modules
            .try_reserve(1)
            .map_err(|_| errno!(ENOMEM, "failed to allocate LSM registry entry"))?;
        modules.push(module);
        Ok(())
    }

    fn seal(&mut self) -> Vec<&'static dyn LsmModule> {
        match core::mem::replace(self, Self::Sealed) {
            Self::Open(modules) => modules,
            Self::Sealed => {
                debug_assert!(false, "the LSM registry was sealed twice");
                Vec::new()
            }
        }
    }
}

pub(super) fn register(module: &'static dyn LsmModule) -> Result<()> {
    MODULE_REGISTRY.lock().register(module)
}

pub(super) fn active_modules() -> &'static [&'static dyn LsmModule] {
    ACTIVE_MODULES
        .call_once(|| {
            let modules_by_name = ALL_MODULES_BY_NAME.call_once(|| {
                let extensions = MODULE_REGISTRY.lock().seal();
                build_modules_by_name(extensions)
            });
            ModuleSelection::select_from_boot_params(modules_by_name).into_modules()
        })
        .as_ref()
}

fn build_modules_by_name(
    extensions: Vec<&'static dyn LsmModule>,
) -> BTreeMap<&'static str, &'static dyn LsmModule> {
    let mut modules_by_name = BTreeMap::new();
    for module in ALL_BUILTIN_MODULES.iter().copied().chain(extensions) {
        let previous = modules_by_name.insert(module.name(), module);
        debug_assert!(previous.is_none(), "duplicate LSM module name");
    }
    modules_by_name
}

#[derive(Default)]
struct ModuleSelection {
    selected_modules: Vec<&'static dyn LsmModule>,
    selected_names: BTreeSet<&'static str>,
    exclusive_module_name: Option<&'static str>,
}

impl ModuleSelection {
    fn select_from_boot_params(
        modules_by_name: &BTreeMap<&'static str, &'static dyn LsmModule>,
    ) -> Self {
        let mut selection = Self::default();
        for module in MANDATORY_MODULES {
            selection.push(module);
        }

        match (LSM_PARAM.get(), LEGACY_SECURITY_PARAM.get()) {
            (Some(lsm_param), security_param) => {
                if security_param.is_some() {
                    warn!("`security=` is ignored because `lsm=` is specified");
                }

                for name in lsm_param
                    .split(',')
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                {
                    let Some(module) = modules_by_name.get(name).copied() else {
                        warn!("unknown LSM module `{}` in `lsm=`", name);
                        continue;
                    };

                    selection.push(module);
                }
            }
            (None, security_param) => {
                for module in DEFAULT_OPTIONAL_MODULES.iter().copied() {
                    selection.push(module);
                }

                let Some(security_param) = security_param else {
                    return selection;
                };
                let name = security_param.trim();

                if name.is_empty() {
                    warn!("`security=` requires an LSM module name");
                    return selection;
                }

                let Some(module) = modules_by_name.get(name).copied() else {
                    warn!("unknown LSM module `{}` in `security=`", name);
                    return selection;
                };

                if !module.flags().contains(LsmFlags::LEGACY_MAJOR) {
                    warn!(
                        "LSM module `{}` is ignored because `security=` only selects legacy major modules",
                        name
                    );
                    return selection;
                }

                if module.flags().contains(LsmFlags::EXCLUSIVE)
                    && let Some(module_name) = selection.exclusive_module_name.take()
                {
                    selection
                        .selected_modules
                        .retain(|module| module.name() != module_name);
                    selection.selected_names.remove(module_name);
                }

                selection.push(module);
            }
        }

        selection
    }

    fn into_modules(self) -> Box<[&'static dyn LsmModule]> {
        self.selected_modules.into_boxed_slice()
    }

    fn push(&mut self, module: &'static dyn LsmModule) {
        let name = module.name();

        if !self.selected_names.insert(name) {
            warn!("duplicate LSM module `{}` is ignored", name);
            return;
        }

        if module.flags().contains(LsmFlags::EXCLUSIVE) {
            if let Some(exclusive_name) = self.exclusive_module_name {
                self.selected_names.remove(name);
                warn!(
                    "LSM module `{}` is ignored because exclusive module `{}` is already enabled",
                    name, exclusive_name
                );
                return;
            }

            self.exclusive_module_name = Some(name);
        }

        self.selected_modules.push(module);
    }
}

#[cfg(ktest)]
mod test {
    use ostd::prelude::ktest;

    use super::*;
    use crate::security::lsm::hooks::{LsmAlienAccessHook, LsmCapabilityHook};

    struct DummyLsm(&'static str);

    impl LsmModule for DummyLsm {
        fn name(&self) -> &'static str {
            self.0
        }

        fn flags(&self) -> LsmFlags {
            LsmFlags::empty()
        }
    }

    impl LsmAlienAccessHook for DummyLsm {}
    impl LsmCapabilityHook for DummyLsm {}

    static DUMMY_A: DummyLsm = DummyLsm("dummy_a");
    static DUMMY_B: DummyLsm = DummyLsm("dummy_b");
    static DUMMY_EMPTY: DummyLsm = DummyLsm("");
    static DUMMY_COMMA: DummyLsm = DummyLsm("a,b");
    static DUMMY_SPACE: DummyLsm = DummyLsm("a b");
    static DUMMY_YAMA: DummyLsm = DummyLsm("yama");

    #[ktest]
    fn module_registry_validates_seals_and_merges_modules() {
        let mut registry = ModuleRegistry::new();

        for invalid in [&DUMMY_EMPTY, &DUMMY_COMMA, &DUMMY_SPACE] {
            assert!(matches!(
                registry.register(invalid),
                Err(error) if error.error() == Errno::EINVAL
            ));
        }

        assert!(matches!(
            registry.register(&DUMMY_YAMA),
            Err(error) if error.error() == Errno::EEXIST
        ));

        registry.register(&DUMMY_A).unwrap();
        assert!(matches!(
            registry.register(&DUMMY_A),
            Err(error) if error.error() == Errno::EEXIST
        ));
        registry.register(&DUMMY_B).unwrap();

        let sealed = registry.seal();
        assert_eq!(sealed.len(), 2);
        assert!(matches!(
            registry.register(&DUMMY_B),
            Err(error) if error.error() == Errno::EBUSY
        ));

        let by_name = build_modules_by_name(sealed);
        assert!(by_name.contains_key("capability"));
        assert!(by_name.contains_key("yama"));
        assert!(by_name.contains_key("dummy_a"));
        assert!(by_name.contains_key("dummy_b"));
    }
}
