// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Config storage and firmware updates, on the flash the firmware runs from.
//!
//! # Flash layout
//!
//! The BL616 has no partition table. The boot ROM starts the bootloader
//! behind the boot header at offset 0, and the bootloader starts one of two
//! firmware slots; [`ssh_stamp_bl616_boot`] owns that part of the layout.
//! This module adds the config sector at the end of the flash:
//!
//! | Offset | Size | Contents | Defined by |
//! |---|---|---|---|
//! | `0x000000` | 56 KiB | Boot header and bootloader | [`ssh_stamp_bl616_boot::BOOTLOADER_END`] |
//! | `0x00E000` | 8 KiB | Update records | [`ssh_stamp_bl616_boot::OTADATA`] |
//! | `0x010000` | 1984 KiB | Slot A, written by a USB flash | [`Slot::A`] |
//! | `0x200000` | 1984 KiB | Slot B | [`Slot::B`] |
//! | `0x3FF000` | 4 KiB | ssh-stamp config | [`CONFIG_SECTOR`] |
//!
//! `XIP_FLASH` in `memory.x` is one slot long, so the linker rejects an image
//! that would not fit.
//!
//! The firmware runs in place from the same flash, so it is reached through
//! [`bl_hal::flash::Flash::new_xip_outside_image`], which restores XIP around
//! every erase and write and refuses any that would touch the running image.
//!
//! The config sector is reached through the shared [`ConfigWindow`], so a
//! store bug cannot reach the images. The store, its scratch buffer and the
//! singleton are the shared [`ssh_stamp::store`] ones.
//!
//! # Updates
//!
//! An update streams into the slot the firmware is not running from, erasing
//! each sector just ahead of the bytes written to it ([`ota_write`]). Once all
//! of it is in, [`ota_commit`] records it for the bootloader to try on the
//! next boot, and the new image [`ota_confirm`]s itself once its network is
//! up. An image that resets before then is rolled back.

use bl_hal::Peri;
use bl_hal::flash::Flash;
use bl_hal::peripherals::FLASH;
use core::sync::atomic::{AtomicU32, Ordering};
use embedded_storage::nor_flash::{NorFlash, ReadNorFlash};
use log::{error, info};
use ssh_stamp::store::{ConfigStore, ConfigStoreCell, ConfigWindow};
use ssh_stamp_bl616_boot::{self as boot, SLOT_SIZE, Slot};
use ssh_stamp_hal::{FlashError as HalFlashError, HalError};
use sunset_async::SunsetMutex;

/// The flash `memory.x` lays the image out for.
const FLASH_SIZE: u32 = 4 * 1024 * 1024;
/// [`Flash::ERASE_SIZE`] as `u32`.
const SECTOR: u32 = 4096;
const _: () = assert!(SECTOR as usize == Flash::ERASE_SIZE);
/// Start of the config sector: the last 4 KiB of flash.
pub const CONFIG_SECTOR: u32 = FLASH_SIZE - SECTOR;

/// The config sector, through the shared window.
pub type ConfigFlash = ConfigWindow<Flash<'static>>;

/// This port's config store, also the update functions' way to the flash.
/// Access is serialised: the flash is also where the code runs from.
pub static CONFIG_STORE: ConfigStoreCell<ConfigFlash> = ConfigStoreCell::new();

/// Take over the flash. Call once, early in boot.
///
/// # Errors
///
/// [`HalError::Flash`] if the boot ROM left no usable flash description, or
/// the flash is smaller than the layout in `memory.x` assumes.
pub fn init(flash: Peri<'static, FLASH>) -> Result<(), HalError> {
    let flash = Flash::new_xip_outside_image(flash).map_err(|e| {
        error!("flash: {e:?}");
        HalError::Flash(HalFlashError::InternalError)
    })?;
    if flash.capacity() < FLASH_SIZE as usize {
        error!(
            "flash: {} bytes, the layout needs {FLASH_SIZE}",
            flash.capacity()
        );
        return Err(HalError::Flash(HalFlashError::InternalError));
    }
    match running_slot() {
        Some(slot) => info!("flash: running from slot {slot:?}"),
        None => info!("flash: not started by the bootloader, updates are off"),
    }
    CONFIG_STORE.init(ConfigWindow::new(flash, CONFIG_SECTOR));
    Ok(())
}

/// The store, whose [`ConfigWindow::inner_mut`] is the whole flash.
fn store() -> Result<&'static SunsetMutex<ConfigStore<ConfigFlash>>, HalError> {
    CONFIG_STORE
        .get()
        .ok_or(HalError::Flash(HalFlashError::InternalError))
}

/// The slot the firmware runs from, or `None` when something other than the
/// bootloader started it.
fn running_slot() -> Option<Slot> {
    Slot::at(bl_hal::boot::image_offset())
}

/// The size of the slot an update goes into.
///
/// # Errors
///
/// [`HalError::Flash`] when the firmware was not started by the bootloader,
/// so nothing would boot an update.
pub fn ota_capacity() -> Result<u32, HalError> {
    running_slot()
        .map(|_| SLOT_SIZE)
        .ok_or(HalError::Flash(HalFlashError::InternalError))
}

/// Write `data` at `offset` into the slot the firmware is not running from.
///
/// Writes must come in order from offset 0. Each sector is erased just ahead
/// of the bytes written to it, `erased` tracking how far that has got, so
/// flash is never erased in one long stall that would starve the radio.
///
/// # Errors
///
/// [`HalError::Flash`] when updates are off, the running image is still on
/// trial (the other slot holds its fallback), the data would not fit, or the
/// flash fails.
pub async fn ota_write(offset: u32, data: &[u8], erased: &AtomicU32) -> Result<(), HalError> {
    let running = running_slot().ok_or(HalError::Flash(HalFlashError::InternalError))?;
    let target = running.other();
    let end = u32::try_from(data.len())
        .ok()
        .and_then(|len| offset.checked_add(len))
        .filter(|&end| end <= SLOT_SIZE)
        .ok_or(HalError::Flash(HalFlashError::Write))?;

    let mut store = store()?.lock().await;
    let flash = store.storage_mut().inner_mut();
    if offset == 0 {
        if !boot::may_update(flash, running).unwrap_or(false) {
            error!("ota: this image is still on trial, its fallback is in slot {target:?}");
            return Err(HalError::Flash(HalFlashError::Write));
        }
        erased.store(0, Ordering::Relaxed);
    }
    let erase_from = erased.load(Ordering::Relaxed);
    let erase_to = end.next_multiple_of(SECTOR);
    if erase_to > erase_from {
        flash
            .erase(target.offset() + erase_from, target.offset() + erase_to)
            .map_err(|_| HalError::Flash(HalFlashError::Erase))?;
        erased.store(erase_to, Ordering::Relaxed);
    }
    flash
        .write(target.offset() + offset, data)
        .map_err(|_| HalError::Flash(HalFlashError::Write))
}

/// Record the `len` bytes written into the update slot as the image to try
/// on the next boot.
///
/// # Errors
///
/// [`HalError::Flash`] when updates are off or the record cannot be written.
pub async fn ota_commit(len: u32) -> Result<(), HalError> {
    let target = running_slot()
        .ok_or(HalError::Flash(HalFlashError::InternalError))?
        .other();
    let mut store = store()?.lock().await;
    let flash = store.storage_mut().inner_mut();
    boot::commit(flash, target, len).map_err(|e| {
        error!("ota: cannot record the update: {e:?}");
        HalError::Flash(HalFlashError::Write)
    })?;
    info!("ota: slot {target:?} boots next, on trial");
    Ok(())
}

/// Keep the running image: confirm it if the bootloader started it on trial.
///
/// # Errors
///
/// [`HalError::Flash`] before [`init`] or when the record cannot be written.
pub async fn ota_confirm() -> Result<(), HalError> {
    let Some(running) = running_slot() else {
        return Ok(());
    };
    let mut store = store()?.lock().await;
    let flash = store.storage_mut().inner_mut();
    if boot::confirm(flash, running).map_err(|_| HalError::Flash(HalFlashError::Write))? {
        info!("ota: slot {running:?} confirmed");
    }
    Ok(())
}
