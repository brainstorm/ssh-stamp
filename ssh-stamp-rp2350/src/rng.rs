// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Randomness for the RP2350: a `ChaCha20` DRBG seeded from the on-chip TRNG.
//!
//! `getrandom` is synchronous, but the TRNG is only usable asynchronously:
//! embassy-rp's blocking read spins without yielding, which on a cooperative
//! executor starves USB and the network. So the TRNG never serves requests
//! directly. It seeds a `ChaCha20` DRBG at boot ([`seed`]) and stirs fresh
//! output into it after every [`RESEED_AFTER`] bytes ([`reseed_task`]); the
//! DRBG answers every request, synchronously and without running dry.
//!
//! Until the first seed lands, [`fill_bytes`] fails rather than return
//! anything predictable: a refused handshake is recoverable, a guessable
//! host key is not.

use core::cell::RefCell;
use core::mem::MaybeUninit;

use chacha20::ChaCha20Rng;
use chacha20::rand_core::{Rng, SeedableRng};
use embassy_rp::peripherals::TRNG;
use embassy_rp::trng::Trng;
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, with_timeout};
use log::{debug, error, warn};
use sha2::{Digest, Sha256};
use ssh_stamp_hal::HalError;
use zeroize::Zeroizing;

/// The DRBG's key: `ChaCha20`'s full 256 bits.
const KEY_LEN: usize = 32;

/// Raw TRNG bytes per (re)seed.
///
/// Twice the key size, because raw TRNG bits are not quite uniform: the
/// RP2350 datasheet expects some output to fail the NIST tests. [`mix`]
/// hashes them down to a key, as the boot ROM does with its own TRNG reads.
const SEED_LEN: usize = 2 * KEY_LEN;

/// DRBG output between reseeds.
///
/// Bounds how much output a leaked DRBG state could predict. An SSH
/// handshake draws well under 1 KiB, so this reseeds every few dozen
/// connections while costing the TRNG almost nothing.
pub const RESEED_AFTER: usize = 64 * 1024;

/// How long one seed read may take. The TRNG answers in milliseconds; one
/// that has not in this long is broken, and boot should say so rather than
/// wait forever.
const TRNG_TIMEOUT: Duration = Duration::from_secs(5);

struct State {
    rng: Option<ChaCha20Rng>,
    since_reseed: usize,
}

static STATE: Mutex<CriticalSectionRawMutex, RefCell<State>> = Mutex::new(RefCell::new(State {
    rng: None,
    since_reseed: 0,
}));

/// Raised by [`fill_bytes`] once [`RESEED_AFTER`] bytes have been drawn.
static RESEED: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// Seeds the DRBG from the TRNG. Call once at boot, before anything draws
/// randomness, then hand the TRNG to [`reseed_task`].
///
/// # Errors
///
/// [`HalError::Rng`] if the TRNG gives nothing within its timeout. The DRBG
/// then stays unseeded, so randomness fails closed until [`reseed_task`]
/// manages a read.
pub async fn seed(trng: &mut Trng<'static, TRNG>) -> Result<(), HalError> {
    let fresh = read_trng(trng).await?;
    mix(&fresh);
    debug!("DRBG seeded from the TRNG");
    Ok(())
}

/// Owns the TRNG from boot on, reseeding the DRBG whenever it asks.
#[embassy_executor::task]
pub async fn reseed_task(mut trng: Trng<'static, TRNG>) -> ! {
    loop {
        if is_seeded() {
            RESEED.wait().await;
        }
        match read_trng(&mut trng).await {
            Ok(fresh) => {
                mix(&fresh);
                debug!("DRBG reseeded from the TRNG");
            }
            Err(_) => warn!("TRNG read timed out; retrying the reseed"),
        }
    }
}

/// Fills `buf` from the DRBG.
///
/// # Errors
///
/// [`HalError::Rng`] if the DRBG has never been seeded.
pub fn fill_bytes(buf: &mut [u8]) -> Result<(), HalError> {
    let drawn = STATE.lock(|state| {
        let mut state = state.borrow_mut();
        let rng = state.rng.as_mut()?;
        rng.fill_bytes(buf);
        state.since_reseed = state.since_reseed.saturating_add(buf.len());
        Some(state.since_reseed)
    });
    let Some(since_reseed) = drawn else {
        // Loud, because a caller deep inside an SSH handshake simply drops
        // the connection.
        error!("randomness requested before the DRBG was seeded");
        return Err(HalError::Rng);
    };
    if since_reseed >= RESEED_AFTER {
        RESEED.signal(());
    }
    Ok(())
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

fn is_seeded() -> bool {
    STATE.lock(|state| state.borrow().rng.is_some())
}

async fn read_trng(trng: &mut Trng<'static, TRNG>) -> Result<Zeroizing<[u8; SEED_LEN]>, HalError> {
    let mut fresh = Zeroizing::new([0u8; SEED_LEN]);
    with_timeout(TRNG_TIMEOUT, trng.fill_bytes(&mut *fresh))
        .await
        .map_err(|_| HalError::Rng)?;
    Ok(fresh)
}

/// Rekeys the DRBG with `SHA-256(old DRBG output || fresh)`.
///
/// Hashing in the old output means a poor TRNG read cannot leave the DRBG
/// weaker than it was. On the first seed there is no old output.
fn mix(fresh: &[u8; SEED_LEN]) {
    STATE.lock(|state| {
        let mut state = state.borrow_mut();
        let mut hash = Sha256::new();
        if let Some(rng) = state.rng.as_mut() {
            let mut old = Zeroizing::new([0u8; KEY_LEN]);
            rng.fill_bytes(&mut *old);
            hash.update(*old);
        }
        hash.update(fresh);
        let key = Zeroizing::new(<[u8; KEY_LEN]>::from(hash.finalize()));
        state.rng = Some(ChaCha20Rng::from_seed(*key));
        state.since_reseed = 0;
    });
}
