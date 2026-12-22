// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
// SPDX-FileCopyrightText: 2026 Julio Beltran Ortega <jubeormk1@gmail.com>
// SPDX-FileCopyrightText: 2026 pancake <pancake@nopcode.org>
// SPDX-FileCopyrightText: 2026 Anthony Tambasco <anthony.tambasco@fastmail.com>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Flash storage and OTA implementation for ESP32 family
//!
//! Provides access to flash storage for configuration persistence and firmware updates.

use esp_bootloader_esp_idf::ota::OtaImageState;
use esp_bootloader_esp_idf::ota_updater::OtaUpdater;
use esp_bootloader_esp_idf::partitions::{
    self, AutoFlashRegion, FlashRegion, FlashStorage, PARTITION_TABLE_MAX_LEN,
};
use esp_hal::peripherals::FLASH;
use log::{debug, error};
use ssh_stamp::store::{ConfigStorage, ConfigStore, ConfigStoreCell, ConfigWindow};
use ssh_stamp_hal::{FlashError, HalError, OtaActions};
use ssh_stamp_ota::flash::write_chunk;
use sunset_async::SunsetMutex;

/// Label of the partition `ssh_stamp::store` keeps the config in (see
/// `partitions.csv`).
const CONFIG_PARTITION: &str = "app_config";

/// The flash driver, lending the config partition to the shared store.
///
/// esp-hal's own flash writes are `unsafe`; going through the partition's
/// [`FlashRegion`] keeps this crate safe and confines config writes to the
/// partition.
pub struct EspStorage(FlashStorage<'static>);

impl ConfigStorage for EspStorage {
    type Flash<'a> = ConfigWindow<FlashRegion<'a, 'static>>;

    fn config_flash(&mut self) -> Result<Self::Flash<'_>, HalError> {
        config_partition(&mut self.0).map_err(|e| {
            error!("No usable {CONFIG_PARTITION} partition in the partition table: {e}");
            HalError::Flash(FlashError::InternalError)
        })
    }
}

/// The config partition, or why it cannot be used: the partition table cannot
/// be read, has no such partition, or that partition is encrypted.
fn config_partition<'a>(
    flash: &'a mut FlashStorage<'static>,
) -> Result<ConfigWindow<FlashRegion<'a, 'static>>, partitions::Error> {
    let mut table = [0u8; PARTITION_TABLE_MAX_LEN];
    let entry = partitions::read_partition_table(flash, &mut table)?
        .iter()
        .find(|p| p.label_as_str() == CONFIG_PARTITION)
        .ok_or(partitions::Error::Invalid)?;
    // A region is addressed from the start of its partition.
    Ok(ConfigWindow::new(entry.as_flash_region(flash)?, 0))
}

/// This port's config store: the flash driver plus the store's scratch
/// buffer. The pairing and the singleton below are shared with every other
/// port; only the storage type is ESP-specific.
pub type FlashBuffer = ConfigStore<EspStorage>;

/// The config store singleton, also the OTA writer's way to the flash.
pub static CONFIG_STORE: ConfigStoreCell<EspStorage> = ConfigStoreCell::new();

/// Initialize flash storage
pub fn init(flash: FLASH<'static>) {
    match FlashStorage::new(flash, esp_hal::flash::Config::default()) {
        Ok(flash) => CONFIG_STORE.init(EspStorage(flash)),
        Err(e) => error!("Flash driver init failed: {e:?}"),
    }
}

/// Get flash storage and buffer
pub fn get_flash_n_buffer() -> Option<&'static SunsetMutex<FlashBuffer>> {
    CONFIG_STORE.get()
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

        let storage = &mut fb.storage_mut().0;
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

        let storage = &mut fb.storage_mut().0;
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

        let storage = &mut fb.storage_mut().0;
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

        let storage = &mut fb.storage_mut().0;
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
