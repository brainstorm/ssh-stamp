// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Baochip-1x implementation of [`PlatformServices`].

use core::future::{Future, ready};

use bao1x_embassy::reset;
use ssh_stamp::config::SSHStampConfig;
use ssh_stamp::platform::PlatformServices;
use ssh_stamp_hal::{FlashError, HalError, OtaActions};

use crate::storage;
use crate::uart::UART_SIGNAL;

/// Zero-sized handle through which the app layer reaches the chip's services.
pub struct Bao1xPlatform;

impl PlatformServices for Bao1xPlatform {
    type OtaWriter = NoOta;

    async fn save_config(&self, config: &SSHStampConfig) -> Result<(), HalError> {
        storage::save(config).await
    }

    fn reset(&self) -> ! {
        reset()
    }

    fn ota_writer(&self) -> NoOta {
        NoOta
    }

    fn activate_uart(&self) {
        UART_SIGNAL.signal(());
    }

    /// The USB log is the only console, so the text goes out as a record.
    fn console_print(&self, text: core::fmt::Arguments<'_>) {
        log::info!("{text}");
    }
}

/// Refuses updates: boot1 has a single program slot, the one the firmware is
/// running from, and only starts images with a valid signature in it.
pub struct NoOta;

const UNSUPPORTED: HalError = HalError::Flash(FlashError::PartitionNotFound);

impl OtaActions for NoOta {
    fn try_validating_current_ota_partition() -> impl Future<Output = Result<(), HalError>> {
        ready(Ok(()))
    }

    fn get_ota_partition_size() -> impl Future<Output = Result<u32, HalError>> {
        ready(Err(UNSUPPORTED))
    }

    fn write_ota_data(
        &self,
        _offset: u32,
        _data: &[u8],
    ) -> impl Future<Output = Result<(), HalError>> {
        ready(Err(UNSUPPORTED))
    }

    fn finalize_ota_update(&mut self) -> impl Future<Output = Result<(), HalError>> {
        ready(Err(UNSUPPORTED))
    }

    fn reset_device(&self) -> ! {
        reset()
    }
}
