// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Randomness from the Baochip-1x's TRNG, for host keys and key exchanges.
//!
//! There is no fallback: anything weaker is no substitute for material that
//! ends up in a host key.

use core::cell::RefCell;
use core::mem::MaybeUninit;

use bao1x_embassy::trng::Trng;
use embassy_sync::blocking_mutex::CriticalSectionMutex;
use ssh_stamp_hal::HalError;
use zeroize::Zeroizing;

static TRNG: CriticalSectionMutex<RefCell<Option<Trng>>> =
    CriticalSectionMutex::new(RefCell::new(None));

/// Hand the TRNG over. Call once, before anything asks for randomness.
pub fn init(trng: Trng) {
    TRNG.lock(|cell| *cell.borrow_mut() = Some(trng));
}

/// A fresh array of random bytes.
///
/// # Errors
///
/// [`HalError::Rng`] before [`init`], or if the TRNG reports a failure.
pub fn array<const N: usize>() -> Result<[u8; N], HalError> {
    let mut out = [0; N];
    fill_bytes(&mut out)?;
    Ok(out)
}

fn fill_bytes(buf: &mut [u8]) -> Result<(), HalError> {
    TRNG.lock(|cell| {
        let mut trng = cell.borrow_mut();
        let trng = trng.as_mut().ok_or(HalError::Rng)?;
        trng.fill_bytes(buf).map_err(|_| HalError::Rng)
    })
}

/// The `getrandom` backend, used by sunset for keys and key exchanges.
#[getrandom::implementation::fill_uninit]
fn fill_uninit(dest: &mut [MaybeUninit<u8>]) -> Result<(), getrandom::Error> {
    let mut block = Zeroizing::new([0u8; 64]);
    for chunk in dest.chunks_mut(block.len()) {
        let random = &mut block[..chunk.len()];
        fill_bytes(random).map_err(|_| getrandom::Error::UNEXPECTED)?;
        chunk.write_copy_of_slice(random);
    }
    Ok(())
}
