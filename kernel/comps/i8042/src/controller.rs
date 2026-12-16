// SPDX-License-Identifier: MPL-2.0

//! Provides i8042 PS/2 Controller I/O port access.
//!
//! Reference: <https://wiki.osdev.org/I8042_PS/2_Controller>
//!

use core::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use bitflags::bitflags;
use ostd::{
    arch::{device::io_port::ReadWriteAccess, kernel::ACPI_INFO},
    io::IoPort,
    sync::{LocalIrqDisabled, SpinLock},
};
use spin::Once;

/// The `I8042Controller` singleton.
pub(super) static I8042_CONTROLLER: Once<SpinLock<I8042Controller, LocalIrqDisabled>> = Once::new();

pub(super) fn init() -> Result<(), I8042ControllerError> {
    const SELF_TEST_OK: u8 = 0x55;
    const PORT_TEST_OK: u8 = 0x00;

    let mut controller = I8042Controller::new()?;

    // The steps to initialize the i8042 controller are from:
    // <https://wiki.osdev.org/I8042_PS/2_Controller#Initialising_the_PS/2_Controller>.

    // Disable devices so that they won't send data at the wrong time and mess up initialization.
    controller.wait_and_send_command(Command::DisableFirstPort)?;
    controller.wait_and_send_command(Command::DisableSecondPort)?;

    // Flush the output buffer by reading from the data port and discarding the data.
    controller.flush_output_buffer();

    // Get the controller configuration byte.
    let mut config = controller.read_configuration()?;
    let translation_mode = if config.contains(Configuration::FIRST_PORT_TRANSLATION_ENABLED) {
        super::keyboard::TranslationMode::Hardware
    } else {
        // Some controllers do not support translation. Therefore, we will not attempt to enable
        // translation if it is not initially enabled.
        super::keyboard::TranslationMode::Software
    };

    // Set the controller configuration byte.
    config.remove(
        Configuration::FIRST_PORT_INTERRUPT_ENABLED
            | Configuration::FIRST_PORT_TRANSLATION_ENABLED
            | Configuration::SECOND_PORT_INTERRUPT_ENABLED,
    );
    controller.write_configuration(config)?;

    if I8042_RESET.load(Ordering::Relaxed) {
        // Perform controller self-test.
        controller.wait_and_send_command(Command::TestController)?;
        let result = controller.wait_and_recv_data()?;
        if result != SELF_TEST_OK {
            // Any value other than `SELF_TEST_OK` indicates a self-test fail.
            return Err(I8042ControllerError::ControllerTestFailed);
        }
        // The self-test may reset the controller. Restore the original configuration.
        controller.write_configuration(config)?;
        // The ports may have been enabled if the controller was reset. Flush the output buffer.
        controller.flush_output_buffer();
    }

    // Determine if there are two channels.
    controller.wait_and_send_command(Command::EnableSecondPort)?;
    let has_second_port = config.contains(Configuration::SECOND_PORT_CLOCK_DISABLED)
        && !controller
            .read_configuration()?
            .contains(Configuration::SECOND_PORT_CLOCK_DISABLED);
    controller.wait_and_send_command(Command::DisableSecondPort)?;
    // Flush the output buffer again since we may have enabled the second port.
    controller.flush_output_buffer();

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
        controller.wait_and_send_command(Command::TestSecondPort)?;
        let result = controller.wait_and_recv_data()?;
        if result != PORT_TEST_OK {
            return Err(I8042ControllerError::SecondPortTestFailed);
        }
    }

    controller.translation_mode = translation_mode;
    controller.has_second_port = has_second_port;
    I8042_CONTROLLER.call_once(|| SpinLock::new(controller));

    Ok(())
}

/// Probes the devices behind the PS/2 ports.
///
/// Devices may take seconds to reply. So this runs in a work item rather than on the boot path.
pub(super) fn probe_devices() {
    let Some(controller) = I8042_CONTROLLER.get() else {
        return;
    };
    let (translation_mode, has_second_port) = {
        let controller = controller.lock();
        (controller.translation_mode, controller.has_second_port)
    };

    if let Err(err) = super::keyboard::init(controller, translation_mode) {
        ostd::warn!("i8042 keyboard initialization failed: {:?}", err);
        if let Err(err) = controller.lock().disable_first_port() {
            ostd::warn!("i8042 failed to disable the first port: {:?}", err);
        }
    }

    if has_second_port && let Err(err) = super::mouse::init(controller) {
        ostd::warn!("i8042 mouse initialization failed: {:?}", err);
        if let Err(err) = controller.lock().disable_second_port() {
            ostd::warn!("i8042 failed to disable the second port: {:?}", err);
        }
    }
}

/// An I8042 PS/2 Controller.
pub(super) struct I8042Controller {
    data_port: IoPort<u8, ReadWriteAccess>,
    status_or_command_port: IoPort<u8, ReadWriteAccess>,
    /// The last configuration written. It cannot be read back once a port is enabled, because
    /// the controller's reply could not be told apart from the devices' data.
    config: Configuration,
    translation_mode: super::keyboard::TranslationMode,
    has_second_port: bool,
}

impl I8042Controller {
    fn new() -> Result<Self, I8042ControllerError> {
        const DATA_PORT_ADDR: u16 = 0x60;
        const STATUS_OR_COMMAND_PORT_ADDR: u16 = 0x64;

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
                return Err(I8042ControllerError::NotPresent);
            } else {
                ostd::info!(
                    "ACPI says i8042 controller is absent; \
                    however, it is overridden by 'i8042.exist' in cmdline"
                );
            }
        } else {
            ostd::info!("ACPI says i8042 controller is present");
        }

        let controller = Self {
            data_port: IoPort::acquire(DATA_PORT_ADDR).unwrap(),
            status_or_command_port: IoPort::acquire(STATUS_OR_COMMAND_PORT_ADDR).unwrap(),
            config: Configuration::empty(),
            translation_mode: super::keyboard::TranslationMode::Hardware,
            has_second_port: false,
        };
        Ok(controller)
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

    fn read_configuration(&mut self) -> Result<Configuration, I8042ControllerError> {
        self.wait_and_send_command(Command::ReadConfiguration)?;
        self.wait_and_recv_data()
            .map(Configuration::from_bits_retain)
    }

    fn write_configuration(&mut self, config: Configuration) -> Result<(), I8042ControllerError> {
        self.wait_and_send_command(Command::WriteConfiguration)?;
        self.wait_and_send_data(config.bits())?;
        self.config = config;
        Ok(())
    }

    /// Enables the first port and its interrupt.
    pub(super) fn enable_first_port(
        &mut self,
        translation: bool,
    ) -> Result<(), I8042ControllerError> {
        let mut config = self.config;
        config.remove(Configuration::FIRST_PORT_CLOCK_DISABLED);
        config.insert(Configuration::FIRST_PORT_INTERRUPT_ENABLED);
        config.set(Configuration::FIRST_PORT_TRANSLATION_ENABLED, translation);
        self.write_configuration(config)
    }

    fn disable_first_port(&mut self) -> Result<(), I8042ControllerError> {
        let mut config = self.config;
        config.insert(Configuration::FIRST_PORT_CLOCK_DISABLED);
        config.remove(
            Configuration::FIRST_PORT_INTERRUPT_ENABLED
                | Configuration::FIRST_PORT_TRANSLATION_ENABLED,
        );
        self.write_configuration(config)
    }

    /// Enables the second port and its interrupt.
    pub(super) fn enable_second_port(&mut self) -> Result<(), I8042ControllerError> {
        let mut config = self.config;
        config.remove(Configuration::SECOND_PORT_CLOCK_DISABLED);
        config.insert(Configuration::SECOND_PORT_INTERRUPT_ENABLED);
        self.write_configuration(config)
    }

    fn disable_second_port(&mut self) -> Result<(), I8042ControllerError> {
        let mut config = self.config;
        config.insert(Configuration::SECOND_PORT_CLOCK_DISABLED);
        config.remove(Configuration::SECOND_PORT_INTERRUPT_ENABLED);
        self.write_configuration(config)
    }

    fn wait_and_send_command(&mut self, command: Command) -> Result<(), I8042ControllerError> {
        spin_wait_until(Timeout::Short, || self.send_command(command).ok())
            .ok_or(I8042ControllerError::OutputBusy)
    }

    fn send_command(&mut self, command: Command) -> Result<(), I8042ControllerError> {
        if !self.read_status().contains(Status::INPUT_BUFFER_IS_FULL) {
            self.write_command(command as u8);
            Ok(())
        } else {
            Err(I8042ControllerError::OutputBusy)
        }
    }

    fn read_status(&self) -> Status {
        Status::from_bits_retain(self.status_or_command_port.read())
    }

    fn write_command(&mut self, command: u8) {
        self.status_or_command_port.write(command);
    }

    pub(super) fn wait_and_send_data(&mut self, data: u8) -> Result<(), I8042ControllerError> {
        spin_wait_until(Timeout::Short, || self.send_data(data).ok())
            .ok_or(I8042ControllerError::OutputBusy)
    }

    pub(super) fn write_to_second_port(&mut self, data: u8) -> Result<(), I8042ControllerError> {
        self.wait_and_send_command(Command::WriteToSecondPort)?;
        self.wait_and_send_data(data)
    }

    pub(super) fn send_data(&mut self, data: u8) -> Result<(), I8042ControllerError> {
        if !self.read_status().contains(Status::INPUT_BUFFER_IS_FULL) {
            self.write_data(data);
            Ok(())
        } else {
            Err(I8042ControllerError::OutputBusy)
        }
    }

    fn write_data(&mut self, data: u8) {
        self.data_port.write(data);
    }

    fn wait_and_recv_data(&mut self) -> Result<u8, I8042ControllerError> {
        spin_wait_until(Timeout::Short, || self.receive_data()).ok_or(I8042ControllerError::NoInput)
    }

    pub(super) fn receive_data(&mut self) -> Option<u8> {
        if self.read_status().contains(Status::OUTPUT_BUFFER_IS_FULL) {
            Some(self.read_data())
        } else {
            None
        }
    }

    fn read_data(&self) -> u8 {
        self.data_port.read()
    }

    fn flush_output_buffer(&mut self) {
        while self.receive_data().is_some() {}
    }

    pub(super) fn reset_cpu(&mut self) {
        if !self.read_status().contains(Status::INPUT_BUFFER_IS_FULL) {
            self.write_command(Command::CpuReset as u8);
        }
    }
}

/// Timeout in milliseconds for sending commands or receiving data.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17.9/source/drivers/input/serio/libps2.c#L344>
#[repr(u16)]
#[derive(Clone, Copy, Debug)]
pub(super) enum Timeout {
    /// Short timeout for normal commands (500 ms).
    Short = 500,
    /// Long timeout for the reset command (4000 ms).
    Long = 4000,
}

impl Timeout {
    pub(super) fn as_duration(self) -> Duration {
        Duration::from_millis(self as u16 as u64)
    }
}

/// Spins and waits until the timeout occurs or `f` returns `Some(_)`.
///
/// This only waits for the controller itself, which Linux also polls. Devices behind the ports
/// may reply slowly, so their replies are received by interrupt handlers.
//
// Reference: <https://elixir.bootlin.com/linux/v7.0/source/drivers/input/serio/i8042.c#L230>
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
    NotPresent,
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
    WriteToSecondPort = 0xD4,
    CpuReset = 0xFE,
}

bitflags! {
    /// The configuration of the PS/2 controller.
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
    }
}

bitflags! {
    /// The status of the i8042 PS/2 controller.
    ///
    /// Reference: <https://wiki.osdev.org/I8042_PS/2_Controller#Status_Register>.
    struct Status: u8 {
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
