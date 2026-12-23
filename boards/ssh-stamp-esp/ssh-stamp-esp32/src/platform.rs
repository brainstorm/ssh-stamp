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
use ssh_stamp_hal::HalError;

use crate::EspOtaWriter;
use crate::flash::CONFIG_STORE;
use crate::uart::UART_SIGNAL;

/// Handle through which the app layer reaches ESP-only services.
///
/// Construct once on the embassy executor and pass `&EspPlatform` to
/// [`ssh_stamp::app::run_app`] / [`ssh_stamp::app::prepare_ap_config`].
pub struct EspPlatform {
    #[cfg(feature = "can")]
    pub can: &'static crate::can::BufferedCan,
    #[cfg(feature = "i2c")]
    pub i2c: crate::i2c::EspI2c,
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
    type I2c = esp_hal::i2c::master::I2c<'static, esp_hal::Async>;

    #[cfg(feature = "i2c")]
    fn i2c(&self) -> &crate::i2c::EspI2c {
        &self.i2c
    }

    async fn save_config(&self, config: &SSHStampConfig) -> Result<(), HalError> {
        CONFIG_STORE.save(config).await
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
