// SPDX-License-Identifier: MPL-2.0

use std::{
    collections::HashMap,
    ffi::OsStr,
    fs::{self, File},
    io::{self, BufRead, BufReader, Result, Seek, SeekFrom, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{LazyLock, Mutex},
};

use crate::{error::Errno, error_msg};

use quote::ToTokens;

pub fn ostd_dep() -> String {
    if let Some("1") = option_env!("OSDK_LOCAL_DEV") {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("CARGO_MANIFEST_DIR should have a parent directory")
            .join("ostd");
        let path = path.to_string_lossy();
        format!("ostd = {{ path = \"{}\" }}", path)
    } else {
        // OSTD shares the same version with OSDK, so just use the version of OSDK here.
        const OSTD_VERSION: &str = env!("CARGO_PKG_VERSION");
        format!("ostd = {{ version = \"{}\" }}", OSTD_VERSION)
    }
}

fn cargo() -> Command {
    new_command_checked_exists("cargo")
}

/// Create a new library crate with cargo
pub fn cargo_new_lib(crate_name: &str) {
    let mut command = cargo();
    command.args(["new", "--lib", crate_name]);
    let status = command.status().unwrap();
    if !status.success() {
        error_msg!("Failed to create new crate");
        std::process::exit(Errno::CreateCrate as _);
    }
}

/// Get the Cargo metadata parsed from the standard output
/// of the invocation of Cargo. Return `None` if the command
/// fails or the `current_dir` is not in a Cargo workspace.
pub fn get_cargo_metadata<S1: AsRef<Path>, S2: AsRef<OsStr>>(
    current_dir: Option<S1>,
    cargo_args: Option<&[S2]>,
) -> Option<serde_json::Value> {
    let mut command = cargo();
    command.args(["metadata", "--no-deps", "--format-version", "1"]);

    if let Some(current_dir) = current_dir {
        command.current_dir(current_dir);
    }

    if let Some(cargo_args) = cargo_args {
        command.args(cargo_args);
    }

    let output = command.output().unwrap();

    if !output.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    Some(serde_json::from_str(&stdout).unwrap())
}

pub fn get_target_directory() -> PathBuf {
    let metadata = get_cargo_metadata(None::<&str>, None::<&[&str]>).unwrap();
    metadata
        .get("target_directory")
        .unwrap()
        .as_str()
        .unwrap()
        .into()
}

/// Information about an OSDK crate.
#[derive(Clone, Debug)]
pub struct CrateInfo {
    pub name: String,
    pub version: String,
    pub path: String,
    /// Whether the crate is a kernel crate.
    ///
    /// If a crate contains the `ostd::main` macro, it is a kernel crate (akin
    /// to the binary crate in a normal Rust project, but it is a library from
    /// the perspective of Cargo).
    pub is_kernel_crate: bool,
}

/// Gets the default crates in the current directory.
pub fn get_current_crates() -> Vec<CrateInfo> {
    // To avoid the overhead of parsing the Cargo metadata and reading the
    // source multiple times.
    static MEMOIZED: LazyLock<Mutex<HashMap<PathBuf, Vec<CrateInfo>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    let current_dir = std::env::current_dir().unwrap();
    let mut memoized = MEMOIZED.lock().unwrap();
    if let Some(crates) = memoized.get(&current_dir) {
        return crates.clone();
    }

    // If the current directory's crate info is not memoized, parse the Cargo
    // metadata.

    let metadata = get_cargo_metadata(None::<&str>, None::<&[&str]>).unwrap();
    let packages = metadata.get("packages").unwrap().as_array().unwrap();

    let default_members = metadata
        .get("workspace_default_members")
        .unwrap()
        .as_array()
        .unwrap();

    let mut result = Vec::new();

    for member in default_members {
        let member_meta = packages
            .iter()
            .find(|p| {
                let Some(p_id) = p.get("id") else {
                    return false;
                };
                p_id == member
            })
            .unwrap();

        let is_kernel_crate = package_contains_ostd_main(member_meta);

        let parsed_id = parse_package_id_string(member.as_str().unwrap());

        result.push(CrateInfo {
            name: parsed_id.name,
            version: parsed_id.version,
            path: parsed_id.path,
            is_kernel_crate,
        });
    }

    memoized.insert(current_dir, result.clone());

    result
}

/// Get the kernel crate in the current directory.
///
/// If the current directory is a virtual workspace and no/multiple kernel
/// crate is found, This function will print an error message and exit the
/// process.
pub fn get_kernel_crate() -> CrateInfo {
    let crates = get_current_crates();
    let kernel_crates: Vec<_> = crates.iter().filter(|c| c.is_kernel_crate).collect();
    if kernel_crates.len() == 1 {
        kernel_crates[0].clone()
    } else if kernel_crates.is_empty() {
        error_msg!("No kernel crate found in the current workspace");
        std::process::exit(Errno::NoKernelCrate as _);
    } else {
        error_msg!("Multiple kernel crates found in the current workspace");
        std::process::exit(Errno::TooManyCrates as _);
    }
}

/// Returns the canonical path to a regular file without opening it.
///
/// Checking the file type first avoids blocking on a FIFO
/// when no writer is connected (see `fifo(7)`).
/// Use [`resolve_readable_file`] when passing the path to QEMU instead of opening it in OSDK.
/// Both helpers exit OSDK if the path cannot be resolved or is not a regular file.
pub(crate) fn resolve_regular_file(path: &Path) -> PathBuf {
    let resolved = path.canonicalize().unwrap_or_else(|err| {
        error_msg!("cannot resolve {}: {err}", path.display());
        std::process::exit(Errno::GetMetadata as _);
    });
    if !resolved.is_file() {
        error_msg!("not a regular file: {}", path.display());
        std::process::exit(Errno::GetMetadata as _);
    }
    resolved
}

/// Returns the canonical path to a readable regular file, or exits OSDK.
///
/// Use [`resolve_regular_file`] when the caller opens the file itself.
/// Because the descriptor is closed immediately,
/// this check cannot guarantee the file remains readable when QEMU later opens it.
pub(crate) fn resolve_readable_file(path: &Path) -> PathBuf {
    let resolved = resolve_regular_file(path);
    File::open(&resolved).unwrap_or_else(|err| {
        error_msg!("cannot read {}: {err}", resolved.display());
        std::process::exit(Errno::GetMetadata as _);
    });
    resolved
}

/// Creates a [`Command`] for `executable`, or exits OSDK if it cannot be found.
///
/// A bare name is resolved against `PATH` in the caller's directory
/// so calling [`Command::current_dir`] later does not change which executable runs.
pub fn new_command_checked_exists(executable: impl AsRef<Path>) -> Command {
    let executable = executable.as_ref();
    let Ok(path) = which::which(executable) else {
        error_msg!(
            "Executable {:?} cannot be found in PATH, please install the corresponding package",
            executable
        );
        std::process::exit(Errno::ExecutableNotFound as _);
    };
    // A child may run in another directory. Resolve relative PATH entries here,
    // without following symlinks such as the Rust toolchain proxies.
    let path = std::path::absolute(path).unwrap_or_else(|err| {
        error_msg!("cannot resolve executable {}: {err}", executable.display());
        std::process::exit(Errno::ExecutableNotFound as _);
    });
    Command::new(path)
}

fn package_contains_ostd_main(package: &serde_json::Value) -> bool {
    let src_path = {
        let targets = package.get("targets").unwrap().as_array().unwrap();
        if targets.len() != 1 {
            return false;
        }
        targets[0].get("src_path").unwrap().as_str().unwrap()
    };

    let file = {
        let content = fs::read_to_string(src_path).unwrap();
        syn::parse_file(&content).unwrap()
    };

    file_contains_ostd_main_macro(&file)
}

fn file_contains_ostd_main_macro(file: &syn::File) -> bool {
    for item in &file.items {
        let syn::Item::Fn(item_fn) = item else {
            continue;
        };

        for attr in &item_fn.attrs {
            let attr = format!("{}", attr.to_token_stream());
            if attr.as_str() == "# [ostd :: main]" || attr.as_str() == "#[main]" {
                return true;
            }
        }
    }

    false
}

struct ParsedID {
    pub name: String,
    pub version: String,
    pub path: String,
}

fn parse_package_id_string(package_id: &str) -> ParsedID {
    // Prior to 202403 (Rust 1.77.1), the package id string here is in the form of
    // "<crate_name> <crate_version> (path+file://<crate_path>)".
    // After that, it's
    // "path+file://<crate_path>#<crate_name>@<crate_version>", in which the crate
    // name might not exist if it is the last component of the path.
    if package_id.starts_with("path+file://") {
        // After 1.77.1
        if package_id.contains('@') {
            let package_id_segments = package_id.split(['#', '@']).collect::<Vec<&str>>();
            ParsedID {
                name: package_id_segments[1].to_string(),
                version: package_id_segments[2].to_string(),
                path: package_id_segments[0]
                    .trim_start_matches("path+file://")
                    .to_string(),
            }
        } else {
            let package_id_segments = package_id.split(['#']).collect::<Vec<&str>>();
            let path = package_id_segments[0]
                .trim_start_matches("path+file://")
                .to_string();
            ParsedID {
                name: PathBuf::from(path.clone())
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_string(),
                version: package_id_segments[1].to_string(),
                path,
            }
        }
    } else {
        // Before 1.77.1
        let default_member = package_id.split(' ').collect::<Vec<&str>>();
        ParsedID {
            name: default_member[0].to_string(),
            version: default_member[1].to_string(),
            path: default_member[2]
                .trim_start_matches("(path+file://")
                .trim_end_matches(')')
                .to_string(),
        }
    }
}

/// Returns log lines as raw bytes starting from the end of the file.
///
/// Returns `None` if `path` is not a readable, seekable regular file.
pub(crate) fn qemu_log_lines(path: &Path) -> Option<impl Iterator<Item = Vec<u8>>> {
    // A serial stream may be a pipe. Opening a FIFO can block, and
    // RevBufReader requires a seekable input.
    if !path.is_file() {
        return None;
    }
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::End(0)).ok()?;
    Some(
        rev_buf_reader::RevBufReader::new(file)
            .split(b'\n')
            .map_while(Result::ok),
    )
}

/// Prints a symbolized guest panic trace from the last 500 lines of `qemu_log`.
///
/// Pass the kernel binary matching `qemu_log`
/// so `addr2line` resolves the right source lines.
/// Whenever `qemu_log` is a readable regular file,
/// `addr2line` is spawned before scanning for a panic,
/// so a missing `addr2line` exits OSDK even without a panic.
pub fn trace_panic_from_log(qemu_log: &Path, bin_path: PathBuf) {
    let Some(lines) = qemu_log_lines(qemu_log) else {
        return;
    };
    let lines: Vec<String> = lines
        .take(500)
        .filter_map(|bytes| String::from_utf8(bytes).ok())
        .collect();
    let mut trace_exists = false;
    let mut stack_num = 0;
    let pc_matcher = regex::Regex::new(r" - pc (0x[0-9a-fA-F]+)").unwrap();
    let exe = bin_path.to_string_lossy();

    let mut addr2line = new_command_checked_exists("addr2line");
    addr2line.args(["-e", &exe, "-f", "-C"]);
    let mut addr2line_proc = addr2line
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    for line in lines.into_iter().rev() {
        if line.contains("Printing stack trace:") {
            println!("[OSDK] The kernel seems panicked. Parsing stack trace for source lines:");
            trace_exists = true;
        }
        if trace_exists && let Some(cap) = pc_matcher.captures(&line) {
            let pc = cap.get(1).unwrap().as_str();
            let mut stdin = addr2line_proc.stdin.as_ref().unwrap();
            stdin.write_all(pc.as_bytes()).unwrap();
            stdin.write_all(b"\n").unwrap();
            let mut function = String::new();
            let mut line = String::new();
            let mut stdout = BufReader::new(addr2line_proc.stdout.as_mut().unwrap());
            stdout.read_line(&mut function).unwrap();
            stdout.read_line(&mut line).unwrap();
            stack_num += 1;
            println!("({: >3}) {}", stack_num, function.trim());
            println!("          at {}", line.trim());
        }
    }
    addr2line_proc.kill().unwrap();
    addr2line_proc.wait().unwrap();
}

/// Returns the QEMU monitor command to save the last reported coverage buffer.
///
/// Returns `Ok(None)` if `log` is unavailable or contains no coverage record.
/// If the last record is malformed,
/// returns an error rather than falling back to an earlier record.
pub(crate) fn coverage_command(log: &Path) -> Result<Option<String>> {
    const PREFIX: &[u8] = b"#### Coverage: ";
    let Some(record) =
        qemu_log_lines(log).and_then(|mut lines| lines.find(|line| line.starts_with(PREFIX)))
    else {
        return Ok(None);
    };

    let (addr, size) = parse_coverage_buffer(&record[PREFIX.len()..]).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid coverage record in QEMU log",
        )
    })?;
    Ok(Some(format!(
        "memsave 0x{addr:x} {size} coverage.profraw\n"
    )))
}

fn parse_coverage_buffer(record: &[u8]) -> Option<(usize, usize)> {
    let line = std::str::from_utf8(record).ok()?;
    let (addr, size) = line.trim_end().split_once(' ')?;
    let addr = usize::from_str_radix(addr.strip_prefix("0x")?, 16).ok()?;
    Some((addr, size.parse().ok()?))
}

/// A guard that ensures the current working directory is restored
/// to its original state when the guard goes out of scope.
pub struct DirGuard(PathBuf);

impl DirGuard {
    /// Creates a new `DirGuard` that restores the provided directory
    /// when it goes out of scope.
    ///
    /// # Arguments
    ///
    /// * `original_dir` - The directory to restore when the guard is dropped.
    pub fn new(original_dir: PathBuf) -> Self {
        Self(original_dir)
    }

    /// Creates a new `DirGuard` using the current working directory as the original directory.
    pub fn from_current_dir() -> Self {
        Self::new(std::env::current_dir().unwrap())
    }

    /// Stores the current directory as the original directory and
    /// changes the working directory to the specified `new_dir`.
    ///
    /// # Arguments
    ///
    /// * `new_dir` - The directory to switch to.
    pub fn change_dir(new_dir: impl AsRef<Path>) -> Self {
        let original_dir_guard = DirGuard::from_current_dir();
        std::env::set_current_dir(new_dir.as_ref()).unwrap();
        original_dir_guard
    }
}

impl Drop for DirGuard {
    fn drop(&mut self) {
        std::env::set_current_dir(&self.0).unwrap();
    }
}

/// Attempts to create a hard link from `from` to `to`.
/// If the hard link operation fails (e.g., due to crossing file systems),
/// it falls back to performing a file copy.
///
/// # Arguments
/// - `from`: The source file path.
/// - `to`: The destination file path.
///
/// # Returns
/// - `Ok(0)` if the hard link is successfully created or both paths already point to the same file
///   (no data was copied).
/// - `Ok(size)` where `size` is the number of bytes copied if the hard link failed and a copy was performed.
/// - `Err(error)` if an error occurred during the copy operation.
pub fn hard_link_or_copy<P: AsRef<Path>, Q: AsRef<Path>>(from: P, to: Q) -> Result<u64> {
    let from_metadata = fs::metadata(&from)?;
    // If the destination is already a hard link to the source, creating another hard link will
    // fail because the destination exists, and falling back to `fs::copy` would truncate the file.
    if let Ok(to_metadata) = fs::metadata(&to)
        && from_metadata.dev() == to_metadata.dev()
        && from_metadata.ino() == to_metadata.ino()
    {
        info!(
            "Skipping copy because {:?} and {:?} point to the same file",
            from.as_ref(),
            to.as_ref()
        );
        return Ok(0);
    }

    if fs::hard_link(&from, &to).is_err() {
        info!("Copying {:?} -> {:?}", from.as_ref(), to.as_ref());
        return fs::copy(from, to);
    }
    info!("Linking {:?} -> {:?}", from.as_ref(), to.as_ref());
    Ok(0)
}

#[cfg(test)]
mod coverage_tests {
    use super::*;

    #[test]
    fn skip_non_text_output_and_non_file_logs() {
        let log = tempfile::NamedTempFile::new().unwrap();
        fs::write(log.path(), b"#### Coverage: 0x100 16\r\n\xff\n").unwrap();
        assert_eq!(
            coverage_command(log.path()).unwrap().as_deref(),
            Some("memsave 0x100 16 coverage.profraw\n")
        );
        fs::write(log.path(), b"shutdown\n").unwrap();
        assert!(coverage_command(log.path()).unwrap().is_none());
        assert!(coverage_command(Path::new("/dev/null")).unwrap().is_none());
    }
}
