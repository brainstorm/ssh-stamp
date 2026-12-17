// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Flash, erase and follow Bouffalo boards with [`bflb_isp`].

use anyhow::Context as _;
use bflb_isp::{image, isp};
use std::fs;
use std::io;
use std::path::Path;

/// `embassy-usb-logger`'s default USB ID, which the firmware logs on.
const LOGGER_USB_ID: (u16, u16) = (0xc0de, 0xcafe);

/// Connect to the boot ROM on `port`, or the first one found, and report the
/// chip.
fn connect(port: Option<&Path>) -> anyhow::Result<isp::Isp<serial2::SerialPort>> {
    let isp =
        isp::Isp::connect(bflb_isp::open_isp(port)?).context("connecting to the BL616 boot ROM")?;
    let info = isp.info();
    let mac = info.mac.map(|b| format!("{b:02x}")).join(":");
    eprintln!(
        "BL616 ROM v{}, MAC {mac}, flash {:06x} ({} KiB)",
        info.rom_version,
        isp.jedec_id(),
        isp.capacity() / 1024
    );
    Ok(isp)
}

/// Write the bootloader behind its boot header at offset 0, clear the
/// update records so the bootloader starts slot A, write the `firmware` into
/// slot A at `slot`, verify everything and reset into it. The config sector,
/// past both slots, is left alone.
///
/// # Errors
///
/// When an ELF cannot be packed, the bootloader would reach the update
/// records, or the boot ROM fails.
pub fn flash_board(
    firmware: &Path,
    bootloader: &Path,
    otadata: (u32, u32),
    slot: u32,
    port: Option<&Path>,
) -> anyhow::Result<()> {
    let read = |path: &Path| fs::read(path).with_context(|| format!("reading {}", path.display()));
    let boot = image::pack_elf(&read(bootloader)?)
        .with_context(|| format!("packing {}", bootloader.display()))?;
    let app = image::flatten_elf(&read(firmware)?)
        .with_context(|| format!("reading the image in {}", firmware.display()))?;
    anyhow::ensure!(
        boot.len() <= otadata.0 as usize,
        "the bootloader ({} bytes) reaches the update records at {:#x}",
        boot.len(),
        otadata.0
    );

    let mut isp = connect(port)?;
    isp.flash(0, &boot, |_| {})?;
    eprintln!("bootloader: {} bytes at 0x0, verified", boot.len());
    isp.erase(otadata.0, otadata.1)?;
    eprintln!("update records cleared");
    let total = app.len();
    let mut shown = 0;
    isp.flash(slot, &app, |done| {
        let percent = done * 100 / total;
        if percent >= shown + 10 || done == total {
            shown = percent;
            eprintln!("  wrote {done} of {total} bytes ({percent}%)");
        }
    })?;
    eprintln!("firmware: {total} bytes at {slot:#x}, verified; resetting");
    isp.reset()?;
    Ok(())
}

/// Erase `start..end` of flash through the boot ROM and reset the board.
///
/// # Errors
///
/// When the boot ROM fails.
pub fn erase(start: u32, end: u32, port: Option<&Path>) -> anyhow::Result<()> {
    let mut isp = connect(port)?;
    isp.erase(start, end)?;
    eprintln!("erased {start:#x}..{end:#x}, resetting");
    isp.reset()?;
    Ok(())
}

/// Print the firmware's USB log until interrupted, following the board
/// through resets.
///
/// # Errors
///
/// When stdout cannot be written.
pub fn monitor() -> anyhow::Result<()> {
    use std::io::Write as _;
    use std::time::{Duration, Instant};

    eprintln!("waiting for the USB log, Ctrl-C to quit");
    let mut stdout = io::stdout();
    let mut last_seen = Instant::now();
    loop {
        let Some(path) = bflb_isp::ports_of(LOGGER_USB_ID).into_iter().next() else {
            if last_seen.elapsed() > Duration::from_secs(15) {
                eprintln!("still no USB log: is the firmware running?");
                last_seen = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        // udev may not have granted access yet right after enumeration.
        let Ok(mut port) = serial2::SerialPort::open(&path, 115_200) else {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        port.set_read_timeout(Duration::from_millis(200))?;
        let mut buf = [0u8; 4096];
        loop {
            match port.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    stdout.write_all(&buf[..n])?;
                    stdout.flush()?;
                }
                Err(e) if e.kind() == io::ErrorKind::TimedOut => {}
                Err(_) => {
                    eprintln!("\n[disconnected]");
                    break;
                }
            }
        }
        last_seen = Instant::now();
    }
}
