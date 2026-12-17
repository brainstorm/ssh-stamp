// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! BL616 implementation of [`PlatformServices`].

use core::cell::RefCell;
use core::future::{Future, ready};

use bl_hal::timer::{ClockSource, Watchdog, wdt_state};
use critical_section::Mutex;
use ssh_stamp::config::SSHStampConfig;
use ssh_stamp::platform::PlatformServices;
use ssh_stamp_hal::{FlashError, HalError, OtaActions};

use crate::flash;
use crate::uart::UART_SIGNAL;

/// The watchdog, parked until [`reset`] fires it. bl-hal has no software
/// reset; a watchdog in reset mode with the shortest timeout is the safe way
/// to one.
static WATCHDOG: Mutex<RefCell<Option<Watchdog<'static, wdt_state::Stopped>>>> =
    Mutex::new(RefCell::new(None));

/// Park the watchdog for [`reset`]. Call once at boot.
pub fn init_reset(watchdog: Watchdog<'static, wdt_state::Unconfigured>) {
    let stopped = watchdog.stop();
    critical_section::with(|cs| *WATCHDOG.borrow_ref_mut(cs) = Some(stopped));
}

/// Reset the chip.
pub fn reset() -> ! {
    if let Some(watchdog) = critical_section::with(|cs| WATCHDOG.borrow_ref_mut(cs).take()) {
        // One tick of the 1 kHz clock.
        let _armed = watchdog.start_reset(ClockSource::Clk1k, 0, 1);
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
        flash::save(config).await
    }

    fn reset(&self) -> ! {
        reset()
    }

    fn ota_writer(&self) -> Self::OtaWriter {
        Bl616OtaWriter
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

/// OTA is not implemented on this port; every operation refuses up front.
///
/// The firmware boots straight from the boot ROM with no second-stage
/// bootloader, so nothing would ever boot a second image. Staging one anyway
/// would only risk the board; reflash over USB instead.
pub struct Bl616OtaWriter;

impl OtaActions for Bl616OtaWriter {
    fn try_validating_current_ota_partition() -> impl Future<Output = Result<(), HalError>> {
        ready(Err(HalError::Flash(FlashError::InternalError)))
    }

    fn get_ota_partition_size() -> impl Future<Output = Result<u32, HalError>> {
        ready(Err(HalError::Flash(FlashError::InternalError)))
    }

    fn write_ota_data(
        &self,
        _offset: u32,
        _data: &[u8],
    ) -> impl Future<Output = Result<(), HalError>> {
        ready(Err(HalError::Flash(FlashError::InternalError)))
    }

    fn finalize_ota_update(&mut self) -> impl Future<Output = Result<(), HalError>> {
        ready(Err(HalError::Flash(FlashError::InternalError)))
    }

    fn reset_device(&self) -> ! {
        reset()
    }
}
