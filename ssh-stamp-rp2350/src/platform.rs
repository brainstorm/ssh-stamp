// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! RP2350 implementation of [`PlatformServices`].

use core::future::{Future, ready};

use ssh_stamp::config::SSHStampConfig;
use ssh_stamp::platform::PlatformServices;
use ssh_stamp::store;
use ssh_stamp_hal::{FlashError, HalError, OtaActions};

use crate::flash;
use crate::uart::UART_SIGNAL;

/// Zero-sized handle through which the app layer reaches RP2350 services.
pub struct Rp2350Platform;

impl Rp2350Platform {
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl Default for Rp2350Platform {
    fn default() -> Self {
        Self::new()
    }
}

impl PlatformServices for Rp2350Platform {
    type OtaWriter = Rp2350OtaWriter;

    async fn save_config(&self, config: &SSHStampConfig) -> Result<(), HalError> {
        let Some(guard) = flash::get_flash_n_buffer() else {
            return Err(HalError::Flash(FlashError::InternalError));
        };
        let mut view = guard.lock().await;
        let (flash, buf) = view.split_ref_mut();
        store::save(flash, buf, config).map_err(|_| HalError::Flash(FlashError::Write))
    }

    fn reset(&self) -> ! {
        cortex_m::peripheral::SCB::sys_reset()
    }

    fn ota_writer(&self) -> Self::OtaWriter {
        Rp2350OtaWriter
    }

    fn activate_uart(&self) {
        UART_SIGNAL.signal(1);
    }

    /// The USB CDC logger is this port's only console and has no raw
    /// channel, so the text goes out as a `log` record and carries the
    /// logger's level prefix.
    fn console_print(&self, text: core::fmt::Arguments<'_>) {
        log::info!("{text}");
    }
}

/// OTA is not implemented on this port; every operation refuses up front.
///
/// Staging an image is easy, but booting it is not: the RP2350 needs either a
/// second-stage bootloader that jumps into the new image (`embassy-boot-rp`)
/// or the boot ROM's A/B partitions with a trial boot that the new image
/// confirms. Both need `unsafe` (the jump, or the ROM's `explicit_buy` and
/// `get_sys_info` calls), which the workspace forbids. Accepting an upload
/// that can never boot would only risk the board, so reflash over USB
/// (BOOTSEL/UF2) or SWD instead.
pub struct Rp2350OtaWriter;

impl OtaActions for Rp2350OtaWriter {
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
        cortex_m::peripheral::SCB::sys_reset()
    }
}
