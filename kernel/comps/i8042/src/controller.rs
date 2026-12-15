// SPDX-License-Identifier: MPL-2.0

//! Provides i8042 PS/2 Controller I/O port access.
//!
//! Reference: <https://wiki.osdev.org/I8042_PS/2_Controller>
//!

use core::sync::atomic::{AtomicBool, Ordering};

use bitflags::bitflags;
use ostd::{
    arch::{device::io_port::ReadWriteAccess, irq::MappedIrqLine, kernel::ACPI_INFO},
    io::IoPort,
    sync::{LocalIrqDisabled, Mutex, SpinLock},
};
use spin::Once;

use super::serio::{PortConfig, PortKind, SerioPort, TranslationMode};

/// An I8042 PS/2 Controller.
///
/// It issues controller commands, reads and writes the configuration byte,
/// handles polling timeouts, and serializes access to the I/O ports.
pub(super) struct I8042Controller {
    ports: SpinLock<ControllerPorts, LocalIrqDisabled>,
    // Serialize writes and keep the configuration byte so we can update it
    // without reading from the shared output buffer while IRQs are enabled.
    config: Mutex<Configuration>,
    irqs: Once<(MappedIrqLine, Option<MappedIrqLine>)>,
}

/// The i8042 I/O ports for low-level register reads, writes, and status checks.
struct ControllerPorts {
    data_port: IoPort<u8, ReadWriteAccess>,
    status_or_command_port: IoPort<u8, ReadWriteAccess>,
}

impl I8042Controller {
    pub(super) fn new() -> Result<Self, I8042ControllerError> {
        Ok(Self {
            ports: SpinLock::new(ControllerPorts::new()?),
            config: Mutex::new(Configuration::empty()),
            irqs: Once::new(),
        })
    }

    pub(super) fn is_present() -> bool {
        if !Self::is_present_acpi() {
            // The PS/2 controller does not exist. See:
            // <https://uefi.org/specs/ACPI/6.5/05_ACPI_Software_Programming_Model.html#ia-pc-boot-architecture-flags>.
            //
            // However, it may actually be present and enumerable from other sources, such as PnP
            // devices. See:
            // <https://elixir.bootlin.com/linux/v6.18/source/drivers/input/serio/i8042-acpipnpio.h#L1578>.
            //
            // Currently, we lack the necessary support, so we allow the user to manually override
            // the ACPI flag by appending "i8042.exist" to the kernel command line.
            //
            // TODO: Add support for enumerating PnP devices and remove the command line option.
            if !Self::is_present_cmdline() {
                ostd::info!(
                    "ACPI says i8042 controller is absent; \
                    if it is incorrect, append 'i8042.exist' in cmdline to override it"
                );
                return false;
            } else {
                ostd::info!(
                    "ACPI says i8042 controller is absent; \
                    however, it is overridden by 'i8042.exist' in cmdline"
                );
            }
        } else {
            ostd::info!("ACPI says i8042 controller is present");
        }

        true
    }

    /// Returns the original translation mode and whether a second port is present.
    pub(super) fn init(&self) -> Result<(TranslationMode, bool), I8042ControllerError> {
        const SELF_TEST_OK: u8 = 0x55;
        const PORT_TEST_OK: u8 = 0x00;

        // The steps to initialize the i8042 controller are from:
        // <https://wiki.osdev.org/I8042_PS/2_Controller#Initialising_the_PS/2_Controller>.

        // Disable devices so that they won't send data at the wrong time and mess up initialization.
        self.wait_and_send_command(Command::DisableFirstPort)?;
        self.wait_and_send_command(Command::DisableSecondPort)?;

        // Flush the output buffer by reading from the data port and discarding the data.
        self.flush_output_buffer();

        // Disable translation so the keyboard driver receives unmodified command replies.
        let mut config = self.read_configuration()?;
        let translation_mode = config.translation_mode();
        config.remove(
            Configuration::FIRST_PORT_INTERRUPT_ENABLED
                | Configuration::FIRST_PORT_TRANSLATION_ENABLED
                | Configuration::SECOND_PORT_INTERRUPT_ENABLED,
        );
        self.write_configuration(&config)?;

        if I8042_RESET.load(Ordering::Relaxed) {
            // Perform controller self-test.
            self.wait_and_send_command(Command::TestController)?;
            let result = self.wait_and_recv_data()?;
            if result != SELF_TEST_OK {
                // Any value other than `SELF_TEST_OK` indicates a self-test fail.
                return Err(I8042ControllerError::ControllerTestFailed);
            }
            // The self-test may reset the controller. Restore the original configuration.
            self.write_configuration(&config)?;
            // The ports may have been enabled if the controller was reset. Flush the output buffer.
            self.flush_output_buffer();
        }

        // Determine if there are two channels.
        self.wait_and_send_command(Command::EnableSecondPort)?;
        let has_second_port = config.contains(Configuration::SECOND_PORT_CLOCK_DISABLED)
            && !self
                .read_configuration()?
                .contains(Configuration::SECOND_PORT_CLOCK_DISABLED);
        self.wait_and_send_command(Command::DisableSecondPort)?;
        // Flush the output buffer again since we may have enabled the second port.
        self.flush_output_buffer();

        // Per the OSDev wiki, we should perform interface tests to the first PS/2 port. But the
        // command is unreliable. Many chipsets return error codes even when the interface is
        // perfectly functional.
        //
        // We skip it following the common practice. Linux defines the command but never calls it,
        // and EDK II skips it by default.
        //
        // Reference:
        // <https://elixir.bootlin.com/linux/v7.0/source/include/linux/i8042.h#L19>
        // <https://github.com/tianocore/edk2/blob/edk2-stable202605/MdeModulePkg/Bus/Isa/Ps2KeyboardDxe/Ps2KbdCtrller.c#L1690>

        // Perform interface tests to the second PS/2 port (if it exists).
        if has_second_port {
            self.wait_and_send_command(Command::TestSecondPort)?;
            let result = self.wait_and_recv_data()?;
            if result != PORT_TEST_OK {
                return Err(I8042ControllerError::SecondPortTestFailed);
            }
        }

        *self.config.lock() = config;
        Ok((translation_mode, has_second_port))
    }

    pub(super) fn enable_ports(
        &self,
        keyboard: &SerioPort,
        mouse: Option<&SerioPort>,
        keyboard_irq: MappedIrqLine,
        mouse_irq: Option<MappedIrqLine>,
    ) -> Result<(), I8042ControllerError> {
        // Port initialization sends commands that also take the configuration lock.
        let mut config = *self.config.lock();

        // Enable the first PS/2 port (keyboard).
        self.wait_and_send_command(Command::EnableFirstPort)?;
        if let PortConfig::Keyboard(mode) = keyboard.config() {
            if let Err(err) = super::keyboard::init(keyboard, mode) {
                ostd::warn!("i8042 keyboard initialization failed: {err:?}");
            } else if let TranslationMode::Hardware = mode {
                config.insert(Configuration::FIRST_PORT_TRANSLATION_ENABLED);
            }
        }
        // Temporarily disable the first PS/2 port to avoid interference.
        self.wait_and_send_command(Command::DisableFirstPort)?;
        self.flush_output_buffer();

        // Enable the second PS/2 port (mouse) if it exists.
        if let Some(port) = mouse {
            self.wait_and_send_command(Command::EnableSecondPort)?;
            if let Err(err) = super::mouse::init(port) {
                ostd::warn!("i8042 mouse initialization failed: {err:?}");
            }
            // Temporarily disable the second PS/2 port to avoid interference.
            self.wait_and_send_command(Command::DisableSecondPort)?;
            self.flush_output_buffer();
        }

        config.remove(Configuration::FIRST_PORT_CLOCK_DISABLED);
        config.insert(Configuration::FIRST_PORT_INTERRUPT_ENABLED);
        if mouse_irq.is_some() {
            config.remove(Configuration::SECOND_PORT_CLOCK_DISABLED);
            config.insert(Configuration::SECOND_PORT_INTERRUPT_ENABLED);
        }

        // Re-enable the ports and turn on interrupts for each registered IRQ.
        self.write_configuration(&config)?;
        *self.config.lock() = config;
        self.irqs.call_once(|| (keyboard_irq, mouse_irq));
        Ok(())
    }

    pub(super) fn write(&self, kind: PortKind, data: u8) -> Result<(), I8042ControllerError> {
        // A keyboard write must not split the AUX prefix from its data byte.
        let _guard = self.config.lock();

        if kind == PortKind::Aux {
            self.wait_and_send_command(Command::WriteToSecondPort)?;
        }
        self.wait_and_send_data(data)
    }

    pub(super) fn receive_data(&self) -> Option<(Status, u8)> {
        self.ports.lock().receive_data()
    }

    pub(super) fn reset_cpu(&self) {
        let _ = self.ports.lock().send_command(Command::CpuReset);
    }

    fn wait_and_send_data(&self, data: u8) -> Result<(), I8042ControllerError> {
        spin_wait_until(Timeout::Short, || self.ports.lock().send_data(data).ok())
            .ok_or(I8042ControllerError::OutputBusy)
    }

    pub(super) fn wait_and_recv_data(&self) -> Result<u8, I8042ControllerError> {
        spin_wait_until(Timeout::Short, || self.receive_data())
            .map(|(_, data)| data)
            .ok_or(I8042ControllerError::NoInput)
    }

    /// Waits a long time for the data to be received.
    ///
    /// This is usually used when performing a reset that takes a long time to complete.
    pub(super) fn wait_long_and_recv_data(&self) -> Result<u8, I8042ControllerError> {
        spin_wait_until(Timeout::Long, || self.receive_data())
            .map(|(_, data)| data)
            .ok_or(I8042ControllerError::NoInput)
    }

    /// Waits for the specified data to be received.
    ///
    /// This is typically used when waiting for an acknowledgment of a command. Any garbage data
    /// before the acknowledgment is ignored.
    pub(super) fn wait_for_specific_data(&self, data: &[u8]) -> Result<u8, I8042ControllerError> {
        spin_wait_until(Timeout::Short, || {
            let (_, byte) = self.receive_data()?;
            data.contains(&byte).then_some(byte)
        })
        .ok_or(I8042ControllerError::NoInput)
    }

    fn is_present_acpi() -> bool {
        ACPI_INFO
            .get()
            .unwrap()
            .boot_flags
            .is_some_and(|flags| flags.motherboard_implements_8042())
    }

    /// Checks if the kernel command line contains the "i8042.exist" option.
    fn is_present_cmdline() -> bool {
        I8042_EXIST.load(Ordering::Relaxed)
    }

    fn read_configuration(&self) -> Result<Configuration, I8042ControllerError> {
        self.wait_and_send_command(Command::ReadConfiguration)?;
        self.wait_and_recv_data()
            .map(Configuration::from_bits_retain)
    }

    fn write_configuration(&self, config: &Configuration) -> Result<(), I8042ControllerError> {
        self.wait_and_send_command(Command::WriteConfiguration)?;
        self.wait_and_send_data(config.bits())
    }

    fn wait_and_send_command(&self, command: Command) -> Result<(), I8042ControllerError> {
        spin_wait_until(Timeout::Short, || {
            self.ports.lock().send_command(command).ok()
        })
        .ok_or(I8042ControllerError::OutputBusy)
    }

    fn flush_output_buffer(&self) {
        while self.receive_data().is_some() {}
    }
}

impl ControllerPorts {
    fn new() -> Result<Self, I8042ControllerError> {
        const DATA_PORT_ADDR: u16 = 0x60;
        const STATUS_OR_COMMAND_PORT_ADDR: u16 = 0x64;

        Ok(Self {
            data_port: IoPort::acquire(DATA_PORT_ADDR)
                .map_err(|_| I8042ControllerError::IoPortUnavailable)?,
            status_or_command_port: IoPort::acquire(STATUS_OR_COMMAND_PORT_ADDR)
                .map_err(|_| I8042ControllerError::IoPortUnavailable)?,
        })
    }

    fn send_command(&mut self, command: Command) -> Result<(), I8042ControllerError> {
        if self.read_status().contains(Status::INPUT_BUFFER_IS_FULL) {
            return Err(I8042ControllerError::OutputBusy);
        }
        self.status_or_command_port.write(command as u8);
        Ok(())
    }

    fn send_data(&mut self, data: u8) -> Result<(), I8042ControllerError> {
        if self.read_status().contains(Status::INPUT_BUFFER_IS_FULL) {
            return Err(I8042ControllerError::OutputBusy);
        }
        self.data_port.write(data);
        Ok(())
    }

    fn receive_data(&self) -> Option<(Status, u8)> {
        let status = self.read_status();
        status
            .contains(Status::OUTPUT_BUFFER_IS_FULL)
            .then(|| (status, self.data_port.read()))
    }

    fn read_status(&self) -> Status {
        Status::from_bits_retain(self.status_or_command_port.read())
    }
}

/// Timeout in milliseconds for sending commands or receiving data.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17.9/source/drivers/input/serio/libps2.c#L344>
#[repr(u16)]
#[derive(Clone, Copy, Debug)]
enum Timeout {
    /// Short timeout for normal commands (500 ms).
    Short = 500,
    /// Long timeout for the reset command (4000 ms).
    Long = 4000,
}

/// Spins and waits until the timeout occurs or `f` returns `Some(_)`.
//
// TODO: The timeout is relatively large, up to several seconds. Therefore, spinning here is not
// appropriate. The code needs to be refactored to use asynchronous interrupts.
fn spin_wait_until<F, R>(timeout: Timeout, mut f: F) -> Option<R>
where
    F: FnMut() -> Option<R>,
{
    use ostd::arch::{read_tsc, tsc_freq};

    const MSEC_PER_SEC: u64 = 1000;

    if let Some(res) = f() {
        return Some(res);
    }

    let current = read_tsc();
    let distance = tsc_freq() / MSEC_PER_SEC * (timeout as u16 as u64);
    loop {
        if let Some(res) = f() {
            return Some(res);
        }
        if read_tsc().wrapping_sub(current) >= distance {
            return None;
        }
        core::hint::spin_loop();
    }
}

/// Errors that can occur when initializing the i8042 controller.
#[derive(Clone, Copy, Debug)]
pub(super) enum I8042ControllerError {
    IoPortUnavailable,
    ControllerTestFailed,
    SecondPortTestFailed,
    OutputBusy,
    NoInput,
    DeviceResetFailed,
    DeviceUnknown,
    DeviceAllocIrqFailed,
}

/// The commands that can be sent to the PS/2 controller.
///
/// Reference: <https://wiki.osdev.org/I8042_PS/2_Controller#PS/2_Controller_Commands>.
#[repr(u8)]
#[derive(Clone, Copy, Debug)]
enum Command {
    ReadConfiguration = 0x20,
    WriteConfiguration = 0x60,
    DisableSecondPort = 0xA7,
    EnableSecondPort = 0xA8,
    TestSecondPort = 0xA9,
    TestController = 0xAA,
    DisableFirstPort = 0xAD,
    EnableFirstPort = 0xAE,
    WriteToSecondPort = 0xD4,
    CpuReset = 0xFE,
}

bitflags! {
    /// A copy of the PS/2 controller's configuration byte.
    ///
    /// Changes take effect only when the byte is written to the controller.
    ///
    /// Reference: <https://wiki.osdev.org/I8042_PS/2_Controller#PS/2_Controller_Configuration_Byte>.
    #[derive(Clone, Copy)]
    struct Configuration: u8 {
        /// First PS/2 port interrupt (1 = enabled, 0 = disabled)
        const FIRST_PORT_INTERRUPT_ENABLED   = 1 << 0;
        /// Second PS/2 port interrupt (1 = enabled, 0 = disabled, only if 2 PS/2 ports supported)
        const SECOND_PORT_INTERRUPT_ENABLED  = 1 << 1;
        /// System Flag (1 = system passed POST, 0 = your OS shouldn't be running)
        const SYSTEM_POST_PASSED             = 1 << 2;
        /// First PS/2 port clock (1 = disabled, 0 = enabled)
        const FIRST_PORT_CLOCK_DISABLED      = 1 << 4;
        /// Second PS/2 port clock (1 = disabled, 0 = enabled, only if 2 PS/2 ports supported)
        const SECOND_PORT_CLOCK_DISABLED     = 1 << 5;
        /// First PS/2 port translation (1 = enabled, 0 = disabled)
        const FIRST_PORT_TRANSLATION_ENABLED = 1 << 6;

        // Preserve all bits read from the controller when updating either port.
        const _                              = !0;
    }
}

impl Configuration {
    fn translation_mode(&self) -> TranslationMode {
        if self.contains(Self::FIRST_PORT_TRANSLATION_ENABLED) {
            TranslationMode::Hardware
        } else {
            TranslationMode::Software
        }
    }
}

bitflags! {
    /// The status of the i8042 PS/2 controller.
    ///
    /// Reference: <https://wiki.osdev.org/I8042_PS/2_Controller#Status_Register>.
    pub(super) struct Status: u8 {
        /// Output buffer status (0 = empty, 1 = full)
        /// Must be set before attempting to read data from port 0x60.
        const OUTPUT_BUFFER_IS_FULL = 1 << 0;
        /// Input buffer status (0 = empty, 1 = full)
        /// Must be clear before attempting to write data to IO port 0x60 or IO port 0x64.
        const INPUT_BUFFER_IS_FULL  = 1 << 1;
        /// System Flag
        /// Meant to be cleared on reset and set by firmware (via. PS/2 Controller Configuration Byte)
        /// if the system passes self tests (POST).
        const SYSTEM_FLAG           = 1 << 2;
        /// Command or data (0 = data, 1 = command)
        /// Data written to input buffer is data for PS/2 device or command for controller.
        const IS_COMMAND            = 1 << 3;
        /// The output byte came from the second PS/2 port.
        const AUX_DATA              = 1 << 5;
        /// Time-out error (0 = no error, 1 = time-out error)
        const TIME_OUT_ERROR        = 1 << 6;
        /// Parity error (0 = no error, 1 = parity error)
        const PARITY_ERROR          = 1 << 7;
    }
}

static I8042_EXIST: AtomicBool = AtomicBool::new(false);
aster_cmdline::define_flag_param!("i8042.exist", I8042_EXIST);

/// Whether to force the controller self-test during initialization.
///
/// Reference: <https://elixir.bootlin.com/linux/v7.0/source/drivers/input/serio/i8042.c#L84>
static I8042_RESET: AtomicBool = AtomicBool::new(false);
aster_cmdline::define_flag_param!("i8042.reset", I8042_RESET);
