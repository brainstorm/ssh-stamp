// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Config storage in the last sector of the BL616's flash.
//!
//! # Flash layout
//!
//! The BL616 has no partition table: the boot ROM reads the boot header at
//! offset 0 and runs the image in place behind it. The layout is fixed here
//! and in `memory.x`, which together play the part of the ESP boards'
//! `partitions.csv`:
//!
//! | Offset | Size | Contents | Defined by |
//! |---|---|---|---|
//! | `0x000000` | 4 KiB | Boot header | `bl-usb-load pack-flash` |
//! | `0x001000` | up to 4 MiB − 8 KiB | Firmware, run in place at `0xA000_0000` | `XIP_FLASH` in `memory.x` |
//! | `0x3FF000` | 4 KiB | ssh-stamp config | [`CONFIG_SECTOR`] |
//!
//! `XIP_FLASH` ends one sector short of the flash, so the linker rejects an
//! image that would reach the config sector. There is no OTA slot: nothing
//! would boot a second image.
//!
//! The firmware runs in place from the same flash, so it is reached through
//! [`bl_hal::flash::Flash::new_xip`], which restores XIP around every erase
//! and write.
//!
//! [`ssh_stamp::store`] addresses the config at the fixed logical range
//! `CONFIG_OFFSET..CONFIG_OFFSET + CONFIG_AREA_SIZE`, which on this part would
//! land inside the firmware. [`ConfigWindow`] maps that range onto the real
//! sector and refuses anything outside it, so a store bug cannot reach the
//! image.

use bl_hal::Peri;
use bl_hal::flash::{Error as FlashError, Flash};
use bl_hal::peripherals::FLASH;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embedded_storage::nor_flash::{
    ErrorType, NorFlash, NorFlashError, NorFlashErrorKind, ReadNorFlash,
};
use log::error;
use ssh_stamp::config::{SSHStampConfig, UartPins};
use ssh_stamp::store::{self, CONFIG_AREA_SIZE, CONFIG_OFFSET};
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

/// The config sector, seen at the store's logical addresses.
pub struct ConfigWindow {
    flash: Flash<'static>,
}

impl ConfigWindow {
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

impl ErrorType for ConfigWindow {
    type Error = WindowError;
}

impl ReadNorFlash for ConfigWindow {
    const READ_SIZE: usize = 1;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Self::Error> {
        let at = Self::translate(offset, bytes.len())?;
        self.flash.read(at, bytes).map_err(WindowError::Flash)
    }

    fn capacity(&self) -> usize {
        CONFIG_OFFSET + CONFIG_AREA_SIZE
    }
}

impl NorFlash for ConfigWindow {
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

/// The config sector and the scratch buffer the store encodes into.
struct ConfigStore {
    window: ConfigWindow,
    buf: [u8; CONFIG_AREA_SIZE],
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
    let flash = Flash::new_xip(flash).map_err(|e| {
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
    *STORE.lock().await = Some(ConfigStore {
        window: ConfigWindow { flash },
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
    store::load_or_create(&mut store.window, &mut store.buf, mac, pins).map_err(|e| {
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
    store::save(&mut store.window, &mut store.buf, config)
        .map_err(|_| HalError::Flash(HalFlashError::Write))
}
