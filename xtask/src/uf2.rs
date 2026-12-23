// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Converts a firmware ELF to UF2, the format the RP2350's USB bootloader
//! takes by drag and drop.
//!
//! See: <https://github.com/microsoft/uf2>

use anyhow::{Context, Result, bail};
use object::LittleEndian;
use object::elf::{FileHeader32, PT_LOAD};
use object::read::elf::{ElfFile, ProgramHeader};
use std::collections::BTreeMap;

const MAGIC_START_0: u32 = 0x0A32_4655;
const MAGIC_START_1: u32 = 0x9E5D_5157;
const MAGIC_END: u32 = 0x0AB1_6F30;
/// The family ID field holds a family ID, rather than a file size.
const FLAG_FAMILY_ID: u32 = 0x2000;
/// Secure Arm images for the RP2350. Its boot ROM ignores other families,
/// the RP2040's included.
const RP2350_ARM_S: u32 = 0xE48B_FF59;

/// Flash bytes per block: one flash page.
const PAGE: usize = 256;
/// The size of a block's data field, of which only [`PAGE`] bytes are used.
const DATA: usize = 476;

/// The UF2 image for the RP2350 firmware in `elf`.
pub fn from_elf(elf: &[u8]) -> Result<Vec<u8>> {
    let file = ElfFile::<FileHeader32<LittleEndian>>::parse(elf).context("parsing the ELF")?;

    // Load addresses, not the run-time ones: `.data` is stored in flash and
    // copied to RAM at startup.
    let mut segments = Vec::new();
    for header in file.elf_program_headers() {
        if header.p_type(LittleEndian) != PT_LOAD {
            continue;
        }
        let data = header
            .data(LittleEndian, elf)
            .ok()
            .context("a segment is outside the ELF")?;
        segments.push((header.p_paddr(LittleEndian), data));
    }

    encode(&segments)
}

/// Encodes `(load address, bytes)` segments, one block per flash page.
fn encode(segments: &[(u32, &[u8])]) -> Result<Vec<u8>> {
    let mut pages: BTreeMap<u32, [u8; PAGE]> = BTreeMap::new();
    for &(start, data) in segments {
        for (addr, &byte) in (start..).zip(data) {
            let offset = addr as usize % PAGE;
            let page = addr - u32::try_from(offset)?;
            pages.entry(page).or_insert([0; PAGE])[offset] = byte;
        }
    }
    if pages.is_empty() {
        bail!("the ELF has nothing to load");
    }

    let total = u32::try_from(pages.len())?;
    let mut out = Vec::new();
    for (number, (address, page)) in (0u32..).zip(&pages) {
        for word in [
            MAGIC_START_0,
            MAGIC_START_1,
            FLAG_FAMILY_ID,
            *address,
            u32::try_from(PAGE)?,
            number,
            total,
            RP2350_ARM_S,
        ] {
            out.extend(word.to_le_bytes());
        }
        out.extend(page);
        out.extend([0; DATA - PAGE]);
        out.extend(MAGIC_END.to_le_bytes());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(block: &[u8], index: usize) -> u32 {
        u32::from_le_bytes(block[index * 4..][..4].try_into().unwrap())
    }

    #[test]
    fn segments_become_numbered_pages() {
        // The second segment starts mid-page, right after the first, and runs
        // into the next page.
        let first = [0xAA; 0x10];
        let second = [0xBB; 0x100];
        let uf2 = encode(&[(0x1000_0000, &first), (0x1000_0010, &second)]).unwrap();

        let blocks: Vec<_> = uf2.chunks(512).collect();
        assert_eq!(blocks.len(), 2);
        for (number, block) in (0u32..).zip(&blocks) {
            assert_eq!(block.len(), 512);
            assert_eq!(word(block, 0), MAGIC_START_0);
            assert_eq!(word(block, 1), MAGIC_START_1);
            assert_eq!(word(block, 3), 0x1000_0000 + number * 0x100);
            assert_eq!(word(block, 5), number);
            assert_eq!(word(block, 6), 2);
            assert_eq!(word(block, 7), RP2350_ARM_S);
            assert_eq!(word(block, 127), MAGIC_END);
        }

        assert_eq!(blocks[0][32..][..0x10], [0xAA; 0x10]);
        assert_eq!(blocks[0][32..][0x10..0x100], [0xBB; 0xF0]);
        assert_eq!(blocks[1][32..][..0x10], [0xBB; 0x10]);
        assert_eq!(blocks[1][32..][0x10..0x100], [0; 0xF0]);
    }

    #[test]
    fn nothing_to_load_is_an_error() {
        assert!(encode(&[]).is_err());
    }
}
