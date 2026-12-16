// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Config storage on the RP2350's XIP flash.
//!
//! The config lives in the last sector of flash, reached through the shared
//! [`ConfigWindow`] so nothing else in the image can be written through this
//! handle. The store, its scratch buffer and the singleton are the shared
//! [`ssh_stamp::store`] ones.

use embassy_rp::Peri;
use embassy_rp::flash::{Blocking, ERASE_SIZE, Flash};
use embassy_rp::peripherals::FLASH;
use ssh_stamp::store::{ConfigStore, ConfigStoreCell, ConfigWindow};
use sunset_async::SunsetMutex;

/// Declared flash size. The Pico 2 ships 4 MiB; larger parts just leave the
/// remainder unused. Must match `memory.x`.
pub const FLASH_SIZE: usize = 4 * 1024 * 1024;

/// Start of the config sector: the last erase sector of the declared flash.
pub const CONFIG_SECTOR: u32 = 4 * 1024 * 1024 - 4096;
const _: () = assert!(CONFIG_SECTOR as usize == FLASH_SIZE - ERASE_SIZE);

/// The config sector, through the shared window.
pub type ConfigFlash = ConfigWindow<Flash<'static, FLASH, Blocking, FLASH_SIZE>>;

/// This port's config store.
pub type FlashBuffer = ConfigStore<ConfigFlash>;

static FLASH_STORAGE: ConfigStoreCell<ConfigFlash> = ConfigStoreCell::new();

/// Initialise config storage. Call once, early in boot.
pub fn init(flash: Peri<'static, FLASH>) {
    FLASH_STORAGE.init(ConfigWindow::new(Flash::new_blocking(flash), CONFIG_SECTOR));
}

/// Access the config storage initialised by [`init`].
#[must_use]
pub fn get_flash_n_buffer() -> Option<&'static SunsetMutex<FlashBuffer>> {
    FLASH_STORAGE.get()
}
