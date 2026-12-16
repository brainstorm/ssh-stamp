// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! A flash view that moves the config area to wherever a port keeps it.
//!
//! [`crate::store`] reads and writes the config at the fixed logical range
//! `CONFIG_OFFSET..CONFIG_OFFSET + CONFIG_AREA_SIZE`. Ports whose flash
//! layout already reserves that range pass their flash straight through.
//! Ports that keep the config elsewhere wrap it in [`ConfigWindow`], which
//! maps the logical range onto the real sector and refuses every access
//! outside it, so a store bug cannot reach the firmware image.

use embedded_storage::ReadStorage;
use embedded_storage::nor_flash::{
    ErrorType, NorFlash, NorFlashError, NorFlashErrorKind, ReadNorFlash,
};

use crate::store::{CONFIG_AREA_SIZE, CONFIG_OFFSET};

/// `CONFIG_OFFSET` and `CONFIG_AREA_SIZE` as `u32`, for address arithmetic
/// without lossy casts. The asserts keep them tied to the store's values.
const LOGICAL_BASE: u32 = 0x9000;
const AREA_SIZE: u32 = 4096;
const _: () = assert!(LOGICAL_BASE as usize == CONFIG_OFFSET);
const _: () = assert!(AREA_SIZE as usize == CONFIG_AREA_SIZE);

/// The store's logical range, as reported through `capacity`, so the
/// store's own bounds checks line up with the view.
const LOGICAL_CAPACITY: usize = CONFIG_OFFSET + CONFIG_AREA_SIZE;

/// The config area of `F`, relocated to `base`.
pub struct ConfigWindow<F> {
    flash: F,
    base: u32,
}

impl<F: NorFlash> ConfigWindow<F> {
    /// Wraps `flash`, whose config sector starts at `base`.
    ///
    /// # Panics
    ///
    /// At compile time if the config area does not fit one erase sector of
    /// `F`, and at run time if `base` is not sector-aligned or the area runs
    /// past the end of `flash`: both are layout bugs, caught at boot.
    #[must_use]
    pub fn new(flash: F, base: u32) -> Self {
        const {
            assert!(
                CONFIG_AREA_SIZE.is_multiple_of(F::ERASE_SIZE),
                "config area must be whole erase sectors"
            );
        }
        let base_usize = base as usize;
        assert!(
            base_usize.is_multiple_of(F::ERASE_SIZE),
            "config window must start on an erase boundary"
        );
        assert!(
            base_usize + CONFIG_AREA_SIZE <= flash.capacity(),
            "config window runs past the end of flash"
        );
        Self { flash, base }
    }

    /// The wrapped flash, for callers that legitimately need the rest of it.
    pub fn inner_mut(&mut self) -> &mut F {
        &mut self.flash
    }

    /// Maps a logical `offset..offset + len` onto the real sector.
    fn translate(&self, offset: u32, len: usize) -> Result<u32, WindowError<F::Error>> {
        let len = u32::try_from(len).map_err(|_| WindowError::OutOfBounds)?;
        let end = offset.checked_add(len).ok_or(WindowError::OutOfBounds)?;
        if offset < LOGICAL_BASE || end > LOGICAL_BASE + AREA_SIZE {
            return Err(WindowError::OutOfBounds);
        }
        Ok(self.base + (offset - LOGICAL_BASE))
    }
}

/// An access outside the config area, or an error from the flash itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowError<E> {
    OutOfBounds,
    Flash(E),
}

impl<E: NorFlashError> NorFlashError for WindowError<E> {
    fn kind(&self) -> NorFlashErrorKind {
        match self {
            WindowError::OutOfBounds => NorFlashErrorKind::OutOfBounds,
            WindowError::Flash(e) => e.kind(),
        }
    }
}

impl<F: NorFlash> ErrorType for ConfigWindow<F> {
    type Error = WindowError<F::Error>;
}

impl<F: NorFlash> ReadNorFlash for ConfigWindow<F> {
    const READ_SIZE: usize = F::READ_SIZE;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Self::Error> {
        let at = self.translate(offset, bytes.len())?;
        self.flash.read(at, bytes).map_err(WindowError::Flash)
    }

    fn capacity(&self) -> usize {
        LOGICAL_CAPACITY
    }
}

impl<F: NorFlash> NorFlash for ConfigWindow<F> {
    const WRITE_SIZE: usize = F::WRITE_SIZE;
    const ERASE_SIZE: usize = F::ERASE_SIZE;

    fn erase(&mut self, from: u32, to: u32) -> Result<(), Self::Error> {
        let len = to.checked_sub(from).ok_or(WindowError::OutOfBounds)?;
        let at = self.translate(from, len as usize)?;
        self.flash.erase(at, at + len).map_err(WindowError::Flash)
    }

    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Self::Error> {
        let at = self.translate(offset, bytes.len())?;
        self.flash.write(at, bytes).map_err(WindowError::Flash)
    }
}

/// [`crate::store::load`] reads through `ReadStorage`, so offer it too.
impl<F: NorFlash> ReadStorage for ConfigWindow<F> {
    type Error = WindowError<F::Error>;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Self::Error> {
        ReadNorFlash::read(self, offset, bytes)
    }

    fn capacity(&self) -> usize {
        LOGICAL_CAPACITY
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::UartPins;
    use crate::store;
    use embedded_storage_inmemory::MemFlash;

    /// Four sectors; the config goes in the last, nowhere near `CONFIG_OFFSET`.
    const SECTORS: usize = 4;
    type Flash = MemFlash<{ SECTORS * CONFIG_AREA_SIZE }, CONFIG_AREA_SIZE, 4>;
    const BASE: u32 = 3 * AREA_SIZE;
    const _: () = assert!(BASE as usize == (SECTORS - 1) * CONFIG_AREA_SIZE);

    fn window() -> ConfigWindow<Flash> {
        ConfigWindow::new(Flash::new(0xFF), BASE)
    }

    #[test]
    fn store_round_trips_through_the_window() {
        let mut flash = window();
        let mut buf = [0u8; CONFIG_AREA_SIZE];
        let pins = UartPins { rx: 1, tx: 0 };
        let created = store::load_or_create(&mut flash, &mut buf, [2, 0, 0, 0, 0, 1], pins)
            .expect("create on blank flash");
        let loaded = store::load(&mut flash, &mut buf).expect("load back");
        assert_eq!(loaded.mac, created.mac);

        // Everything landed in the last sector, nothing below it.
        let mem = &flash.inner_mut().mem;
        assert!(mem[..BASE as usize].iter().all(|b| *b == 0xFF));
        assert!(mem[BASE as usize..].iter().any(|b| *b != 0xFF));
    }

    #[test]
    fn refuses_access_outside_the_config_area() {
        let mut flash = window();
        let mut byte = [0u8; 1];
        let below = LOGICAL_BASE - 1;
        let past = LOGICAL_BASE + AREA_SIZE;
        assert!(matches!(
            ReadNorFlash::read(&mut flash, below, &mut byte),
            Err(WindowError::OutOfBounds)
        ));
        assert!(matches!(
            ReadNorFlash::read(&mut flash, past, &mut byte),
            Err(WindowError::OutOfBounds)
        ));
        assert!(matches!(
            flash.write(past - 1, &[0, 0, 0, 0]),
            Err(WindowError::OutOfBounds)
        ));
        assert!(matches!(
            flash.erase(LOGICAL_BASE, past + AREA_SIZE),
            Err(WindowError::OutOfBounds)
        ));
        assert!(matches!(
            flash.erase(past, LOGICAL_BASE),
            Err(WindowError::OutOfBounds)
        ));
    }

    #[test]
    #[should_panic(expected = "erase boundary")]
    fn rejects_unaligned_base() {
        let _ = ConfigWindow::new(Flash::new(0xFF), BASE + 4);
    }

    #[test]
    #[should_panic(expected = "past the end")]
    fn rejects_base_past_the_end() {
        let _ = ConfigWindow::new(Flash::new(0xFF), BASE + AREA_SIZE);
    }
}
