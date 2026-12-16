// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Writing an image into an OTA slot as it streams in.
//!
//! The SFTP handler hands over chunks in order, back to back from offset 0,
//! at whatever offsets and lengths the client's packets give. NOR flash only
//! programs erased memory, a word at a time, so [`write_chunk`] erases each
//! sector the first time a chunk reaches it, and pads a chunk's partial
//! first and last words with `0xFF`, which leaves those bytes erased for the
//! neighbouring chunk to program.

use embedded_storage::nor_flash::{MultiwriteNorFlash, NorFlash};

/// Why [`write_chunk`] failed.
#[derive(Debug, PartialEq, Eq)]
pub enum WriteError<E> {
    /// The chunk does not fit in the slot.
    OutOfBounds,
    /// The flash's write size is above 16 bytes, which this does not pad.
    UnsupportedWriteSize,
    /// An erase or write failed.
    Flash(E),
}

/// Largest flash write size [`write_chunk`] pads partial words to.
const MAX_WRITE_SIZE: usize = 16;

/// Writes `data` at `offset` of a slot being filled front to back.
///
/// Erases the sectors whose first byte lies in `offset..offset + data.len()`
/// before programming, so a slot gets each sector erased exactly once when
/// chunks arrive in order and without gaps, starting at 0.
///
/// # Errors
/// See [`WriteError`].
pub fn write_chunk<F>(flash: &mut F, offset: u32, data: &[u8]) -> Result<(), WriteError<F::Error>>
where
    F: NorFlash + MultiwriteNorFlash,
{
    if F::WRITE_SIZE > MAX_WRITE_SIZE {
        return Err(WriteError::UnsupportedWriteSize);
    }
    let start = offset as usize;
    let end = start
        .checked_add(data.len())
        .filter(|&end| end <= flash.capacity())
        .ok_or(WriteError::OutOfBounds)?;
    if data.is_empty() {
        return Ok(());
    }

    // Sectors this chunk starts. One it only continues was erased by the
    // chunk that started it.
    let first_new = start.next_multiple_of(F::ERASE_SIZE);
    if first_new < end {
        let erase_end = end.next_multiple_of(F::ERASE_SIZE);
        flash
            .erase(to_u32(first_new)?, to_u32(erase_end)?)
            .map_err(WriteError::Flash)?;
    }

    let mut at = start;
    let mut data = data;

    // Leading partial word.
    let lead = at % F::WRITE_SIZE;
    if lead != 0 {
        let take = data.len().min(F::WRITE_SIZE - lead);
        let (head, rest) = data.split_at(take);
        write_padded(flash, at - lead, lead, head)?;
        at += take;
        data = rest;
    }

    // Whole words.
    let whole = data.len() - data.len() % F::WRITE_SIZE;
    let (body, tail) = data.split_at(whole);
    if !body.is_empty() {
        flash.write(to_u32(at)?, body).map_err(WriteError::Flash)?;
        at += whole;
    }

    // Trailing partial word.
    if !tail.is_empty() {
        write_padded(flash, at, 0, tail)?;
    }

    Ok(())
}

fn to_u32<E>(n: usize) -> Result<u32, WriteError<E>> {
    u32::try_from(n).map_err(|_| WriteError::OutOfBounds)
}

/// Programs the word at `word_at` with `bytes` placed `lead` bytes in, and
/// the rest `0xFF` so it stays erased.
fn write_padded<F: NorFlash>(
    flash: &mut F,
    word_at: usize,
    lead: usize,
    bytes: &[u8],
) -> Result<(), WriteError<F::Error>> {
    let mut buf = [0xFF; MAX_WRITE_SIZE];
    let word = &mut buf[..F::WRITE_SIZE];
    word[lead..lead + bytes.len()].copy_from_slice(bytes);
    flash
        .write(to_u32(word_at)?, word)
        .map_err(WriteError::Flash)
}

#[cfg(test)]
// Test fixtures index a 16 KiB mock with small constants.
#[allow(clippy::cast_possible_truncation)]
mod tests {
    use embedded_storage::nor_flash::{
        ErrorType, MultiwriteNorFlash, NorFlash, NorFlashErrorKind, ReadNorFlash,
    };

    use super::{WriteError, write_chunk};

    const SECTOR: usize = 4096;
    const SIZE: usize = 4 * SECTOR;

    /// NOR flash that refuses misaligned writes and erases, and programs by
    /// clearing bits as the real thing does.
    struct StrictNor {
        cells: Vec<u8>,
        erases: Vec<(u32, u32)>,
    }

    impl StrictNor {
        /// Starts out programmed with garbage, as a reused OTA slot would.
        fn dirty() -> Self {
            Self {
                cells: (0..SIZE).map(|i| (i * 7) as u8 & 0x5A).collect(),
                erases: Vec::new(),
            }
        }
    }

    impl ErrorType for StrictNor {
        type Error = NorFlashErrorKind;
    }

    impl ReadNorFlash for StrictNor {
        const READ_SIZE: usize = 1;

        fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Self::Error> {
            let start = offset as usize;
            bytes.copy_from_slice(&self.cells[start..start + bytes.len()]);
            Ok(())
        }

        fn capacity(&self) -> usize {
            SIZE
        }
    }

    impl NorFlash for StrictNor {
        const WRITE_SIZE: usize = 4;
        const ERASE_SIZE: usize = SECTOR;

        fn erase(&mut self, from: u32, to: u32) -> Result<(), Self::Error> {
            let (from, to) = (from as usize, to as usize);
            if from % SECTOR != 0 || to % SECTOR != 0 {
                return Err(NorFlashErrorKind::NotAligned);
            }
            if from > to || to > SIZE {
                return Err(NorFlashErrorKind::OutOfBounds);
            }
            self.cells[from..to].fill(0xFF);
            self.erases.push((from as u32, to as u32));
            Ok(())
        }

        fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Self::Error> {
            let start = offset as usize;
            if start % 4 != 0 || bytes.len() % 4 != 0 {
                return Err(NorFlashErrorKind::NotAligned);
            }
            let cells = self
                .cells
                .get_mut(start..start + bytes.len())
                .ok_or(NorFlashErrorKind::OutOfBounds)?;
            for (cell, &byte) in cells.iter_mut().zip(bytes) {
                // Programming only clears bits: 1s leave a cell as it was,
                // so a missed erase shows up as corrupted contents.
                *cell &= byte;
            }
            Ok(())
        }
    }

    impl MultiwriteNorFlash for StrictNor {}

    fn image(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 + i / 251) as u8).collect()
    }

    /// Writes `image` in the given chunk sizes, cycling, and checks the slot.
    fn stream(image: &[u8], chunks: &[usize]) -> StrictNor {
        let mut flash = StrictNor::dirty();
        let mut offset = 0;
        for &size in chunks.iter().cycle() {
            if offset == image.len() {
                break;
            }
            let end = (offset + size).min(image.len());
            write_chunk(&mut flash, offset as u32, &image[offset..end]).unwrap();
            offset = end;
        }
        assert_eq!(&flash.cells[..image.len()], image);
        flash
    }

    #[test]
    fn aligned_chunks() {
        stream(&image(3 * SECTOR), &[256]);
    }

    #[test]
    fn odd_chunks_cross_words_and_sectors() {
        stream(&image(3 * SECTOR + 123), &[1, 3, 5, 7, 4093, 13, 4099, 2]);
    }

    #[test]
    fn whole_image_in_one_chunk() {
        stream(&image(SIZE - 1), &[SIZE]);
    }

    #[test]
    fn each_sector_erased_once() {
        let flash = stream(&image(3 * SECTOR + 1), &[1000, 1]);
        let mut erased: Vec<u32> = flash
            .erases
            .iter()
            .flat_map(|&(from, to)| (from..to).step_by(SECTOR))
            .collect();
        erased.sort_unstable();
        assert_eq!(erased, [0, 4096, 8192, 12288]);
    }

    #[test]
    fn past_the_end_is_refused() {
        let mut flash = StrictNor::dirty();
        assert_eq!(
            write_chunk(&mut flash, (SIZE - 2) as u32, &[0; 3]),
            Err(WriteError::OutOfBounds)
        );
    }

    #[test]
    fn empty_chunk_is_a_no_op() {
        let mut flash = StrictNor::dirty();
        write_chunk(&mut flash, 5, &[]).unwrap();
        assert_eq!(flash.erases, []);
    }
}
