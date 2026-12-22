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
//! [`ssh_stamp::store`] addresses the config at the fixed logical range
//! `CONFIG_OFFSET..CONFIG_OFFSET + CONFIG_AREA_SIZE`, which on this part would
//! land inside the bootloader. [`ConfigWindow`] maps that range onto the real
//! sector and refuses anything outside it, so a store bug cannot reach the
//! images.
//!
//! # Updates
//!
//! An update streams into the slot the firmware is not running from, erasing
//! each sector just ahead of the bytes written to it ([`ota_write`]). Once all
//! of it is in, [`ota_commit`] records it for the bootloader to try on the
//! next boot, and the new image [`ota_confirm`]s itself once its network is
//! up. An image that resets before then is rolled back.

use bl_hal::Peri;
use bl_hal::flash::{Error as FlashError, Flash};
use bl_hal::peripherals::FLASH;
use core::sync::atomic::{AtomicU32, Ordering};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embedded_storage::nor_flash::{
    ErrorType, NorFlash, NorFlashError, NorFlashErrorKind, ReadNorFlash,
};
use log::{error, info};
use ssh_stamp::config::{SSHStampConfig, UartPins};
use ssh_stamp::store::{self, CONFIG_AREA_SIZE, CONFIG_OFFSET};
use ssh_stamp_bl616_boot::{self as boot, SLOT_SIZE, Slot};
use ssh_stamp_hal::{FlashError as HalFlashError, HalError};

/// The flash `memory.x` lays the image out for.
const FLASH_SIZE: u32 = 4 * 1024 * 1024;
/// Start of the config sector: the last 4 KiB of flash.
pub const CONFIG_SECTOR: u32 = FLASH_SIZE - AREA_SIZE;

/// `CONFIG_OFFSET` and `CONFIG_AREA_SIZE` as `u32`, tied to the store's values.
const LOGICAL_BASE: u32 = 0x9000;
const AREA_SIZE: u32 = 4096;
const _: () = assert!(LOGICAL_BASE as usize == CONFIG_OFFSET);
const _: () = assert!(AREA_SIZE as usize == CONFIG_AREA_SIZE);
const _: () = assert!(CONFIG_AREA_SIZE.is_multiple_of(Flash::ERASE_SIZE));
/// [`Flash::ERASE_SIZE`] as `u32`.
const SECTOR: u32 = 4096;
const _: () = assert!(SECTOR as usize == Flash::ERASE_SIZE);

/// The config sector, seen at the store's logical addresses.
pub struct ConfigWindow<'a> {
    flash: &'a mut Flash<'static>,
}

impl ConfigWindow<'_> {
    /// Maps a logical `offset..offset + len` onto the config sector.
    fn translate(offset: u32, len: usize) -> Result<u32, WindowError> {
        let len = u32::try_from(len).map_err(|_| WindowError::OutOfBounds)?;
        let end = offset.checked_add(len).ok_or(WindowError::OutOfBounds)?;
        if offset < LOGICAL_BASE || end > LOGICAL_BASE + AREA_SIZE {
            return Err(WindowError::OutOfBounds);
        }
        Ok(CONFIG_SECTOR + (offset - LOGICAL_BASE))
    }
}

/// An access outside the config sector, or an error from the flash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowError {
    OutOfBounds,
    Flash(FlashError),
}

impl NorFlashError for WindowError {
    fn kind(&self) -> NorFlashErrorKind {
        match self {
            WindowError::OutOfBounds => NorFlashErrorKind::OutOfBounds,
            WindowError::Flash(e) => e.kind(),
        }
    }
}

impl ErrorType for ConfigWindow<'_> {
    type Error = WindowError;
}

impl ReadNorFlash for ConfigWindow<'_> {
    const READ_SIZE: usize = 1;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Self::Error> {
        let at = Self::translate(offset, bytes.len())?;
        self.flash.read(at, bytes).map_err(WindowError::Flash)
    }

    fn capacity(&self) -> usize {
        CONFIG_OFFSET + CONFIG_AREA_SIZE
    }
}

impl NorFlash for ConfigWindow<'_> {
    const WRITE_SIZE: usize = 1;
    const ERASE_SIZE: usize = Flash::ERASE_SIZE;

    fn erase(&mut self, from: u32, to: u32) -> Result<(), Self::Error> {
        let len = to.checked_sub(from).ok_or(WindowError::OutOfBounds)?;
        let at = Self::translate(from, len as usize)?;
        self.flash.erase(at, at + len).map_err(WindowError::Flash)
    }

    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Self::Error> {
        let at = Self::translate(offset, bytes.len())?;
        self.flash.write(at, bytes).map_err(WindowError::Flash)
    }
}

/// The flash and the scratch buffer the config store encodes into.
struct ConfigStore {
    flash: Flash<'static>,
    buf: [u8; CONFIG_AREA_SIZE],
}

impl ConfigStore {
    fn window(&mut self) -> (ConfigWindow<'_>, &mut [u8; CONFIG_AREA_SIZE]) {
        (
            ConfigWindow {
                flash: &mut self.flash,
            },
            &mut self.buf,
        )
    }
}

/// Serialised access: the flash is also where the code runs from.
static STORE: Mutex<CriticalSectionRawMutex, Option<ConfigStore>> = Mutex::new(None);

/// Take over the flash. Call once, early in boot.
///
/// # Errors
///
/// [`HalError::Flash`] if the boot ROM left no usable flash description, or
/// the flash is smaller than the layout in `memory.x` assumes.
pub async fn init(flash: Peri<'static, FLASH>) -> Result<(), HalError> {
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
    *STORE.lock().await = Some(ConfigStore {
        flash,
        buf: [0; CONFIG_AREA_SIZE],
    });
    Ok(())
}

/// Load the stored config, or mint and store a fresh one on blank flash.
///
/// # Errors
///
/// [`HalError::Flash`] before [`init`], and [`HalError::Config`] when a config
/// is present but fails its version or integrity check. That one is
/// deliberately not recovered here: a new config would regenerate the host
/// key, breaking client pinning and reopening the first-login window.
pub async fn load_or_create(mac: [u8; 6], pins: UartPins) -> Result<SSHStampConfig, HalError> {
    let mut guard = STORE.lock().await;
    let store = guard
        .as_mut()
        .ok_or(HalError::Flash(HalFlashError::InternalError))?;
    let (mut window, buf) = store.window();
    store::load_or_create(&mut window, buf, mac, pins).map_err(|e| {
        error!("config: {e:?}");
        HalError::Config
    })
}

/// Persist `config`.
///
/// # Errors
///
/// [`HalError::Flash`] before [`init`] or when the write fails.
pub async fn save(config: &SSHStampConfig) -> Result<(), HalError> {
    let mut guard = STORE.lock().await;
    let store = guard
        .as_mut()
        .ok_or(HalError::Flash(HalFlashError::InternalError))?;
    let (mut window, buf) = store.window();
    store::save(&mut window, buf, config).map_err(|_| HalError::Flash(HalFlashError::Write))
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

    let mut guard = STORE.lock().await;
    let store = guard
        .as_mut()
        .ok_or(HalError::Flash(HalFlashError::InternalError))?;
    if offset == 0 {
        if !boot::may_update(&mut store.flash, running).unwrap_or(false) {
            error!("ota: this image is still on trial, its fallback is in slot {target:?}");
            return Err(HalError::Flash(HalFlashError::Write));
        }
        erased.store(0, Ordering::Relaxed);
    }
    let erase_from = erased.load(Ordering::Relaxed);
    let erase_to = end.next_multiple_of(SECTOR);
    if erase_to > erase_from {
        store
            .flash
            .erase(target.offset() + erase_from, target.offset() + erase_to)
            .map_err(|_| HalError::Flash(HalFlashError::Erase))?;
        erased.store(erase_to, Ordering::Relaxed);
    }
    store
        .flash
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
    let mut guard = STORE.lock().await;
    let store = guard
        .as_mut()
        .ok_or(HalError::Flash(HalFlashError::InternalError))?;
    boot::commit(&mut store.flash, target, len).map_err(|e| {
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
    let mut guard = STORE.lock().await;
    let store = guard
        .as_mut()
        .ok_or(HalError::Flash(HalFlashError::InternalError))?;
    if boot::confirm(&mut store.flash, running)
        .map_err(|_| HalError::Flash(HalFlashError::Write))?
    {
        info!("ota: slot {running:?} confirmed");
    }
    Ok(())
}
