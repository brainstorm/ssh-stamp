// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Flash and erase Baochip boards through boot1, the chip's second-stage
//! bootloader, which offers a console on a USB serial port.

use anyhow::{Context as _, Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serial2::SerialPort;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// The USB ID of boot1's console.
const BOOT1_USB_ID: (u16, u16) = (0x1d50, 0x6196);
/// Bytes in each block, as boot1's own tools send them.
const BLOCK: usize = 256;
/// The UF2 family boot1 accepts.
const UF2_FAMILY: u32 = 0xa7d7_6373;

/// The port of the board waiting in boot1.
fn find_port() -> Result<PathBuf> {
    bflb_isp::ports_of(BOOT1_USB_ID).into_iter().next().context(
        "no board in boot1: hold PROG while plugging it in, or press reset if bootwait is on",
    )
}

/// The cargo runner that signs and flashes the firmware, then starts it.
pub fn runner() -> Result<String> {
    let port = find_port()?;
    Ok(format!("baoflash flash --port {}", port.display()))
}

/// A UF2 block that writes `data` at `address`.
fn uf2_block(address: u32, data: &[u8; BLOCK]) -> [u8; 512] {
    let mut block = [0; 512];
    let header = [
        0x0A32_4655,
        0x9E5D_5157,
        0x2000, // a family ID is present
        address,
        256, // the payload, `BLOCK` bytes
        0,
        1,
        UF2_FAMILY,
    ];
    for (field, value) in block.as_chunks_mut::<4>().0.iter_mut().zip(header) {
        *field = u32::to_le_bytes(value);
    }
    block[32..32 + BLOCK].copy_from_slice(data);
    block[508..].copy_from_slice(&u32::to_le_bytes(0x0AB1_6F30));
    block
}

fn open(port: Option<&str>) -> Result<SerialPort> {
    let path = port.map_or_else(find_port, |port| Ok(port.into()))?;
    let mut port = SerialPort::open(&path, 1_000_000)
        .with_context(|| format!("opening {}", path.display()))?;
    port.set_read_timeout(Duration::from_millis(100))?;
    Ok(port)
}

/// Send a console command and wait until the output has `reply` in it.
fn command(port: &SerialPort, line: &str, reply: &str) -> Result<()> {
    port.write_all(line.as_bytes())?;
    port.write_all(b"\r")?;
    let mut output = Vec::new();
    let mut buf = [0; 1024];
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        match port.read(&mut buf) {
            Ok(n) => output.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == io::ErrorKind::TimedOut => {}
            Err(e) => return Err(e.into()),
        }
        if String::from_utf8_lossy(&output).contains(reply) {
            return Ok(());
        }
    }
    bail!("boot1 did not answer `{reply}`")
}

/// Fill `start..end` of the chip's storage with `0xFF`, a block at a time, so
/// up to the end of the block `end` is in.
pub fn erase(start: u32, end: u32, port: Option<&str>) -> Result<()> {
    let port = open(port)?;
    for address in (start..end).step_by(BLOCK) {
        let block = STANDARD.encode(uf2_block(address, &[0xFF; BLOCK]));
        command(
            &port,
            &format!("uf2 {block}"),
            &format!("Wrote {BLOCK} to 0x{address:x}"),
        )?;
    }
    Ok(())
}

/// Leave boot1 and start the firmware.
pub fn boot(port: Option<&str>) -> Result<()> {
    open(port)?.write_all(b"boot\r")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uf2_blocks_are_well_formed() {
        let block = uf2_block(0x6016_0000, &[0xFF; BLOCK]);
        let word = |at: usize| u32::from_le_bytes(block[at..at + 4].try_into().unwrap());
        assert_eq!(
            (word(0), word(4), word(508)),
            (0x0A32_4655, 0x9E5D_5157, 0x0AB1_6F30)
        );
        assert_eq!(
            (word(12), word(16), word(28)),
            (0x6016_0000, 256, UF2_FAMILY)
        );
        assert!(block[32..32 + BLOCK].iter().all(|&b| b == 0xFF));
        assert!(block[32 + BLOCK..508].iter().all(|&b| b == 0));
    }
}
