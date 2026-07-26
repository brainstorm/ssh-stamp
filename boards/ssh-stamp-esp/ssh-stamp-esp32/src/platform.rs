// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! ESP32 implementation of [`PlatformServices`].
//!
//! Wires the app layer's persistence, reset, OTA, and UART-activation hooks
//! through to ESP-specific helpers (`flash::*`, `esp_hal::system`, the
//! `UART_SIGNAL`).

use ssh_stamp::config::SSHStampConfig;
use ssh_stamp::platform::PlatformServices;
use ssh_stamp::store;
use ssh_stamp_hal::{FlashError, HalError};

use crate::EspOtaWriter;
use crate::flash;
use crate::uart::UART_SIGNAL;

/// Handle through which the app layer reaches ESP-only services.
///
/// Construct once on the embassy executor and pass `&EspPlatform` to
/// [`ssh_stamp::app::run_app`] / [`ssh_stamp::app::prepare_ap_config`].
pub struct EspPlatform {
    #[cfg(feature = "can")]
    can: &'static crate::can::BufferedCan,
    #[cfg(feature = "i2c")]
    i2c: &'static crate::i2c::BufferedI2c,
}

impl EspPlatform {
    #[must_use]
    pub fn new(
        #[cfg(feature = "can")] can: &'static crate::can::BufferedCan,
        #[cfg(feature = "i2c")] i2c: &'static crate::i2c::BufferedI2c,
    ) -> Self {
        Self {
            #[cfg(feature = "can")]
            can,
            #[cfg(feature = "i2c")]
            i2c,
        }
    }
}

#[cfg(not(any(feature = "can", feature = "i2c")))]
impl Default for EspPlatform {
    fn default() -> Self {
        Self::new()
    }
}

impl PlatformServices for EspPlatform {
    type OtaWriter = EspOtaWriter;

    #[cfg(feature = "can")]
    type Can = crate::can::BufferedCan;

    #[cfg(feature = "can")]
    fn can(&self) -> &'static Self::Can {
        self.can
    }

    #[cfg(feature = "i2c")]
    type I2c = crate::i2c::BufferedI2c;

    #[cfg(feature = "i2c")]
    fn i2c(&self) -> &'static Self::I2c {
        self.i2c
    }

    async fn save_config(&self, config: &SSHStampConfig) -> Result<(), HalError> {
        let Some(flash_guard) = flash::get_flash_n_buffer() else {
            return Err(HalError::Flash(FlashError::InternalError));
        };
        let mut fb = flash_guard.lock().await;
        let (mut flash, buf) = fb
            .config_flash()
            .map_err(|_| HalError::Flash(FlashError::InternalError))?;
        store::save(&mut flash, buf, config).map_err(|_| HalError::Flash(FlashError::Write))
    }

    fn reset(&self) -> ! {
        esp_hal::system::software_reset()
    }

    fn ota_writer(&self) -> Self::OtaWriter {
        EspOtaWriter::new()
    }

    fn activate_uart(&self) {
        UART_SIGNAL.signal(1);
    }

    fn console_print(&self, text: core::fmt::Arguments<'_>) {
        esp_println::println!("{text}");
    }
}
