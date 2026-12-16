// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
// SPDX-FileCopyrightText: 2026 Julio Beltran Ortega <jubeormk1@gmail.com>
// SPDX-FileCopyrightText: 2026 pancake <pancake@nopcode.org>
// SPDX-FileCopyrightText: 2026 Anthony Tambasco <anthony.tambasco@fastmail.com>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Flash storage and OTA implementation for ESP32 family
//!
//! Provides access to flash storage for configuration persistence and firmware updates.

use embedded_storage::nor_flash::{ErrorType, NorFlash, ReadNorFlash};
use esp_bootloader_esp_idf::ota::OtaImageState;
use esp_bootloader_esp_idf::ota_updater::OtaUpdater;
use esp_bootloader_esp_idf::partitions::{
    self, AutoFlashRegion, FlashRegion, FlashStorage, PARTITION_TABLE_MAX_LEN,
};
use esp_hal::peripherals::FLASH;
use log::{debug, error};
use once_cell::sync::OnceCell;
use ssh_stamp_hal::{FlashError, HalError, OtaActions};
use ssh_stamp_ota::flash::write_chunk;
use sunset_async::SunsetMutex;

const FLASH_BUF_SIZE: usize = FlashStorage::SECTOR_SIZE as usize;

/// Flash storage singleton
static FLASH_STORAGE: OnceCell<SunsetMutex<FlashBuffer<'static>>> = OnceCell::new();

/// Label of the partition `ssh_stamp::store` keeps the config in (see
/// `partitions.csv`).
const CONFIG_PARTITION: &str = "app_config";

/// Flash buffer holding both storage and read/write buffer
#[derive(Debug)]
pub struct FlashBuffer<'d> {
    pub flash: FlashStorage<'d>,
    pub buf: [u8; FLASH_BUF_SIZE],
}

impl<'d> FlashBuffer<'d> {
    #[must_use]
    pub fn new(flash: FlashStorage<'static>) -> Self {
        Self {
            flash,
            buf: [0u8; FLASH_BUF_SIZE],
        }
    }

    /// The config partition and the read/write buffer, for `ssh_stamp::store`.
    ///
    /// # Errors
    /// If the partition table cannot be read, has no `app_config` partition,
    /// or that partition is encrypted.
    pub fn config_flash(&mut self) -> Result<(ConfigFlash<'_, 'd>, &mut [u8]), partitions::Error> {
        let mut table = [0u8; PARTITION_TABLE_MAX_LEN];
        let entry = partitions::read_partition_table(&mut self.flash, &mut table)?
            .iter()
            .find(|p| p.label_as_str() == CONFIG_PARTITION)
            .ok_or(partitions::Error::Invalid)?;
        let base = entry.offset();
        let region = entry.as_flash_region(&mut self.flash)?;
        Ok((ConfigFlash { region, base }, &mut self.buf))
    }
}

/// The config partition, addressed by absolute flash offset as
/// `ssh_stamp::store` expects (`CONFIG_OFFSET`).
///
/// esp-hal's own flash writes are `unsafe`; going through the partition's
/// [`FlashRegion`] keeps this crate safe and confines config writes to the
/// partition.
#[derive(Debug)]
pub struct ConfigFlash<'a, 'd> {
    region: FlashRegion<'a, 'd>,
    /// Flash offset of the start of the partition.
    base: u32,
}

impl ConfigFlash<'_, '_> {
    fn local(&self, offset: u32) -> Result<u32, partitions::Error> {
        offset
            .checked_sub(self.base)
            .ok_or(partitions::Error::OutOfBounds)
    }
}

impl ErrorType for ConfigFlash<'_, '_> {
    type Error = partitions::Error;
}

impl ReadNorFlash for ConfigFlash<'_, '_> {
    const READ_SIZE: usize = <FlashRegion<'static, 'static> as ReadNorFlash>::READ_SIZE;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Self::Error> {
        let offset = self.local(offset)?;
        self.region.read(offset, bytes)
    }

    fn capacity(&self) -> usize {
        self.base as usize + self.region.capacity()
    }
}

impl NorFlash for ConfigFlash<'_, '_> {
    const WRITE_SIZE: usize = <FlashRegion<'static, 'static> as NorFlash>::WRITE_SIZE;
    const ERASE_SIZE: usize = <FlashRegion<'static, 'static> as NorFlash>::ERASE_SIZE;

    fn erase(&mut self, from: u32, to: u32) -> Result<(), Self::Error> {
        let (from, to) = (self.local(from)?, self.local(to)?);
        self.region.erase(from, to)
    }

    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Self::Error> {
        let offset = self.local(offset)?;
        self.region.write(offset, bytes)
    }
}

/// Initialize flash storage
pub fn init(flash: FLASH<'static>) {
    let flash = match FlashStorage::new(flash, esp_hal::flash::Config::default()) {
        Ok(flash) => flash,
        Err(e) => {
            error!("Flash driver init failed: {e:?}");
            return;
        }
    };
    let fl = FlashBuffer::new(flash);

    let Ok(()) = FLASH_STORAGE.set(SunsetMutex::new(fl)) else {
        log::warn!("Flash storage already initialized");
        return;
    };
}

/// Get flash storage and buffer
pub fn get_flash_n_buffer() -> Option<&'static SunsetMutex<FlashBuffer<'static>>> {
    FLASH_STORAGE.get()
}

/// OTA writer for ESP32
#[derive(Debug, Copy, Clone)]
pub struct EspOtaWriter {}

impl EspOtaWriter {
    #[must_use]
    pub fn new() -> Self {
        EspOtaWriter {}
    }

    async fn next_ota_size() -> Result<u32, HalError> {
        let Some(fb) = get_flash_n_buffer() else {
            error!("Flash storage not initialized");
            return Err(HalError::Flash(FlashError::InternalError));
        };
        let mut fb = fb.lock().await;

        let storage = &mut fb.flash;
        let mut buff_ota = [0u8; PARTITION_TABLE_MAX_LEN];

        let mut ota = OtaUpdater::new(storage, &mut buff_ota)
            .map_err(|_| HalError::Flash(FlashError::InternalError))?;
        let (target_partition, _) = ota
            .next_partition()
            .map_err(|_| HalError::Flash(FlashError::InternalError))?;

        u32::try_from(target_partition.partition_size())
            .map_err(|_| HalError::Flash(FlashError::InternalError))
    }

    async fn write_to_target(offset: u32, data: &[u8]) -> Result<(), HalError> {
        let Some(fb) = get_flash_n_buffer() else {
            error!("Flash storage not initialized");
            return Err(HalError::Flash(FlashError::InternalError));
        };
        let mut fb = fb.lock().await;

        let storage = &mut fb.flash;
        let mut buff_ota = [0u8; PARTITION_TABLE_MAX_LEN];

        let mut ota = OtaUpdater::new(storage, &mut buff_ota)
            .map_err(|_| HalError::Flash(FlashError::InternalError))?;
        let (target_partition, part_type) = ota
            .next_partition()
            .map_err(|_| HalError::Flash(FlashError::InternalError))?;

        debug!("Flashing image to {part_type:?}");
        debug!(
            "Writing data to target_partition at offset {}, with len {}",
            offset,
            data.len()
        );

        // Chunks arrive at arbitrary offsets and lengths, so `write_chunk`
        // erases each sector as the image reaches it and pads partial words.
        // An encrypted slot needs 16-byte blocks, which that cannot pad.
        let AutoFlashRegion::Plain(mut target_partition) = target_partition else {
            error!("OTA into an encrypted partition is not supported");
            return Err(HalError::Flash(FlashError::Write));
        };
        write_chunk(&mut target_partition, offset, data).map_err(|e| {
            error!("OTA write at offset {offset} failed: {e:?}");
            HalError::Flash(FlashError::Write)
        })
    }

    async fn activate_next_ota_slot() -> Result<(), HalError> {
        let Some(fb) = get_flash_n_buffer() else {
            error!("Flash storage not initialized");
            return Err(HalError::Flash(FlashError::InternalError));
        };
        let mut fb = fb.lock().await;

        let storage = &mut fb.flash;
        let mut buff_ota = [0u8; PARTITION_TABLE_MAX_LEN];

        let mut ota = OtaUpdater::new(storage, &mut buff_ota)
            .map_err(|_| HalError::Flash(FlashError::InternalError))?;

        ota.activate_next_partition()
            .map_err(|_| HalError::Flash(FlashError::Write))?;
        ota.set_current_ota_state(OtaImageState::New)
            .map_err(|_| HalError::Flash(FlashError::Write))?;

        Ok(())
    }
}

impl Default for EspOtaWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl OtaActions for EspOtaWriter {
    async fn try_validating_current_ota_partition() -> Result<(), HalError> {
        let Some(fb) = get_flash_n_buffer() else {
            error!("Flash storage not initialized");
            return Err(HalError::Flash(FlashError::InternalError));
        };
        let mut fb = fb.lock().await;

        let storage = &mut fb.flash;
        let mut buff_ota = [0u8; PARTITION_TABLE_MAX_LEN];

        let mut ota = OtaUpdater::new(storage, &mut buff_ota)
            .map_err(|_| HalError::Flash(FlashError::InternalError))?;
        ota.selected_partition()
            .map_err(|_| HalError::Flash(FlashError::InternalError))?;

        debug!("current image state {:?}", ota.current_ota_state());

        let state_result = ota.current_ota_state();
        if let Ok(state) = state_result
            && (state == esp_bootloader_esp_idf::ota::OtaImageState::New
                || state == esp_bootloader_esp_idf::ota::OtaImageState::PendingVerify)
        {
            ota.set_current_ota_state(esp_bootloader_esp_idf::ota::OtaImageState::Valid)
                .map_err(|_| HalError::Flash(FlashError::Write))?;
            debug!("Changed state to VALID");
        }

        Ok(())
    }

    async fn get_ota_partition_size() -> Result<u32, HalError> {
        Self::next_ota_size().await
    }

    async fn write_ota_data(&self, offset: u32, data: &[u8]) -> Result<(), HalError> {
        Self::write_to_target(offset, data).await
    }

    async fn finalize_ota_update(&mut self) -> Result<(), HalError> {
        Self::activate_next_ota_slot().await
    }

    fn reset_device(&self) -> ! {
        esp_hal::system::software_reset()
    }
}
