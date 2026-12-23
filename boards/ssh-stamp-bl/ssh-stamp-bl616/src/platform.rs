// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! BL616 implementation of [`PlatformServices`].

use core::cell::RefCell;
use core::future::{Future, ready};
use core::sync::atomic::{AtomicU32, Ordering};

use bl_hal::timer::{ClockSource, Watchdog, wdt_state};
use critical_section::Mutex;
use ssh_stamp::config::SSHStampConfig;
use ssh_stamp::platform::PlatformServices;
use ssh_stamp_hal::{HalError, OtaActions};

use crate::flash;
use crate::uart::UART_SIGNAL;

/// The watchdog, parked until [`reset`] fires it. bl-hal has no software
/// reset; a watchdog in reset mode with the shortest timeout is the safe way
/// to one.
/// The watchdog, kept for [`reset`].
enum Parked {
    /// As the bootloader left it: armed when this image is on trial.
    AsBooted(Watchdog<'static, wdt_state::Unconfigured>),
    Stopped(Watchdog<'static, wdt_state::Stopped>),
}

static WATCHDOG: Mutex<RefCell<Option<Parked>>> = Mutex::new(RefCell::new(None));

/// Park the watchdog for [`reset`]. Call once at boot.
///
/// The watchdog keeps running if the bootloader armed it for an image on
/// trial, so an image that hangs before confirming itself is rolled back.
/// [`disarm_watchdog`] stops it once the image is confirmed.
pub fn init_reset(watchdog: Watchdog<'static, wdt_state::Unconfigured>) {
    critical_section::with(|cs| *WATCHDOG.borrow_ref_mut(cs) = Some(Parked::AsBooted(watchdog)));
}

/// Stop the watchdog the bootloader armed for a trial, if it did.
pub fn disarm_watchdog() {
    critical_section::with(|cs| {
        let mut parked = WATCHDOG.borrow_ref_mut(cs);
        if let Some(Parked::AsBooted(watchdog)) = parked.take() {
            *parked = Some(Parked::Stopped(watchdog.stop()));
        }
    });
}

/// Reset the chip.
pub fn reset() -> ! {
    // One tick of the 1 kHz clock.
    match critical_section::with(|cs| WATCHDOG.borrow_ref_mut(cs).take()) {
        Some(Parked::AsBooted(watchdog)) => {
            let _armed = watchdog.start_reset(ClockSource::Clk1k, 0, 1);
        }
        Some(Parked::Stopped(watchdog)) => {
            let _armed = watchdog.start_reset(ClockSource::Clk1k, 0, 1);
        }
        None => {}
    }
    loop {
        core::hint::spin_loop();
    }
}

/// Zero-sized handle through which the app layer reaches BL616 services.
pub struct Bl616Platform;

impl Bl616Platform {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl Default for Bl616Platform {
    fn default() -> Self {
        Self::new()
    }
}

impl PlatformServices for Bl616Platform {
    type OtaWriter = Bl616OtaWriter;

    async fn save_config(&self, config: &SSHStampConfig) -> Result<(), HalError> {
        flash::CONFIG_STORE.save(config).await
    }

    fn reset(&self) -> ! {
        reset()
    }

    fn ota_writer(&self) -> Self::OtaWriter {
        Bl616OtaWriter::default()
    }

    fn activate_uart(&self) {
        UART_SIGNAL.signal(());
    }

    /// The USB logger is this port's only console and has no raw channel, so
    /// the text goes out as a `log` record with the logger's level prefix.
    fn console_print(&self, text: core::fmt::Arguments<'_>) {
        log::info!("{text}");
    }
}

/// Streams an update into the slot the firmware is not running from, for
/// the bootloader to try on the next boot. See [`flash`] for the details.
#[derive(Default)]
pub struct Bl616OtaWriter {
    /// The end of the furthest write: the image's length once all is in.
    written: AtomicU32,
    /// How far into the slot has been erased.
    erased: AtomicU32,
}

impl OtaActions for Bl616OtaWriter {
    async fn try_validating_current_ota_partition() -> Result<(), HalError> {
        flash::ota_confirm().await?;
        disarm_watchdog();
        Ok(())
    }

    fn get_ota_partition_size() -> impl Future<Output = Result<u32, HalError>> {
        ready(flash::ota_capacity())
    }

    async fn write_ota_data(&self, offset: u32, data: &[u8]) -> Result<(), HalError> {
        flash::ota_write(offset, data, &self.erased).await?;
        // `ota_write` refuses anything past the slot, so this cannot wrap.
        let end = offset + u32::try_from(data.len()).unwrap_or(u32::MAX);
        self.written.fetch_max(end, Ordering::Relaxed);
        Ok(())
    }

    async fn finalize_ota_update(&mut self) -> Result<(), HalError> {
        flash::ota_commit(self.written.load(Ordering::Relaxed)).await
    }

    fn reset_device(&self) -> ! {
        reset()
    }
}
