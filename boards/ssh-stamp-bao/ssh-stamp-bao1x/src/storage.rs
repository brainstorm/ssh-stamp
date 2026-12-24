// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The config, in the first pages of the chip's storage area.
//!
//! | Address | Size | Contents |
//! |---|---|---|
//! | `0x6016_0000` | 32 B | [`MARKER`] |
//! | `0x6016_0020` | 4 KiB | ssh-stamp config |
//!
//! The storage area is not blank on a board that ran something else before,
//! such as Xous. [`ssh_stamp::store`] would take what it finds there for a
//! damaged config and refuse to replace it, so the area reads as erased until
//! the marker says that ssh-stamp wrote it.

use bao1x_embassy::pac::Rrc;
use bao1x_embassy::rram::{Error, PAGE, Storage};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embedded_storage::nor_flash::{ErrorType, NorFlash, ReadNorFlash};
use log::error;
use ssh_stamp::config::{SSHStampConfig, UartPins};
use ssh_stamp::store::{self, CONFIG_AREA_SIZE, CONFIG_OFFSET};
use ssh_stamp_hal::{FlashError, HalError};

const MARKER: [u8; PAGE] = *b"ssh-stamp config, layout 1\0\0\0\0\0\0";

/// The store's addresses as `u32`.
const LOGICAL_BASE: u32 = 0x9000;
const AREA_SIZE: u32 = 4096;
const _: () = assert!(LOGICAL_BASE as usize == CONFIG_OFFSET);
const _: () = assert!(AREA_SIZE as usize == CONFIG_AREA_SIZE);
/// The size of a marker, and so where the config starts.
const DATA: u32 = 32;
const _: () = assert!(DATA as usize == PAGE);

/// The config area at the addresses [`ssh_stamp::store`] uses.
struct ConfigArea {
    storage: Storage,
}

impl ConfigArea {
    /// Where `offset..offset + len` of the store's addresses is.
    fn translate(offset: u32, len: usize) -> Result<u32, Error> {
        let len = u32::try_from(len).map_err(|_| Error::OutOfBounds)?;
        let at = offset.checked_sub(LOGICAL_BASE).ok_or(Error::OutOfBounds)?;
        match at.checked_add(len) {
            Some(end) if end <= AREA_SIZE => Ok(DATA + at),
            _ => Err(Error::OutOfBounds),
        }
    }
}

impl ErrorType for ConfigArea {
    type Error = Error;
}

impl ReadNorFlash for ConfigArea {
    const READ_SIZE: usize = 1;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Error> {
        let at = Self::translate(offset, bytes.len())?;
        let mut marker = [0; PAGE];
        self.storage.read(0, &mut marker)?;
        if marker != MARKER {
            bytes.fill(0xFF);
            return Ok(());
        }
        self.storage.read(at, bytes)
    }

    fn capacity(&self) -> usize {
        CONFIG_OFFSET + CONFIG_AREA_SIZE
    }
}

impl NorFlash for ConfigArea {
    const WRITE_SIZE: usize = Storage::WRITE_SIZE;
    const ERASE_SIZE: usize = Storage::ERASE_SIZE;

    fn erase(&mut self, from: u32, to: u32) -> Result<(), Error> {
        let len = to.checked_sub(from).ok_or(Error::OutOfBounds)?;
        let at = Self::translate(from, len as usize)?;
        self.storage.erase(at, at + len)?;
        // Last, so that the marker never vouches for foreign data.
        if (from, len) == (LOGICAL_BASE, AREA_SIZE) {
            self.storage.write(0, &MARKER)?;
        }
        Ok(())
    }

    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Error> {
        let at = Self::translate(offset, bytes.len())?;
        self.storage.write(at, bytes)
    }
}

struct ConfigStore {
    area: ConfigArea,
    buf: [u8; CONFIG_AREA_SIZE],
}

static STORE: Mutex<CriticalSectionRawMutex, Option<ConfigStore>> = Mutex::new(None);

const UNAVAILABLE: HalError = HalError::Flash(FlashError::InternalError);

/// Take over the storage. Call once, early in boot.
///
/// # Errors
///
/// [`HalError::Flash`] if the config area is outside the storage area.
pub async fn init(rrc: Rrc) -> Result<(), HalError> {
    let storage = Storage::new(rrc, 0..DATA + AREA_SIZE).map_err(|_| UNAVAILABLE)?;
    *STORE.lock().await = Some(ConfigStore {
        area: ConfigArea { storage },
        buf: [0; CONFIG_AREA_SIZE],
    });
    Ok(())
}

/// Load the stored config, or mint and store a fresh one.
///
/// # Errors
///
/// [`HalError::Flash`] before [`init`], and [`HalError::Config`] when a config
/// is present but fails its version or integrity check. A new one would
/// regenerate the host key and reopen the first-login window.
pub async fn load_or_create(mac: [u8; 6], pins: UartPins) -> Result<SSHStampConfig, HalError> {
    let mut guard = STORE.lock().await;
    let ConfigStore { area, buf } = guard.as_mut().ok_or(UNAVAILABLE)?;
    store::load_or_create(area, buf, mac, pins).map_err(|e| {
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
    let ConfigStore { area, buf } = guard.as_mut().ok_or(UNAVAILABLE)?;
    store::save(area, buf, config).map_err(|_| HalError::Flash(FlashError::Write))
}
