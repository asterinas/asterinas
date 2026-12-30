// SPDX-License-Identifier: MPL-2.0

use std::{
    env,
    fmt::{self, Display, Formatter},
    process,
};

use clap::{ValueEnum, builder::PossibleValue};

use crate::{error::Errno, error_msg};

/// Supported architectures.
///
/// The target triple for each architecture is fixed and shall not
/// be assigned by the user. This is also different from the first
/// element of the target triple, but akin to the "target_arch" cfg
/// of Cargo:
/// <https://doc.rust-lang.org/reference/conditional-compilation.html#target_arch>
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Arch {
    #[serde(rename = "aarch64")]
    Aarch64,
    #[serde(rename = "riscv64")]
    RiscV64,
    #[serde(rename = "x86_64")]
    X86_64,
    #[serde(rename = "loongarch64")]
    LoongArch64,
}

impl ValueEnum for Arch {
    fn value_variants<'a>() -> &'a [Self] {
        &[
            Arch::Aarch64,
            Arch::RiscV64,
            Arch::X86_64,
            Arch::LoongArch64,
        ]
    }

    fn to_possible_value(&self) -> Option<PossibleValue> {
        match self {
            Arch::Aarch64 => Some(PossibleValue::new(self.to_str())),
            Arch::RiscV64 => Some(PossibleValue::new(self.to_str())),
            Arch::X86_64 => Some(PossibleValue::new(self.to_str())),
            Arch::LoongArch64 => Some(PossibleValue::new(self.to_str())),
        }
    }
}

impl Arch {
    /// Get the target triple for the architecture.
    pub fn triple(&self) -> &'static str {
        match self {
            Arch::Aarch64 => "aarch64-unknown-none-softfloat",
            Arch::RiscV64 => "riscv64imac-unknown-none-elf",
            Arch::X86_64 => "x86_64-unknown-none",
            Arch::LoongArch64 => "loongarch64-unknown-none-softfloat",
        }
    }

    pub fn system_qemu(&self) -> &'static str {
        match self {
            Arch::Aarch64 => "qemu-system-aarch64",
            Arch::RiscV64 => "qemu-system-riscv64",
            Arch::X86_64 => "qemu-system-x86_64",
            Arch::LoongArch64 => "qemu-system-loongarch64",
        }
    }

    pub fn to_str(self) -> &'static str {
        match self {
            Arch::Aarch64 => "aarch64",
            Arch::RiscV64 => "riscv64",
            Arch::X86_64 => "x86_64",
            Arch::LoongArch64 => "loongarch64",
        }
    }
}

impl Display for Arch {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_str())
    }
}

/// Returns `OSDK_TARGET_ARCH` or the host architecture reported by `rustc`.
///
/// Use [`default_arch_with`] when the caller must not invoke `rustc`.
/// Exits OSDK if `rustc` is missing (when needed)
/// or if the resolved architecture is unsupported.
pub fn get_default_arch() -> Arch {
    default_arch_with(rustc_host_arch)
}

/// Returns `OSDK_TARGET_ARCH`, calling `host_arch_fn` only if the variable is unset.
///
/// Exits OSDK if the resolved architecture is unsupported
/// rather than falling back to another default.
pub(crate) fn default_arch_with(host_arch_fn: impl FnOnce() -> String) -> Arch {
    let arch = match env::var("OSDK_TARGET_ARCH") {
        Ok(arch) => arch,
        Err(env::VarError::NotPresent) => host_arch_fn(),
        Err(env::VarError::NotUnicode(raw)) => {
            error_msg!("unsupported target architecture: {raw:?}");
            process::exit(Errno::ParseMetadata as _);
        }
    };
    Arch::from_str(&arch, false).unwrap_or_else(|err| {
        error_msg!("unsupported target architecture: {err}");
        process::exit(Errno::ParseMetadata as _);
    })
}

fn rustc_host_arch() -> String {
    let output = crate::util::new_command_checked_exists("rustc")
        .arg("-vV")
        .output()
        .expect("Failed to run rustc to get the host target");
    let output =
        std::str::from_utf8(&output.stdout).expect("`rustc -vV` didn't return utf8 output");

    let host = output
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .expect("`rustc -vV` didn't give a host target");
    match host.split('-').next().unwrap() {
        "riscv64gc" => "riscv64".to_owned(),
        arch => arch.to_owned(),
    }
}
