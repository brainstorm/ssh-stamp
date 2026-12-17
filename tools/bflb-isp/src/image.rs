// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Flash images the BL616 boot ROM runs in place.
//!
//! The boot ROM reads a 256-byte boot header at flash offset 0, checks it and
//! the image's SHA-256, maps flash from [`IMAGE_OFFSET`] at [`XIP_BASE`] and
//! jumps there. [`pack_elf`] turns a firmware ELF linked for that address into
//! the bytes to write at offset 0.
//!
//! The header follows the SDK's `fw_header.c` defaults, as packed by
//! `bl-usb-load pack-flash` in [bl-hal](https://github.com/ArthurHeymans/bl-hal),
//! which this is derived from.

use object::Endianness;
use object::elf::{FileHeader32, PT_LOAD};
use object::read::elf::{FileHeader, ProgramHeader};
use sha2::{Digest, Sha256};

/// Where the boot ROM maps the image for execution in place.
pub const XIP_BASE: u32 = 0xA000_0000;
/// Flash offset of the image, after the header's 4 KiB sector.
pub const IMAGE_OFFSET: u32 = 0x1000;
/// The largest flash the BL616 maps, which bounds the image.
const MAX_FLASH: u32 = 16 * 1024 * 1024;

/// Why an ELF cannot be packed.
#[derive(Debug, thiserror::Error)]
pub enum ImageError {
    /// The file is not a little-endian 32-bit ELF.
    #[error("not a little-endian 32-bit ELF: {0}")]
    Elf(#[from] object::Error),
    /// A segment's bytes are not inside the file.
    #[error("a segment reaches past the end of the ELF")]
    Truncated,
    /// The entry point is not the start of the XIP window.
    #[error(
        "entry point {0:#010x} is not {XIP_BASE:#010x}: the ELF is not linked to run from flash"
    )]
    Entry(u32),
    /// No loadable segment lands in flash.
    #[error("no loadable segment is placed in flash")]
    Empty,
    /// Two segments claim the same flash bytes.
    #[error("segments overlap at {0:#010x}")]
    Overlap(u32),
    /// A segment reaches past the mappable flash.
    #[error("segment at {0:#010x} does not fit in flash")]
    TooLarge(u32),
}

/// The flash image for an ELF linked to run in place: boot header, padding to
/// [`IMAGE_OFFSET`] and the image, ready to write at flash offset 0.
///
/// # Errors
///
/// See [`ImageError`].
pub fn pack_elf(elf: &[u8]) -> Result<Vec<u8>, ImageError> {
    Ok(pack(&flatten_elf(elf)?))
}

/// The bytes of an ELF linked to run in place, as they sit in flash from the
/// start of the XIP window: what a second-stage bootloader's slot holds.
///
/// # Errors
///
/// See [`ImageError`].
pub fn flatten_elf(elf: &[u8]) -> Result<Vec<u8>, ImageError> {
    let header = FileHeader32::<Endianness>::parse(elf)?;
    let endian = header.endian()?;
    let entry = header.e_entry(endian);
    if entry != XIP_BASE {
        return Err(ImageError::Entry(entry));
    }
    let mut segments = Vec::new();
    for segment in header.program_headers(endian, elf)? {
        if segment.p_type(endian) != PT_LOAD {
            continue;
        }
        let data = segment
            .data(endian, elf)
            .map_err(|()| ImageError::Truncated)?;
        // Initialised data runs from RAM but is stored in flash: its load
        // address, not its run address, says where the bytes go.
        segments.push((segment.p_paddr(endian), data));
    }
    flatten(&segments)
}

/// Lay the flash-resident parts of `segments`, given as load address and
/// bytes, out as one image starting at [`XIP_BASE`], as `objcopy -O binary`
/// would.
///
/// # Errors
///
/// [`ImageError::Empty`], [`ImageError::Overlap`] or [`ImageError::TooLarge`].
pub fn flatten(segments: &[(u32, &[u8])]) -> Result<Vec<u8>, ImageError> {
    let mut parts: Vec<_> = segments
        .iter()
        .filter(|(addr, data)| !data.is_empty() && *addr >= XIP_BASE)
        .collect();
    parts.sort_by_key(|(addr, _)| *addr);
    if parts.is_empty() {
        return Err(ImageError::Empty);
    }
    let mut image = Vec::new();
    for (addr, data) in parts {
        let offset = (addr - XIP_BASE) as usize;
        let end = offset + data.len();
        if end > (MAX_FLASH - IMAGE_OFFSET) as usize {
            return Err(ImageError::TooLarge(*addr));
        }
        if offset < image.len() {
            return Err(ImageError::Overlap(*addr));
        }
        image.resize(offset, 0);
        image.extend_from_slice(data);
    }
    Ok(image)
}

/// Prepend the boot header to `image` and pad between them, padding the image
/// itself to the 16 bytes the boot ROM hashes in.
///
/// # Panics
///
/// If `image` is 4 GiB or more, which [`flatten`] never returns.
#[must_use]
pub fn pack(image: &[u8]) -> Vec<u8> {
    let mut image = image.to_vec();
    image.resize(image.len().next_multiple_of(16), 0xFF);
    let hash: [u8; 32] = Sha256::digest(&image).into();
    let len = u32::try_from(image.len()).expect("an image under 4 GiB");
    let mut out = boot_header(len, &hash).to_vec();
    out.resize(IMAGE_OFFSET as usize, 0xFF);
    out.extend_from_slice(&image);
    out
}

/// The SDK's default flash configuration: dual output reads, no wrap.
#[rustfmt::skip]
const FLASH_CFG: [u8; 84] = [
    0x11, 0x00, 0x01, 0x01, 0x66, 0x99, 0xFF, 0x03, 0x9F, 0x00, 0xB7, 0xE9, 0x04, 0x00,
    0x00, 0x01, // page size: 256
    0xC7, 0x20, 0x52, 0xD8, 0x06, 0x02, 0x32, 0x00, // erase and program commands
    0x0B, 0x01, 0x0B, 0x01, 0x3B, 0x01, 0xBB, 0x00, // fast and dual reads
    0x6B, 0x01, 0xEB, 0x02, 0xEB, 0x02, 0x02, 0x50, // quad reads and program
    0x00, 0x01, 0x00, 0x01, 0x01, 0x00, 0x02, 0x01, // status register bits
    0x02, 0x01, 0xAB, 0x01,                         // QE, power-down, busy
    0x05, 0x35, 0x00, 0x00,                         // read register commands
    0x01, 0x01, 0x00, 0x00,                         // write register commands
    0x38, 0xFF, 0x20, 0xF0,                         // QPI, continuous read
    0x77, 0x03, 0x02, 0x40,                         // burst wrap
    0x77, 0x03, 0x02, 0xF0,                         // burst wrap off
    0x2C, 0x01, 0xB0, 0x04, 0xB0, 0x04,             // 4K, 32K, 64K erase: 300, 1200, 1200 ms
    0x32, 0x00, 0x30, 0x75,                         // page program 50 ms, chip erase 30 s
    20, 0,                                          // power-down release delay, QE data
];

/// The CPU and bus clocks the boot ROM sets before jumping to the image.
const CLOCK_CFG: [u8; 12] = [
    0x07, 0x05, 0x00, 0x00, 0x03, 0x02, 0x01, 0x01, 0x00, 0x01, 0x00, 0x00,
];

/// The 256-byte boot header for an image of `len` bytes hashing to `hash`.
fn boot_header(len: u32, hash: &[u8; 32]) -> [u8; 256] {
    let mut h = [0u8; 256];
    let mut put = |at: usize, bytes: &[u8]| h[at..at + bytes.len()].copy_from_slice(bytes);
    put(0x00, b"BFNP");
    put(0x04, &1u32.to_le_bytes());
    put(0x08, b"FCFG");
    put(0x0C, &FLASH_CFG);
    put(0x60, &crc32fast::hash(&FLASH_CFG).to_le_bytes());
    put(0x64, b"PCFG");
    put(0x68, &CLOCK_CFG);
    put(0x74, &crc32fast::hash(&CLOCK_CFG).to_le_bytes());
    // One segment, CRC and hash checked, SHA-256, XIP from flash.
    let flags: u32 = (1 << 8)
        | (1 << 18)
        | (1 << 19)
        | (1 << 22)
        | (1 << 23)
        | (9 << 25)
        | (1 << 29)
        | (1 << 30);
    put(0x78, &flags.to_le_bytes());
    put(0x7C, &IMAGE_OFFSET.to_le_bytes());
    put(0x84, &len.to_le_bytes());
    put(0x88, hash);
    // CPU 0 enabled, booting at the XIP window.
    put(0xA8, &[1]);
    put(0xB0, &XIP_BASE.to_le_bytes());
    // Patch on read, as the SDK's default header carries.
    put(0xC8, &0x2000_0548u32.to_le_bytes());
    put(0xCC, &0x0100_0000u32.to_le_bytes());
    let crc = crc32fast::hash(&h[..0xFC]);
    h[0xFC..].copy_from_slice(&crc.to_le_bytes());
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read a little-endian `u32` at `at`.
    fn le32(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"))
    }

    /// Check that `image` starts with a boot header that is consistent with the
    /// image behind it, as the boot ROM would.
    fn verify(image: &[u8]) -> bool {
        let start = IMAGE_OFFSET as usize;
        if image.len() < start || &image[..4] != b"BFNP" {
            return false;
        }
        let len = le32(image, 0x84) as usize;
        image.len() == start + len
            && le32(image, 0xFC) == crc32fast::hash(&image[..0xFC])
            && le32(image, 0x60) == crc32fast::hash(&image[0x0C..0x60])
            && image[0x88..0xA8] == Sha256::digest(&image[start..])[..]
    }

    #[test]
    fn flatten_places_segments_by_load_address() {
        let text = [1u8, 2, 3, 4];
        let data = [9u8, 9];
        let ram = [7u8; 8];
        let image = flatten(&[
            (XIP_BASE + 8, &data[..]),
            (0x62FC_0400, &ram[..]),
            (XIP_BASE, &text[..]),
        ])
        .unwrap();
        assert_eq!(image, [1, 2, 3, 4, 0, 0, 0, 0, 9, 9]);
    }

    #[test]
    fn flatten_rejects_overlaps_and_nothing_in_flash() {
        let a = [0u8; 8];
        assert!(matches!(
            flatten(&[(XIP_BASE, &a[..]), (XIP_BASE + 4, &a[..])]),
            Err(ImageError::Overlap(_))
        ));
        assert!(matches!(
            flatten(&[(0x6000_0000, &a[..])]),
            Err(ImageError::Empty)
        ));
    }

    #[test]
    fn packed_image_carries_a_valid_header() {
        let packed = pack(&[0xAB; 100]);
        // Padded to 16 bytes with 0xFF.
        assert_eq!(packed.len(), IMAGE_OFFSET as usize + 112);
        assert_eq!(&packed[IMAGE_OFFSET as usize + 100..], [0xFF; 12]);
        assert_eq!(le32(&packed, 0x84), 112);
        assert_eq!(le32(&packed, 0xB0), XIP_BASE);
        assert!(verify(&packed));
    }

    #[test]
    fn verify_catches_a_corrupted_image() {
        let mut packed = pack(&[0x11; 64]);
        *packed.last_mut().unwrap() ^= 1;
        assert!(!verify(&packed));
    }
}
