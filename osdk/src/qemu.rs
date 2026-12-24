// SPDX-License-Identifier: MPL-2.0

//! QEMU launch, shutdown supervision, and exit status handling.
//!
//! This module exposes [`BootSource`], [`EmptyCmdline`], [`MonitorConfig`], and [`run`]
//! to boot a resolved [`Qemu`] configuration alongside the host daemons
//! managed by [`crate::daemon`].
//! Callers in [`crate::bundle`] and [`crate::commands`] pass
//! [`BootSource::kernel`] (with [`EmptyCmdline`]) for direct boot
//! or [`BootSource::Drive`] for a GRUB image,
//! then interpret the returned [`ExitStatus`] with
//! [`check_qemu_exit_status`] or [`classify_qemu_exit_status`].
//!
//! See [`run`] for working-directory, daemon-cleanup, and early-exit guarantees,
//! and [`MonitorConfig`] for when QEMU requires monitor-driven teardown.

use std::{
    fs::Permissions,
    io::{self, BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{self, ExitStatus},
    time::{Duration, Instant},
};

use tempfile::TempDir;

use crate::{
    arch::Arch,
    config::scheme::{Boot, Qemu},
    daemon::{DaemonSupervisor, SignalGuard},
    error::Errno,
    error_msg, util,
};

/// The monitor I/O timeout and the interval between connection attempts.
///
/// Short waits let the supervisor keep checking for signals and daemon exits.
const MONITOR_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// The time limit for connecting to the monitor or waiting for QEMU to quit.
///
/// This limit does not apply while the guest runs or QEMU saves coverage data.
const MONITOR_TIMEOUT: Duration = Duration::from_secs(10);

const MONITOR_SOCKET: &str = "monitor.sock";

/// Policy for QEMU's `-append` flag when both kernel and init arguments are empty.
///
/// Distinguishes an explicit empty command line from omitting `-append`,
/// which lets QEMU keep any command line configured through `-readconfig`.
pub(crate) enum EmptyCmdline {
    /// An explicit `-append "--"` that overrides any `-readconfig` command line.
    EmitSeparator,
    /// Omission of `-append` so any `-readconfig` command line stays in effect.
    OmitAppend,
}

/// The kernel or boot drive to present to QEMU.
pub(crate) enum BootSource {
    /// A direct boot via `-kernel`, with optional `-initrd` and `-append`.
    Kernel {
        kernel: PathBuf,
        initramfs: Option<PathBuf>,
        cmdline: Option<String>,
    },
    /// The complete value of `-drive` for a GRUB ISO or qcow2 image.
    Drive(String),
}

impl BootSource {
    /// Prepares a direct boot with the selected initramfs and guest arguments.
    ///
    /// See [`EmptyCmdline`] for how empty argument lists are handled.
    /// For a GRUB image, use [`Self::Drive`] instead.
    pub(crate) fn kernel(kernel: PathBuf, boot: &Boot, empty: EmptyCmdline) -> Self {
        // `BootScheme::finalize` inserts the separator even when both lists are empty.
        let cmdline = match empty {
            EmptyCmdline::OmitAppend if boot.kcmdline == ["--"] => None,
            _ => Some(boot.kcmdline.join(" ")),
        };
        Self::Kernel {
            kernel,
            initramfs: boot.initramfs.clone(),
            cmdline,
        }
    }

    fn configure(self, command: &mut process::Command, args: Vec<String>) {
        match self {
            Self::Kernel {
                kernel,
                initramfs,
                cmdline,
            } => {
                // Put explicit boot options last so they override QEMU's `-readconfig` defaults.
                command.args(args).arg("-kernel").arg(kernel);
                if let Some(initramfs) = initramfs {
                    command.arg("-initrd").arg(initramfs);
                } else {
                    info!("No initramfs specified");
                }
                if let Some(cmdline) = cmdline {
                    command.arg("-append").arg(cmdline);
                }
            }
            Self::Drive(options) => {
                command.arg("-drive").arg(options).args(args);
            }
        }
    }
}

/// Settings for monitoring guest shutdown and collecting coverage over QEMU's monitor socket.
///
/// Pass this to [`run`] to send `quit` when QEMU pauses on shutdown.
/// For coverage collection and RISC-V SBI shutdown failure detection,
/// set [`Self::log`] and configure QEMU to write guest output to that file.
pub(crate) struct MonitorConfig {
    /// Guest architecture and log file read for shutdown failures and coverage records.
    pub log: Option<MonitorLog>,
}

/// Guest log metadata used by [`MonitorConfig`] during shutdown supervision.
pub(crate) struct MonitorLog {
    /// The guest architecture, used to enable RISC-V SBI shutdown detection.
    pub arch: Arch,
    /// The guest log read for shutdown failures and coverage records.
    pub path: PathBuf,
}

/// Runs QEMU and its host daemons in `work_dir` and returns QEMU's raw exit status.
///
/// Pass the same `work_dir` used in [`crate::config::scheme::QemuScheme::apply_args`]
/// so relative paths in expanded `qemu.args` and daemon arguments resolve in the same directory.
/// Pass `None` for `monitor` when QEMU exits on its own,
/// or a [`MonitorConfig`] when OSDK must drive shutdown or coverage collection.
///
/// All managed host daemons are stopped before returning, even when QEMU exits nonzero.
/// Setup or supervision failures and termination signals stop managed processes
/// and exit OSDK without running caller destructors.
pub(crate) fn run(
    qemu: &Qemu,
    work_dir: &Path,
    boot: BootSource,
    monitor: Option<MonitorConfig>,
) -> ExitStatus {
    let signal = SignalGuard::install().unwrap_or_else(|errno| process::exit(errno as _));
    let mut command = util::new_command_checked_exists(&qemu.path);
    command.current_dir(work_dir);
    boot.configure(&mut command, qemu.argv());

    let mut supervisor = DaemonSupervisor::start(&qemu.with_daemons, work_dir, &signal)
        .unwrap_or_else(|errno| process::exit(errno as _));
    let monitor = monitor.map(|config| {
        let socket_dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .unwrap_or_else(|err| {
                error_msg!("cannot create QEMU monitor directory: {err}");
                supervisor.abort(None, Errno::ExecuteCommand);
            });
        let socket = socket_dir.path().join(MONITOR_SOCKET);
        let escaped = socket.to_string_lossy().replace(',', ",,");
        command
            .arg("-monitor")
            .arg(format!("unix:{escaped},server,nowait"));
        (socket_dir, config)
    });

    info!("Running QEMU: {command:#?}");
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => {
            error_msg!("failed to start QEMU: {err}");
            // Remove the socket directory now. `abort` exits without running destructors.
            drop(monitor);
            supervisor.abort(None, Errno::ExecuteCommand);
        }
    };

    let mut monitor = monitor.map(|(socket_dir, config)| {
        let stream = connect_to_qemu_monitor(socket_dir, &mut child, &signal)
            .unwrap_or_else(|errno| supervisor.abort(Some(&mut child), errno));
        stream
            .set_read_timeout(Some(MONITOR_POLL_INTERVAL))
            .and_then(|()| stream.set_write_timeout(Some(MONITOR_POLL_INTERVAL)))
            .unwrap_or_else(|err| {
                error_msg!("failed to set QEMU monitor timeout: {err}");
                supervisor.abort(Some(&mut child), Errno::ExecuteCommand);
            });
        Monitor::new(stream, config)
    });

    supervisor
        .wait_for_qemu(&mut child, || {
            monitor.as_mut().map_or(Ok(()), Monitor::poll)
        })
        .unwrap_or_else(|errno| process::exit(errno as _))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum QemuExit {
    Success,
    Failed,
    Unknown,
}

pub(crate) fn classify_qemu_exit_status(exit_status: ExitStatus) -> QemuExit {
    // On x86, `isa-debug-exit` encodes `ostd::QemuExitCode` as `(code << 1) | 1`.
    // Other nonzero statuses are not guest results.
    const OSTD_EXIT_SUCCESS: i32 = 0x10;
    const OSTD_EXIT_FAILED: i32 = 0x20;
    const QEMU_EXIT_SUCCESS: i32 = (OSTD_EXIT_SUCCESS << 1) | 1;
    const QEMU_EXIT_FAILED: i32 = (OSTD_EXIT_FAILED << 1) | 1;

    match exit_status.code() {
        Some(0 | QEMU_EXIT_SUCCESS) => QemuExit::Success,
        Some(QEMU_EXIT_FAILED) => QemuExit::Failed,
        _ => QemuExit::Unknown,
    }
}

/// Returns on guest success, or exits OSDK with 1 for failure or 2 for an unknown result.
///
/// Used by single-VM launches;
/// `test` calls [`classify_qemu_exit_status`] directly
/// so it can run remaining crates before exiting.
pub(crate) fn check_qemu_exit_status(status: ExitStatus) {
    match classify_qemu_exit_status(status) {
        QemuExit::Success => {}
        QemuExit::Failed => process::exit(1),
        QemuExit::Unknown => process::exit(2),
    }
}

// While a status reply is pending, `line` may hold a partial response.
// Resume that read after a timeout instead of sending a second request.
struct Monitor {
    reader: BufReader<UnixStream>,
    line: String,
    status_pending: bool,
    state: MonitorState,
}

// A status reply can signal guest shutdown in `Running`. In `Saving` it
// confirms that `memsave` finished. Start the quit deadline only in `Exiting`
// so a slow coverage dump cannot exhaust it.
enum MonitorState {
    Running(MonitorConfig),
    Saving,
    Exiting(Instant),
}

impl Monitor {
    fn new(stream: UnixStream, config: MonitorConfig) -> Self {
        Self {
            reader: BufReader::new(stream),
            line: String::new(),
            status_pending: false,
            state: MonitorState::Running(config),
        }
    }

    fn poll(&mut self) -> Result<(), Errno> {
        if let MonitorState::Exiting(deadline) = self.state {
            if Instant::now() >= deadline {
                error_msg!("QEMU did not exit within {MONITOR_TIMEOUT:?} of monitor teardown");
                return Err(Errno::ExecuteCommand);
            }
            return Ok(());
        }

        if let Err(err) = self.exchange() {
            // Read timeouts return `Ok(())` inside `exchange`, so a timeout here
            // came from a monitor write. Do not retry it: QEMU may already have
            // part of the command.
            if is_timeout(&err) || err.kind() == io::ErrorKind::InvalidData {
                error_msg!("QEMU monitor: {err}");
                return Err(Errno::ExecuteCommand);
            }
            // QEMU may close the monitor just before it exits.
            info!("lost the QEMU monitor: {err}");
            self.state = MonitorState::Exiting(Instant::now() + MONITOR_TIMEOUT);
        }
        Ok(())
    }

    fn exchange(&mut self) -> io::Result<()> {
        if !self.status_pending {
            self.reader.get_mut().write_all(b"info status\n")?;
            self.status_pending = true;
        }
        let paused = match read_shutdown_status(&mut self.reader, &mut self.line) {
            Err(err) if is_timeout(&err) => return Ok(()),
            result => result?,
        };
        self.status_pending = false;

        if let MonitorState::Running(config) = &self.state {
            if !paused
                && !config
                    .log
                    .as_ref()
                    .is_some_and(|log| log.arch == Arch::RiscV64 && sbi_shutdown_failed(&log.path))
            {
                return Ok(());
            }
            if let Some(log) = &config.log
                && let Some(command) = util::coverage_command(&log.path)?
            {
                self.state = MonitorState::Saving;
                return self.reader.get_mut().write_all(command.as_bytes());
            }
        }

        self.state = MonitorState::Exiting(Instant::now() + MONITOR_TIMEOUT);
        self.reader.get_mut().write_all(b"quit\n")
    }
}

// If RISC-V firmware rejects the shutdown request, QEMU never pauses.
// Check the last log line instead of waiting for a monitor state change.
fn sbi_shutdown_failed(path: &Path) -> bool {
    util::qemu_log_lines(path)
        .and_then(|mut lines| lines.next())
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .is_some_and(|line| {
            line.contains("SBI system_reset cannot shut down the underlying machine")
        })
}

fn read_shutdown_status(reader: &mut BufReader<UnixStream>, line: &mut String) -> io::Result<bool> {
    loop {
        if reader.read_line(line)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if line.starts_with("Error:") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                line.trim_end().to_owned(),
            ));
        }
        let status = line
            .starts_with("VM status:")
            .then(|| line.trim_end() == "VM status: paused (shutdown)");
        line.clear();
        if let Some(paused) = status {
            return Ok(paused);
        }
    }
}

fn is_timeout(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

/// Waits for QEMU to accept a connection on its monitor socket.
///
/// Takes `socket_dir` by value so the socket and directory are removed before returning,
/// even on failure before [`DaemonSupervisor::abort`] exits OSDK.
/// Returns [`Errno::Interrupted`] on a termination signal,
/// or [`Errno::ExecuteCommand`] if QEMU exits early or the socket is not ready within [`MONITOR_TIMEOUT`].
fn connect_to_qemu_monitor(
    socket_dir: TempDir,
    qemu_child: &mut process::Child,
    signal: &SignalGuard,
) -> Result<UnixStream, Errno> {
    let socket_path = socket_dir.path().join(MONITOR_SOCKET);
    let deadline = Instant::now() + MONITOR_TIMEOUT;
    while Instant::now() < deadline {
        if signal.received_signal().is_some() {
            return Err(Errno::Interrupted);
        }
        if let Ok(stream) = UnixStream::connect(&socket_path) {
            return Ok(stream);
        }
        if let Ok(Some(status)) = qemu_child.try_wait() {
            error_msg!("QEMU exited ({status}) before its monitor socket was ready");
            return Err(Errno::ExecuteCommand);
        }
        std::thread::sleep(MONITOR_POLL_INTERVAL);
    }
    error_msg!(
        "QEMU monitor socket {} is not ready after {MONITOR_TIMEOUT:?}",
        socket_path.display()
    );
    Err(Errno::ExecuteCommand)
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt;

    use super::*;

    #[test]
    fn qemu_exit_statuses() {
        for (code, expected) in [
            (0, QemuExit::Success),
            (1, QemuExit::Unknown),
            (32, QemuExit::Unknown),
            (33, QemuExit::Success),
            (64, QemuExit::Unknown),
            (65, QemuExit::Failed),
        ] {
            let status = ExitStatus::from_raw(code << 8);
            assert_eq!(classify_qemu_exit_status(status), expected, "exit {code}");
        }
    }

    #[test]
    fn boot_argument_order() {
        let mut direct = process::Command::new("qemu");
        BootSource::Kernel {
            kernel: "guest".into(),
            initramfs: None,
            cmdline: None,
        }
        .configure(&mut direct, vec!["-readconfig".into(), "vm.cfg".into()]);
        assert!(
            direct
                .get_args()
                .eq(["-readconfig", "vm.cfg", "-kernel", "guest"])
        );

        let mut drive = process::Command::new("qemu");
        BootSource::Drive("file=boot.iso".into())
            .configure(&mut drive, vec!["-drive".into(), "file=data".into()]);
        assert!(
            drive
                .get_args()
                .eq(["-drive", "file=boot.iso", "-drive", "file=data"])
        );
    }

    #[test]
    fn monitor_quits_after_shutdown() {
        use std::io::Read;

        let mut log = tempfile::NamedTempFile::new().unwrap();
        writeln!(log, "#### Coverage: 0x100 16").unwrap();
        let (stream, mut peer) = UnixStream::pair().unwrap();
        let mut monitor = Monitor::new(
            stream,
            MonitorConfig {
                log: Some(MonitorLog {
                    arch: Arch::X86_64,
                    path: log.path().to_owned(),
                }),
            },
        );
        peer.write_all(b"VM status: paused (shutdown)\r\n").unwrap();
        monitor.poll().unwrap();
        assert!(matches!(monitor.state, MonitorState::Saving));
        peer.write_all(b"VM status: paused (shutdown)\r\n").unwrap();
        monitor.poll().unwrap();
        let expected = b"info status\nmemsave 0x100 16 coverage.profraw\ninfo status\nquit\n";
        let mut commands = vec![0; expected.len()];
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        peer.read_exact(&mut commands).unwrap();
        assert_eq!(commands, expected);

        // A stalled peer can keep its socket open after reading `quit`.
        monitor.state = MonitorState::Exiting(Instant::now());
        assert!(matches!(monitor.poll(), Err(Errno::ExecuteCommand)));
    }

    #[test]
    fn monitor_disconnect_is_not_guest_shutdown() {
        let (stream, mut peer) = UnixStream::pair().unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        peer.write_all(b"VM status: running\r\nVM status: paused (shutdown)\r\n")
            .unwrap();
        assert!(!super::read_shutdown_status(&mut reader, &mut line).unwrap());
        assert!(super::read_shutdown_status(&mut reader, &mut line).unwrap());
        drop(peer);
        assert!(super::read_shutdown_status(&mut reader, &mut line).is_err());
    }
}
