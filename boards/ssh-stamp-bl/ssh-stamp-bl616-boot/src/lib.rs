// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! A/B firmware slots on the BL616, and the records that pick between them.
//!
//! The BL616 boot ROM runs one image, the one behind the boot header at flash
//! offset 0. That image is this crate's bootloader. It reads the otadata
//! records, picks a slot and starts it with [`bl_hal::boot::boot_at`], which
//! maps the slot at `0xA000_0000`. Both slots hold the same kind of image,
//! linked to run from there, so an update is the firmware as built, with no
//! header and no relocation.
//!
//! # Flash layout
//!
//! | Offset | Size | Contents |
//! |---|---|---|
//! | `0x000000` | 56 KiB | Boot header and bootloader, up to [`BOOTLOADER_END`] |
//! | `0x00E000` | 2 × 4 KiB | otadata records, [`OTADATA`] |
//! | `0x010000` | [`SLOT_SIZE`] | Slot A, which a USB flash writes |
//! | `0x200000` | [`SLOT_SIZE`] | Slot B |
//! | `0x3FF000` | 4 KiB | ssh-stamp config, owned by the firmware |
//!
//! # Updates
//!
//! The firmware writes an update into the slot it is not running from, then
//! [`commit`]s it: a new record, with a higher sequence number, in the
//! otadata sector that does not hold the running image's record. Each record
//! holds the slot, the image length and its SHA-256.
//!
//! On the next boot, [`select`] takes the newest record that is not rejected:
//!
//! - confirmed: boot it;
//! - new: check its hash, mark it on trial and boot it, or reject it;
//! - on trial already: the image booted once and never confirmed, so reject
//!   it and fall back to the record before it.
//!
//! The firmware [`confirm`]s itself once it is up. Without any record, slot A
//! boots: that is the image a USB flash wrote.
//!
//! A trial image that hangs instead of resetting would never be rolled back,
//! so the bootloader starts it with the watchdog armed for
//! [`TRIAL_TIMEOUT_MS`], and the firmware disarms it once confirmed.
//!
//! Marking a record on trial, confirmed or rejected programs a word from
//! erased to zero, with no erase, so a power cut cannot lose a record. A
//! power cut while a record is being written leaves it failing its check,
//! and the record before it still stands.

#![no_std]

use embedded_storage::nor_flash::{NorFlash, ReadNorFlash};
use sha2::{Digest, Sha256};

/// Where the bootloader's region ends and the otadata begins.
pub const BOOTLOADER_END: u32 = 0xE000;
/// The two otadata sectors.
pub const OTADATA: [u32; 2] = [0xE000, 0xF000];
/// The bytes a slot can hold.
pub const SLOT_SIZE: u32 = 0x1F_0000;

/// How long a trial image has to confirm itself before the watchdog resets
/// the chip, and the bootloader rolls it back: ample for USB, Wi-Fi and
/// DHCP, and within the watchdog's 16-bit count of 1 kHz ticks.
pub const TRIAL_TIMEOUT_MS: u16 = 60_000;

/// The erase size of the BL616's flash.
const SECTOR: u32 = 4096;

/// A firmware slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    A,
    B,
}

impl Slot {
    /// Where the slot starts in flash.
    #[must_use]
    pub const fn offset(self) -> u32 {
        match self {
            Slot::A => 0x1_0000,
            Slot::B => 0x20_0000,
        }
    }

    /// The slot starting at `offset`, the running image's
    /// [`bl_hal::boot::image_offset`].
    #[must_use]
    pub fn at(offset: u32) -> Option<Slot> {
        [Slot::A, Slot::B]
            .into_iter()
            .find(|slot| slot.offset() == offset)
    }

    /// The other slot, where an update goes.
    #[must_use]
    pub const fn other(self) -> Slot {
        match self {
            Slot::A => Slot::B,
            Slot::B => Slot::A,
        }
    }

    const fn index(self) -> u32 {
        match self {
            Slot::A => 0,
            Slot::B => 1,
        }
    }
}

/// An otadata record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    /// Higher is newer.
    pub seq: u32,
    pub slot: Slot,
    /// The image's length in bytes, from the slot's start.
    pub len: u32,
    pub sha256: [u8; 32],
    /// The bootloader has started it once.
    pub on_trial: bool,
    /// It came up and confirmed itself.
    pub confirmed: bool,
    /// It failed its hash check, or never confirmed itself.
    pub rejected: bool,
    /// The otadata sector it is in.
    sector: u32,
}

const MAGIC: [u8; 4] = *b"SSOT";
/// Magic, sequence, slot, length, SHA-256: what the check covers.
const BODY_LEN: usize = 48;
/// The body and its check, written in one go.
const HEADER_LEN: usize = BODY_LEN + 4;
/// The flags, after the header, each programmed from erased to zero.
const ON_TRIAL: u32 = 64;
const CONFIRMED: u32 = 68;
const REJECTED: u32 = 72;
const RECORD_LEN: usize = 76;
const ERASED: u32 = u32::MAX;

/// The first four bytes of the body's SHA-256: enough to tell a whole
/// record from a torn or blank one.
fn check(body: &[u8]) -> [u8; 4] {
    let hash = Sha256::digest(body);
    [hash[0], hash[1], hash[2], hash[3]]
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// The record in `sector`, if it holds a whole one.
fn read_record<F: ReadNorFlash>(flash: &mut F, sector: u32) -> Result<Option<Record>, F::Error> {
    let mut raw = [0u8; RECORD_LEN];
    flash.read(sector, &mut raw)?;
    if raw[..4] != MAGIC || raw[BODY_LEN..HEADER_LEN] != check(&raw[..BODY_LEN]) {
        return Ok(None);
    }
    let slot = match le32(&raw, 8) {
        0 => Slot::A,
        1 => Slot::B,
        _ => return Ok(None),
    };
    let len = le32(&raw, 12);
    if len == 0 || len > SLOT_SIZE {
        return Ok(None);
    }
    let mut sha256 = [0u8; 32];
    sha256.copy_from_slice(&raw[16..BODY_LEN]);
    let set = |at: u32| le32(&raw, at as usize) != ERASED;
    Ok(Some(Record {
        seq: le32(&raw, 4),
        slot,
        len,
        sha256,
        on_trial: set(ON_TRIAL),
        confirmed: set(CONFIRMED),
        rejected: set(REJECTED),
        sector,
    }))
}

/// Both otadata sectors' records.
///
/// # Errors
///
/// When the flash cannot be read.
pub fn records<F: ReadNorFlash>(flash: &mut F) -> Result<[Option<Record>; 2], F::Error> {
    Ok([
        read_record(flash, OTADATA[0])?,
        read_record(flash, OTADATA[1])?,
    ])
}

/// The newest record that is not rejected.
///
/// # Errors
///
/// When the flash cannot be read.
pub fn active<F: ReadNorFlash>(flash: &mut F) -> Result<Option<Record>, F::Error> {
    Ok(records(flash)?
        .into_iter()
        .flatten()
        .filter(|record| !record.rejected)
        .max_by_key(|record| record.seq))
}

/// Set one of a record's flags.
fn flag<F: NorFlash>(flash: &mut F, record: &Record, which: u32) -> Result<(), F::Error> {
    flash.write(record.sector + which, &0u32.to_le_bytes())
}

/// How much of a slot is hashed per read.
const CHUNK: u32 = 1024;

/// The SHA-256 of the first `len` bytes of `slot`.
fn slot_sha256<F: ReadNorFlash>(flash: &mut F, slot: Slot, len: u32) -> Result<[u8; 32], F::Error> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; CHUNK as usize];
    let mut at = 0;
    while at < len {
        let n = (len - at).min(CHUNK);
        let chunk = &mut buf[..n as usize];
        flash.read(slot.offset() + at, chunk)?;
        hasher.update(&*chunk);
        at += n;
    }
    Ok(hasher.finalize().into())
}

/// What the bootloader starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Boot {
    pub slot: Slot,
    /// The image is on trial: start it with the watchdog armed.
    pub trial: bool,
}

/// Pick the slot to boot, updating the records on the way: a new image is
/// checked and put on trial, and an image that failed its check or its trial
/// is rejected. Slot A boots when no record stands.
///
/// # Errors
///
/// When the flash cannot be read or written.
pub fn select<F: NorFlash>(flash: &mut F) -> Result<Boot, F::Error> {
    // Each pass rejects a record, and there are two.
    for _ in 0..3 {
        let Some(record) = active(flash)? else {
            break;
        };
        if record.confirmed {
            return Ok(Boot {
                slot: record.slot,
                trial: false,
            });
        }
        if record.on_trial || slot_sha256(flash, record.slot, record.len)? != record.sha256 {
            flag(flash, &record, REJECTED)?;
            continue;
        }
        flag(flash, &record, ON_TRIAL)?;
        return Ok(Boot {
            slot: record.slot,
            trial: true,
        });
    }
    Ok(Boot {
        slot: Slot::A,
        trial: false,
    })
}

/// Why an update cannot be committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitError<E> {
    /// The image is empty or does not fit its slot.
    Length,
    /// The flash failed.
    Flash(E),
}

impl<E> From<E> for CommitError<E> {
    fn from(e: E) -> Self {
        CommitError::Flash(e)
    }
}

/// Make the first `len` bytes of `slot` the image to try on the next boot.
///
/// The record goes into the otadata sector that does not hold the active
/// record, so the image running now stays the fallback.
///
/// # Errors
///
/// [`CommitError::Length`] for an image that does not fit its slot, or
/// [`CommitError::Flash`].
pub fn commit<F: NorFlash>(
    flash: &mut F,
    slot: Slot,
    len: u32,
) -> Result<(), CommitError<F::Error>> {
    if len == 0 || len > SLOT_SIZE {
        return Err(CommitError::Length);
    }
    let sha256 = slot_sha256(flash, slot, len)?;
    let records = records(flash)?;
    let seq = records
        .iter()
        .flatten()
        .map(|r| r.seq)
        .max()
        .map_or(1, |seq| seq + 1);
    let sector = match (active(flash)?, records) {
        (Some(active), _) => {
            if active.sector == OTADATA[0] {
                OTADATA[1]
            } else {
                OTADATA[0]
            }
        }
        (None, [None, _]) => OTADATA[0],
        (None, [_, None]) => OTADATA[1],
        (None, [Some(a), Some(b)]) => {
            if a.seq <= b.seq {
                a.sector
            } else {
                b.sector
            }
        }
    };
    let mut header = [0u8; HEADER_LEN];
    header[..4].copy_from_slice(&MAGIC);
    header[4..8].copy_from_slice(&seq.to_le_bytes());
    header[8..12].copy_from_slice(&slot.index().to_le_bytes());
    header[12..16].copy_from_slice(&len.to_le_bytes());
    header[16..BODY_LEN].copy_from_slice(&sha256);
    let check = check(&header[..BODY_LEN]);
    header[BODY_LEN..].copy_from_slice(&check);
    flash.erase(sector, sector + SECTOR)?;
    flash.write(sector, &header)?;
    Ok(())
}

/// Confirm the image running from `running`, if it is on trial, so later
/// boots keep it. Returns whether it was on trial.
///
/// # Errors
///
/// When the flash cannot be read or written.
pub fn confirm<F: NorFlash>(flash: &mut F, running: Slot) -> Result<bool, F::Error> {
    match active(flash)? {
        Some(record) if record.slot == running && !record.confirmed => {
            flag(flash, &record, CONFIRMED)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Whether an update may be written while `running` runs: not while the
/// running image is still on trial, as the other slot is its fallback.
///
/// # Errors
///
/// When the flash cannot be read.
pub fn may_update<F: ReadNorFlash>(flash: &mut F, running: Slot) -> Result<bool, F::Error> {
    Ok(match active(flash)? {
        Some(record) => record.slot != running || record.confirmed,
        None => true,
    })
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use core::convert::Infallible;
    use embedded_storage::nor_flash::ErrorType;
    use std::vec;
    use std::vec::Vec;

    /// NOR flash in memory: programming only clears bits.
    struct Mem(Vec<u8>);

    impl Mem {
        fn new() -> Self {
            Mem(vec![0xFF; 4 * 1024 * 1024])
        }

        /// Put an image of `len` bytes into `slot`, returning it.
        fn image(&mut self, slot: Slot, len: usize, fill: u8) {
            let at = slot.offset() as usize;
            self.0[at..at + len].fill(fill);
        }
    }

    impl ErrorType for Mem {
        type Error = Infallible;
    }

    impl ReadNorFlash for Mem {
        const READ_SIZE: usize = 1;
        fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Infallible> {
            let at = offset as usize;
            bytes.copy_from_slice(&self.0[at..at + bytes.len()]);
            Ok(())
        }
        fn capacity(&self) -> usize {
            self.0.len()
        }
    }

    impl NorFlash for Mem {
        const WRITE_SIZE: usize = 1;
        const ERASE_SIZE: usize = SECTOR as usize;
        fn erase(&mut self, from: u32, to: u32) -> Result<(), Infallible> {
            assert!(from % SECTOR == 0 && to % SECTOR == 0);
            self.0[from as usize..to as usize].fill(0xFF);
            Ok(())
        }
        fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Infallible> {
            let at = offset as usize;
            for (cell, b) in self.0[at..at + bytes.len()].iter_mut().zip(bytes) {
                *cell &= b;
            }
            Ok(())
        }
    }

    fn slot(mem: &mut Mem) -> Result<Slot, Infallible> {
        select(mem).map(|boot| boot.slot)
    }

    #[test]
    fn only_a_new_image_boots_on_trial() {
        let mut mem = Mem::new();
        assert_eq!(select(&mut mem).map(|b| b.trial), Ok(false));
        mem.image(Slot::B, 100, 1);
        commit(&mut mem, Slot::B, 100).unwrap();
        assert_eq!(
            select(&mut mem),
            Ok(Boot {
                slot: Slot::B,
                trial: true
            })
        );
        confirm(&mut mem, Slot::B).unwrap();
        assert_eq!(select(&mut mem).map(|b| b.trial), Ok(false));
    }

    #[test]
    fn blank_otadata_boots_slot_a() {
        let mut mem = Mem::new();
        assert_eq!(slot(&mut mem), Ok(Slot::A));
    }

    #[test]
    fn an_update_boots_on_trial_and_stays_once_confirmed() {
        let mut mem = Mem::new();
        mem.image(Slot::B, 5000, 0x42);
        commit(&mut mem, Slot::B, 5000).unwrap();
        assert_eq!(slot(&mut mem), Ok(Slot::B));
        assert!(active(&mut mem).unwrap().unwrap().on_trial);
        assert!(!may_update(&mut mem, Slot::B).unwrap());
        assert_eq!(confirm(&mut mem, Slot::B), Ok(true));
        assert_eq!(confirm(&mut mem, Slot::B), Ok(false));
        assert!(may_update(&mut mem, Slot::B).unwrap());
        assert_eq!(slot(&mut mem), Ok(Slot::B));
        assert_eq!(slot(&mut mem), Ok(Slot::B));
    }

    #[test]
    fn an_unconfirmed_update_rolls_back() {
        let mut mem = Mem::new();
        mem.image(Slot::B, 100, 1);
        commit(&mut mem, Slot::B, 100).unwrap();
        assert_eq!(slot(&mut mem), Ok(Slot::B));
        // Reset without confirming.
        assert_eq!(slot(&mut mem), Ok(Slot::A));
        assert!(records(&mut mem).unwrap()[0].unwrap().rejected);
        assert_eq!(slot(&mut mem), Ok(Slot::A));
    }

    #[test]
    fn a_corrupted_update_is_never_booted() {
        let mut mem = Mem::new();
        mem.image(Slot::B, 100, 1);
        commit(&mut mem, Slot::B, 100).unwrap();
        mem.0[Slot::B.offset() as usize + 7] = 0;
        assert_eq!(slot(&mut mem), Ok(Slot::A));
    }

    #[test]
    fn a_failed_second_update_falls_back_to_the_first() {
        let mut mem = Mem::new();
        mem.image(Slot::B, 100, 1);
        commit(&mut mem, Slot::B, 100).unwrap();
        assert_eq!(slot(&mut mem), Ok(Slot::B));
        confirm(&mut mem, Slot::B).unwrap();

        // Running from B, the next update goes to A, in the other sector.
        mem.image(Slot::A, 200, 2);
        commit(&mut mem, Slot::A, 200).unwrap();
        let [first, second] = records(&mut mem).unwrap();
        assert_eq!((first.unwrap().seq, second.unwrap().seq), (1, 2));
        assert_eq!(slot(&mut mem), Ok(Slot::A));
        assert_eq!(slot(&mut mem), Ok(Slot::B));

        // A third update replaces the rejected record, not B's.
        mem.image(Slot::A, 300, 3);
        commit(&mut mem, Slot::A, 300).unwrap();
        let [first, second] = records(&mut mem).unwrap();
        assert_eq!((first.unwrap().seq, second.unwrap().seq), (1, 3));
        assert_eq!(slot(&mut mem), Ok(Slot::A));
    }

    #[test]
    fn a_torn_record_is_ignored() {
        let mut mem = Mem::new();
        mem.image(Slot::B, 100, 1);
        commit(&mut mem, Slot::B, 100).unwrap();
        mem.0[OTADATA[0] as usize + 20] ^= 0xFF;
        assert_eq!(active(&mut mem), Ok(None));
        assert_eq!(slot(&mut mem), Ok(Slot::A));
    }

    #[test]
    fn commit_refuses_images_that_do_not_fit() {
        let mut mem = Mem::new();
        assert_eq!(commit(&mut mem, Slot::B, 0), Err(CommitError::Length));
        assert_eq!(
            commit(&mut mem, Slot::B, SLOT_SIZE + 1),
            Err(CommitError::Length)
        );
    }

    #[test]
    fn slots_follow_the_layout() {
        assert_eq!(Slot::at(0x1_0000), Some(Slot::A));
        assert_eq!(Slot::at(0x1000), None);
        assert!(OTADATA[1] + SECTOR <= Slot::A.offset());
        assert!(Slot::A.offset() + SLOT_SIZE <= Slot::B.offset());
        assert!(Slot::B.offset() + SLOT_SIZE <= 0x3F_F000);
    }
}
