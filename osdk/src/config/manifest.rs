// SPDX-License-Identifier: MPL-2.0

use std::{collections::HashMap, fmt, fs, io, path::Path, process};

use clap::ValueEnum;
use serde::{Deserialize, Deserializer, Serialize, de};

use super::scheme::Scheme;
use crate::{error::Errno, error_msg, util};

#[expect(dead_code)]
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct OsdkMeta {
    #[serde(rename(serialize = "type", deserialize = "type"))]
    pub type_: ProjectType,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum ProjectType {
    Kernel,
    #[value(alias("lib"))]
    Library,
    Module,
}

/// The default and named configurations parsed from `OSDK.toml`.
///
/// Use [`Self::load`] for a Cargo project or [`Self::load_standalone`] when running without Cargo;
/// both validate the manifest and resolve scheme inheritance before returning,
/// and [`Self::get_scheme`] selects a resolved [`Scheme`].
/// Loading exits OSDK if a required manifest is missing,
/// or if a manifest is a dangling symlink, not a readable regular file, or invalid TOML.
/// Relative paths in the manifest resolve from the canonical manifest's parent directory,
/// even when `OSDK.toml` is a symlink.
#[derive(Clone, Debug, Default)]
pub struct TomlManifest {
    #[cfg_attr(not(test), expect(dead_code))]
    pub project_type: Option<ProjectType>,
    pub default_scheme: Scheme,
    pub map: HashMap<String, Scheme>,
}

impl TomlManifest {
    /// Loads `OSDK.toml` for the current Cargo project.
    ///
    /// Falls back to the workspace root only if the current directory has no `OSDK.toml`.
    /// Exits OSDK if Cargo metadata is unavailable,
    /// or on the manifest validation errors documented on [`TomlManifest`].
    pub fn load() -> Self {
        // Reject non-project directories before `Config::new` can expand `qemu.args`.
        let Some(metadata) = util::get_cargo_metadata(None::<&str>, None::<&[&str]>) else {
            error_msg!("cannot get Cargo metadata for the current project");
            process::exit(Errno::GetMetadata as _);
        };
        Self::load_local().unwrap_or_else(|| {
            let root = Path::new(metadata["workspace_root"].as_str().unwrap());
            Self::from_file(&root.join("OSDK.toml"))
        })
    }

    /// Loads a manifest without consulting Cargo.
    ///
    /// Returns `None` only when `path` is `None` and the current directory has no `OSDK.toml`.
    /// Exits OSDK on the manifest validation errors documented on [`TomlManifest`]
    /// (including a missing explicit `path`).
    /// Use [`Self::load`] when Cargo workspace fallback is required.
    pub(crate) fn load_standalone(path: Option<&Path>) -> Option<Self> {
        path.map(Self::from_file).or_else(Self::load_local)
    }

    /// Get the scheme given the scheme from the command line arguments.
    pub fn get_scheme(&self, scheme: Option<impl ToString>) -> &Scheme {
        if let Some(scheme) = scheme {
            log::info!("Using scheme `{}`", scheme.to_string());

            let Some(selected_scheme) = self.map.get(&scheme.to_string()) else {
                error_msg!("Scheme `{}` not found in `OSDK.toml`", scheme.to_string());
                process::exit(Errno::ParseMetadata as _);
            };

            selected_scheme
        } else {
            log::info!("Using default scheme");

            &self.default_scheme
        }
    }

    fn load_local() -> Option<Self> {
        let file = Path::new("OSDK.toml");
        // Following symlinks here would treat a broken link as a missing manifest.
        if file
            .symlink_metadata()
            .is_err_and(|err| err.kind() == io::ErrorKind::NotFound)
        {
            return None;
        }
        Some(Self::from_file(file))
    }

    fn from_file(file: &Path) -> Self {
        let path = util::resolve_regular_file(file);
        let contents = fs::read_to_string(&path).unwrap_or_else(|err| {
            error_msg!("cannot read {}: {err}", path.display());
            process::exit(Errno::GetMetadata as _);
        });
        let mut manifest: Self = toml::from_str(&contents).unwrap_or_else(|err| {
            error_msg!("cannot parse {}: {err}", path.display());
            process::exit(Errno::ParseMetadata as _);
        });

        manifest.default_scheme.work_dir = Some(path.parent().unwrap().to_owned());
        manifest.apply_inheritance();
        manifest
    }

    // Apply each scheme's defaults before inheriting from the top level.
    // Otherwise [run.qemu] would take precedence over [scheme.<name>.qemu].
    pub(super) fn apply_inheritance(&mut self) {
        self.default_scheme.run_and_test_inherit_from_global();
        for scheme in self.map.values_mut() {
            scheme.run_and_test_inherit_from_global();
            scheme.inherit(&self.default_scheme);
        }
    }
}

impl<'de> Deserialize<'de> for TomlManifest {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        enum Field {
            ProjectType,
            SupportedArchs,
            Boot,
            Grub,
            Qemu,
            Build,
            Run,
            Test,
            Scheme,
        }

        const EXPECTED: &[&str] = &[
            "project_type",
            "supported_archs",
            "boot",
            "grub",
            "qemu",
            "build",
            "run",
            "test",
            "scheme",
        ];

        impl<'de> Deserialize<'de> for Field {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                struct FieldVisitor;

                impl de::Visitor<'_> for FieldVisitor {
                    type Value = Field;

                    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                        formatter.write_str(&EXPECTED.join(", "))
                    }

                    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
                    where
                        E: de::Error,
                    {
                        match v {
                            "project_type" => Ok(Field::ProjectType),
                            "supported_archs" => Ok(Field::SupportedArchs),
                            "boot" => Ok(Field::Boot),
                            "grub" => Ok(Field::Grub),
                            "qemu" => Ok(Field::Qemu),
                            "build" => Ok(Field::Build),
                            "run" => Ok(Field::Run),
                            "test" => Ok(Field::Test),
                            "scheme" => Ok(Field::Scheme),
                            _ => Err(de::Error::unknown_field(v, EXPECTED)),
                        }
                    }
                }

                deserializer.deserialize_identifier(FieldVisitor)
            }
        }

        struct TomlManifestVisitor;

        impl<'de> de::Visitor<'de> for TomlManifestVisitor {
            type Value = TomlManifest;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("Scheme")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: de::MapAccess<'de>,
            {
                let mut project_type = None;
                let mut default_scheme = Scheme::empty();
                let mut scheme_map = HashMap::<String, Scheme>::new();

                macro_rules! match_and_add_option {
                    ($field:ident) => {{
                        let value = map.next_value()?;
                        if default_scheme.$field.is_some() {
                            error_msg!("Duplicated field `{}`", stringify!($field));
                            process::exit(Errno::ParseMetadata as _);
                        }
                        default_scheme.$field = Some(value);
                    }};
                }
                macro_rules! match_and_add_vec {
                    ($field:ident) => {{
                        let value = map.next_value()?;
                        if !default_scheme.$field.is_empty() {
                            error_msg!("Duplicated field `{}`", stringify!($field));
                            process::exit(Errno::ParseMetadata as _);
                        }
                        default_scheme.$field = value;
                    }};
                }

                while let Some(key) = map.next_key()? {
                    match key {
                        Field::ProjectType => {
                            let value: ProjectType = map.next_value()?;
                            project_type = Some(value);
                        }
                        Field::SupportedArchs => match_and_add_vec!(supported_archs),
                        Field::Boot => match_and_add_option!(boot),
                        Field::Grub => match_and_add_option!(grub),
                        Field::Qemu => match_and_add_option!(qemu),
                        Field::Build => match_and_add_option!(build),
                        Field::Run => match_and_add_option!(run),
                        Field::Test => match_and_add_option!(test),
                        Field::Scheme => {
                            let scheme: HashMap<String, Scheme> = map.next_value()?;
                            scheme_map = scheme;
                        }
                    }
                }

                Ok(TomlManifest {
                    project_type,
                    default_scheme,
                    map: scheme_map,
                })
            }
        }

        deserializer.deserialize_struct("TomlManifest", EXPECTED, TomlManifestVisitor)
    }
}
