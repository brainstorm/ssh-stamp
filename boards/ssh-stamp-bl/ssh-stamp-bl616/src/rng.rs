// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Randomness, straight from the BL616's TRNG.
//!
//! The TRNG sits in the security engine and works for the whole life of the
//! firmware, so boot-time key minting, the radio's handshake nonces and every
//! SSH key exchange draw from the same source. There is no fallback: anything
//! weaker is no substitute for material that ends up in a host key.

use core::cell::RefCell;
use core::mem::MaybeUninit;

use bl_hal::trng::Trng;
use critical_section::Mutex;
use ssh_stamp_hal::HalError;
use zeroize::Zeroizing;

static TRNG: Mutex<RefCell<Option<Trng<'static>>>> = Mutex::new(RefCell::new(None));

/// Hand the TRNG over. Call once, before anything asks for randomness.
pub fn init(trng: Trng<'static>) {
    critical_section::with(|cs| *TRNG.borrow_ref_mut(cs) = Some(trng));
}

/// Fill `buf` from the TRNG.
///
/// # Errors
///
/// [`HalError::Rng`] before [`init`], or if the TRNG reports a failure.
pub fn fill_bytes(buf: &mut [u8]) -> Result<(), HalError> {
    critical_section::with(|cs| {
        let mut trng = TRNG.borrow_ref_mut(cs);
        let trng = trng.as_mut().ok_or(HalError::Rng)?;
        trng.fill_bytes(buf).map_err(|_| HalError::Rng)
    })
}

/// A fresh array of random bytes.
///
/// # Errors
///
/// As [`fill_bytes`].
pub fn array<const N: usize>() -> Result<[u8; N], HalError> {
    let mut out = [0; N];
    fill_bytes(&mut out)?;
    Ok(out)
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
