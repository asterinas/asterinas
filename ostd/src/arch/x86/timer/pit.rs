// SPDX-License-Identifier: MPL-2.0

#![expect(dead_code)]

//! The Programmable Interval Timer (PIT) chip (Intel 8253/8254) basically consists of an oscillator,
//! a prescaler and 3 independent frequency dividers. Each frequency divider has an output, which is
//! used to allow the timer to control external circuitry (for example, IRQ 0).
//!
//! Reference: <https://wiki.osdev.org/Programmable_Interval_Timer>
//!

use crate::{
    arch::{
        self,
        device::io_port::{ReadWriteAccess, WriteOnlyAccess},
        irq::{IRQ_CHIP, MappedIrqLine},
    },
    info,
    io::{IoPort, sensitive_io_port},
    irq::IrqLine,
    timer::TIMER_FREQ,
    warn,
};

/// PIT Operating Mode.
///
/// Usually, only the rate generator, which is used to determine the base frequency of other timers
/// (e.g. APIC Timer), and the Square wave generator, which is used to generate interrupts directly, are used.
///
/// Note that if IOAPIC is used to manage interrupts and square wave mode is enabled, the frequency at which
/// clock interrupts are generated is `Frequency/2`.
#[repr(u8)]
pub(in crate::arch) enum OperatingMode {
    /// Triggers an interrupt (only on channel 0) when the counter is terminated (1 -> 0).
    /// The data port needs to be reset before the next interrupt.
    /// ```text,ignore
    ///            software reload counter
    ///                      ⬇
    ///               +------+             +----
    ///               |      |             |
    /// --------------+      +-------------+
    /// ⬆             ⬆                    ⬆
    /// init()   counter 1 -> 0         counter 1 -> 0
    /// ```
    InterruptOnTerminalCount = 0b000,
    /// This mode is similar to `InterruptOnTerminalCount` mode, however counting doesn't start until
    /// a rising edge of the gate input is detected. For this reason it is not usable for PIT channels
    /// 0 or 1(where the gate input can't be changed).
    OneShotHardwareRetriggerable = 0b001,
    /// Rate generator, which produces a pulse at a fixed frequency.
    /// ```text,ignore
    /// init()   counter 2 -> 1    counter 2 -> 1
    /// ⬇             ⬇                ⬇
    /// --------------+  +-------------+
    ///               |  |             |
    ///               +--+             +--
    ///                  ⬆
    ///     counter 1 -> 0, auto reload counter
    /// ```
    RateGenerator = 0b010,
    /// In this mode, the current count is **decremented twice** on each falling edge of the input signal.
    /// The output will change state and then set to reload value.
    /// ```text,ignore
    /// init()  auto reload counter
    /// ⬇             ⬇
    /// --------------+              +--------------
    ///               |              |
    ///               +--------------+
    ///                              ⬆
    ///                       auto reload counter
    /// ```
    SquareWaveGenerator = 0b011,
    /// Similar to a Rate generator, but requires a software reset to start counting.
    /// ```text,ignore
    /// init()   counter: 1  software reload counter
    /// ⬇             ⬇              ⬇
    /// --------------+ +---------------------------+ +--
    ///               | |                           | |
    ///               +-+                           +-+
    ///                 ⬆
    ///              counter: 0
    /// ```
    SoftwareTriggeredStrobe = 0b100,
    /// This mode is similar to `SoftwareTriggeredStrobe` mode, except that it waits for the rising
    /// edge of the gate input to trigger (or re-trigger) the delay period (like `OneShotHardwareRetriggerable`
    /// mode).
    HardwareTriggeredStrobe = 0b101,
    // 0b110 -> Rate Generator
    // 0b111 -> Square Wave Generator
}

/// This bits tell the PIT what access mode is used for the selected channel.
#[repr(u8)]
enum AccessMode {
    /// When this command is sent, the current count is copied into latch register which can be read
    /// through the data port corresponding to the selected channel (I/O ports 0x40 to 0x42).
    LatchCountValueCommand = 0b00,
    /// Only the lowest 8 bits of the count value are used in this mode.
    LowByteOnly = 0b01,
    /// Only the highest 8 bits of the count value are used in this mode.
    HighByteOnly = 0b10,
    /// 16 bits are used in this mode. User should sent the lowest 8 bits followed by the highest 8 bits
    /// to the same data port.
    LowAndHighByte = 0b11,
}

/// Used to select the configured channel in the `MODE_COMMAND_PORT` of the PIT.
#[repr(u8)]
enum Channel {
    /// Channel 0. For more details, check `CHANNEL0_PORT` static variable
    Channel0 = 0b00,
    /// Channel 1. For more details, check `CHANNEL1_PORT` static variable
    Channel1 = 0b01,
    /// Channel 2. For more details, check `CHANNEL2_PORT` static variable
    Channel2 = 0b10,
    /// The read back command is a special command sent to the mode/command register.
    /// The register uses the following format if set to read back command:
    /// ```text
    /// Bits         Usage
    /// 7 and 6      Must be set for the read back command
    /// 5            Latch count flag (0 = latch count, 1 = don't latch count)
    /// 4            Latch status flag (0 = latch status, 1 = don't latch status)
    /// 3            Read back timer channel 2 (1 = yes, 0 = no)
    /// 2            Read back timer channel 1 (1 = yes, 0 = no)
    /// 1            Read back timer channel 0 (1 = yes, 0 = no)
    /// 0            Reserved
    /// ```
    /// Bits 1 to 3 of the read back command select which PIT channels are affected,
    /// and allow multiple channels to be selected at the same time.
    ///
    /// If bit 5 is clear, then any/all PIT channels selected with bits 1 to 3 will
    /// have their current count copied into their latch register.
    ///
    /// If bit 4 is clear, then for any/all PIT channels selected with bits 1 to 3,
    /// the next read of the corresponding data port will return a status byte.
    ///
    /// Ref: <https://wiki.osdev.org/Programmable_Interval_Timer#Read_Back_Command>.
    ReadBackCommand = 0b11,
}

sensitive_io_port! {
    unsafe {
        /// The output from PIT channel 0 is connected to the PIC chip and generate "IRQ 0".
        /// If connected to PIC, the IRQ0 will generate by the **rising edge** of the output voltage.
        static CHANNEL0_PORT: IoPort<u8, ReadWriteAccess> = IoPort::new(0x40);

        /// The output from PIT channel 1 was once used for refreshing the DRAM or RAM so that
        /// the capacitors don't forget their state.
        ///
        /// On later machines, the DRAM refresh is done with dedicated hardware and this channel
        /// is no longer used.
        static CHANNEL1_PORT: IoPort<u8, WriteOnlyAccess> = IoPort::new(0x41);

        /// The output from PIT channel 2 is connected to the PC speaker, so the frequency of the
        /// output determines the frequency of the sound produced by the speaker. For more information,
        /// check <https://wiki.osdev.org/PC_Speaker>.
        static CHANNEL2_PORT: IoPort<u8, WriteOnlyAccess> = IoPort::new(0x42);

        /// PIT command port.
        /// ```text
        /// Bits         Usage
        /// 6 and 7      channel
        /// 4 and 5      Access mode
        /// 1 to 3       Operating mode
        /// 0            BCD/Binary mode: 0 = 16-bit binary, 1 = four-digit BCD
        /// ```
        static MODE_COMMAND_PORT: IoPort<u8, WriteOnlyAccess> = IoPort::new(0x43);
    }
}

const TIMER_RATE: u32 = 1193182;
const TIMER_INTERRUPT: u8 = 0; // ISA interrupt.

pub(in crate::arch) fn init(operating_mode: OperatingMode) {
    // Set PIT mode
    // Bit 0 is BCD/binary mode, which is always set to binary mode(value: 0)
    MODE_COMMAND_PORT.write(
        ((operating_mode as u8) << 1)
            | ((AccessMode::LowAndHighByte as u8) << 4)
            | ((Channel::Channel0 as u8) << 6),
    );

    // Set timer frequency
    const CYCLE: u32 = TIMER_RATE / TIMER_FREQ as u32;
    CHANNEL0_PORT.write((CYCLE & 0xFF) as _);
    CHANNEL0_PORT.write((CYCLE >> 8) as _);
}

/// Enables the interrupt line that is connected to the PIT.
pub(in crate::arch) fn enable_interrupt(irq_line: IrqLine) -> MappedIrqLine {
    IRQ_CHIP
        .get()
        .unwrap()
        .map_isa_pin_to(irq_line, TIMER_INTERRUPT)
        .unwrap()
}

/// Determines the TSC frequency with the help of the Programmable Interval Timer (PIT).
///
/// Only called on the BSP during early boot, before the APIC timer uses channel 0.
pub(in crate::arch) fn determine_tsc_freq() -> u64 {
    let samples = tsc_freq_samples(sample_tsc_freq);
    let tsc_freq = select_tsc_freq(samples).expect("PIT could not calibrate the TSC frequency");
    info!("TSC frequency source: PIT channel 0");
    tsc_freq
}

const MAX_SAMPLE_ATTEMPTS: usize = 5;

#[derive(Debug, PartialEq, Eq)]
enum SampleError {
    Expired,
    Unusable,
}

fn tsc_freq_samples(
    mut sample: impl FnMut() -> Result<u64, SampleError>,
) -> impl Iterator<Item = u64> {
    let mut warned = false;
    (0..MAX_SAMPLE_ATTEMPTS).filter_map(move |_| {
        let mut previous_window_expired = false;
        loop {
            match sample() {
                Ok(tsc_freq) => return Some(tsc_freq),
                // A descheduled vCPU can miss an entire window. Expirations alone
                // do not consume attempts, so persistent expiry can delay boot indefinitely.
                Err(SampleError::Expired) => {
                    if previous_window_expired && !warned {
                        warn!(
                            "PIT windows repeatedly expired without a usable TSC sample, retrying"
                        );
                        warned = true;
                    }
                    previous_window_expired = true;
                }
                Err(SampleError::Unusable) => return None,
            }
        }
    })
}

fn select_tsc_freq(mut tsc_freq_samples: impl Iterator<Item = u64>) -> Option<u64> {
    // Consecutive estimates should differ by at most one percent.
    const MAX_RELATIVE_SPREAD_DIVISOR: u64 = 100;

    let first_tsc_freq = tsc_freq_samples.next()?;
    let Some(second_tsc_freq) = tsc_freq_samples.next() else {
        warn!("TSC calibration using a single usable PIT sample");
        return Some(first_tsc_freq);
    };
    let mut previous_tsc_freq = first_tsc_freq;
    for tsc_freq in core::iter::once(second_tsc_freq).chain(tsc_freq_samples) {
        let min_tsc_freq = previous_tsc_freq.min(tsc_freq);
        let tsc_freq_diff = previous_tsc_freq.abs_diff(tsc_freq);
        if tsc_freq_diff <= min_tsc_freq / MAX_RELATIVE_SPREAD_DIVISOR {
            return Some(min_tsc_freq + tsc_freq_diff / 2);
        }
        previous_tsc_freq = tsc_freq;
    }
    None
}

const RELOAD_COUNT: u16 = u16::MAX;
const COUNTER_CONFIG: u8 = ((AccessMode::LowAndHighByte as u8) << 4)
    | ((OperatingMode::InterruptOnTerminalCount as u8) << 1);

fn sample_tsc_freq() -> Result<u64, SampleError> {
    const MAX_POLL_ITERATIONS: usize = 2_000_000;

    // Channel 0 is available even on machines without a PC speaker port.
    // No handler is connected at this point. APIC calibration reprograms the PIT.
    MODE_COMMAND_PORT.write(((Channel::Channel0 as u8) << 6) | COUNTER_CONFIG);
    let [low, high] = RELOAD_COUNT.to_le_bytes();
    CHANNEL0_PORT.write(low);
    CHANNEL0_PORT.write(high);

    measure_tsc_freq(core::iter::repeat_with(latch_count).take(MAX_POLL_ITERATIONS))
}

fn measure_tsc_freq(
    latches: impl Iterator<Item = (u8, u16, u64, u64)>,
) -> Result<u64, SampleError> {
    // Prefer 25 ms. Keep a shorter measurement only for use on expiry.
    const TARGET_PIT_TICKS: u16 = (TIMER_RATE / 40) as u16;
    const MAX_RELATIVE_UNCERTAINTY_DIVISOR: u128 = 100;
    const OUTPUT_HIGH: u8 = 1 << 7;
    const NULL_COUNT: u8 = 1 << 6;
    const STATUS_CONFIG_MASK: u8 = 0b0011_1111;

    let mut first_sample = None;
    let mut narrower_start = None;
    let mut fallback = None;
    for (status, pit_current_count, tsc_before, tsc_after) in latches {
        // Verify the mode and access bits so an invalid port read cannot look like an expiration.
        if status & STATUS_CONFIG_MASK != COUNTER_CONFIG {
            return Err(SampleError::Unusable);
        }
        if status & NULL_COUNT != 0 {
            continue;
        }
        // In mode 0, OUT stays high once the counter expires, including after wrap.
        if status & OUTPUT_HIGH != 0 {
            let (delta, ticks) = fallback.ok_or(SampleError::Expired)?;
            return frequency_from_delta(delta, ticks);
        }
        if pit_current_count == RELOAD_COUNT {
            continue;
        }
        let current = (pit_current_count, tsc_before, tsc_after);
        let first = *first_sample.get_or_insert(current);
        // Try the longest interval first. A wide first latch must not
        // prevent two later, narrower latches from forming a usable sample.
        for (pit_first_count, tsc_first_before, tsc_first_after) in
            core::iter::once(first).chain(narrower_start)
        {
            let pit_ticks = pit_first_count
                .checked_sub(pit_current_count)
                .ok_or(SampleError::Unusable)?;
            if pit_ticks <= 1 {
                continue;
            }

            // The inner timestamps bound the cycle interval from below, and the
            // outer ones bound it from above. A stall at either latch widens it.
            let min_tsc_delta = tsc_before
                .checked_sub(tsc_first_after)
                .ok_or(SampleError::Unusable)?;
            let max_tsc_delta = tsc_after
                .checked_sub(tsc_first_before)
                .ok_or(SampleError::Unusable)?;
            let uncertainty = max_tsc_delta
                .checked_sub(min_tsc_delta)
                .ok_or(SampleError::Unusable)?;
            // The elapsed PIT time lies between ticks - 1 and ticks + 1.
            // Cross multiply the frequency bounds to require an upper/lower
            // ratio of at most 1.01 without rounding or dividing on every poll.
            let ticks = u128::from(pit_ticks);
            let lower = u128::from(min_tsc_delta) * (ticks - 1);
            let upper = u128::from(max_tsc_delta) * (ticks + 1);
            if lower == 0 || (upper - lower) * MAX_RELATIVE_UNCERTAINTY_DIVISOR > lower {
                continue;
            }
            let tsc_delta = min_tsc_delta + uncertainty / 2;
            if pit_ticks >= TARGET_PIT_TICKS {
                return frequency_from_delta(tsc_delta, pit_ticks);
            }
            fallback = Some((tsc_delta, pit_ticks));
            break;
        }

        let (_, before, after) = narrower_start.unwrap_or(first);
        if tsc_after.saturating_sub(tsc_before) < after.saturating_sub(before) {
            narrower_start = Some(current);
        }
    }
    Err(SampleError::Unusable)
}

fn frequency_from_delta(tsc_delta: u64, pit_ticks: u16) -> Result<u64, SampleError> {
    let tsc_freq = u128::from(tsc_delta) * u128::from(TIMER_RATE) / u128::from(pit_ticks);
    u64::try_from(tsc_freq)
        .ok()
        .filter(|tsc_freq| *tsc_freq != 0)
        .ok_or(SampleError::Unusable)
}

fn latch_count() -> (u8, u16, u64, u64) {
    const READ_BACK_CHANNEL0: u8 = 1 << 1;

    let tsc_before = read_ordered_tsc();
    MODE_COMMAND_PORT.write(((Channel::ReadBackCommand as u8) << 6) | READ_BACK_CHANNEL0);
    let tsc_after = read_ordered_tsc();
    let status = CHANNEL0_PORT.read();
    let low = CHANNEL0_PORT.read();
    let high = CHANNEL0_PORT.read();
    (
        status,
        u16::from_le_bytes([low, high]),
        tsc_before,
        tsc_after,
    )
}

fn read_ordered_tsc() -> u64 {
    use core::arch::x86_64;

    // Serialize the reads on both sides of I/O. This is only used during calibration.
    core::hint::black_box(x86_64::__cpuid(0));
    let tsc_count = arch::read_tsc();
    core::hint::black_box(x86_64::__cpuid(0));
    tsc_count
}

#[cfg(ktest)]
mod tests {
    use super::{SampleError, measure_tsc_freq, select_tsc_freq, tsc_freq_samples};
    use crate::prelude::*;

    const START: (u8, u16, u64, u64) = (0x30, 60_000, 0, 0);
    const EXPIRED: (u8, u16, u64, u64) = (0xb0, 0, 0, 0);

    #[ktest]
    fn pit_frequency_recovers_after_expired_windows() {
        let mut windows = core::iter::repeat_with(|| measure_tsc_freq([EXPIRED].into_iter()))
            .take(64)
            .chain([Ok(3_000_000_000), Ok(3_000_004_000)]);
        let samples = tsc_freq_samples(|| windows.next().unwrap());
        assert_eq!(select_tsc_freq(samples), Some(3_000_002_000));
    }

    #[ktest]
    fn pit_frequency_recovers_after_wide_first_latch() {
        let wide = (0x30, 60_000, 0, 3_000_000);
        let start = (0x30, 58_000, 5_000_000, 5_000_100);
        let end = (0x30, 48_000, 30_000_000, 30_000_100);
        assert_eq!(
            measure_tsc_freq([wide, start, end, EXPIRED].into_iter()),
            Ok(u64::from(super::TIMER_RATE) * 2500)
        );
    }

    #[ktest]
    fn pit_frequency_prefers_full_interval() {
        let short = (0x30, 59_000, 2_500_000, 2_500_000);
        let full = (0x30, 30_000, 75_030_000, 75_030_000);
        let late = (0x30, 58_000, 5_000_000, 6_000_000);
        assert_eq!(
            measure_tsc_freq([START, short, full].into_iter()),
            Ok(u64::from(super::TIMER_RATE) * 2501)
        );
        assert_eq!(
            measure_tsc_freq([START, short, late, EXPIRED].into_iter()),
            Ok(u64::from(super::TIMER_RATE) * 2500)
        );
    }

    #[ktest]
    fn pit_frequency_bounds_combined_uncertainty() {
        // Even perfect TSC reads need 201 ticks for (ticks + 1)/(ticks - 1) <= 1.01.
        let short = (0x30, 59_800, 500_000, 500_000);
        let exact = (0x30, 59_799, 502_500, 502_500);
        let wide = (0x30, 59_799, 502_500, 502_501);
        for invalid in [short, wide] {
            assert_eq!(
                measure_tsc_freq([START, invalid, EXPIRED].into_iter()),
                Err(SampleError::Expired)
            );
        }
        assert_eq!(
            measure_tsc_freq([START, exact, EXPIRED].into_iter()),
            Ok(u64::from(super::TIMER_RATE) * 2500)
        );
    }

    #[ktest]
    fn pit_frequency_bounds_unusable_attempts() {
        let mut attempts = 0;
        let samples = tsc_freq_samples(|| {
            attempts += 1;
            assert!(attempts <= super::MAX_SAMPLE_ATTEMPTS);
            measure_tsc_freq([(0xff, 0, 0, 0)].into_iter())
        });
        assert_eq!(select_tsc_freq(samples), None);
        assert_eq!(attempts, super::MAX_SAMPLE_ATTEMPTS);
        assert_eq!(
            measure_tsc_freq([START; 3].into_iter()),
            Err(SampleError::Unusable)
        );
    }

    #[ktest]
    fn pit_frequency_with_one_usable_sample() {
        let attempts = [None, Some(3_000_000_000), None, None, None];
        assert_eq!(
            select_tsc_freq(attempts.into_iter().flatten()),
            Some(3_000_000_000)
        );
    }

    #[ktest]
    fn pit_frequency_requires_agreement_between_usable_samples() {
        assert_eq!(
            select_tsc_freq([3_000_000_000, 4_000_000_000].into_iter()),
            None
        );
        assert_eq!(
            select_tsc_freq([4_000_000_000, 3_000_000_000, 3_000_004_000].into_iter()),
            Some(3_000_002_000)
        );
    }
}
