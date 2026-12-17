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

/// Pack the firmware `elf`, write it at flash offset 0 through the boot ROM,
/// verify it and reset into it. Flash past the image, the config sector
/// included, is left alone.
///
/// # Errors
///
/// When the ELF cannot be packed or the boot ROM fails.
pub fn flash_elf(elf: &Path, port: Option<&Path>) -> anyhow::Result<()> {
    let data = fs::read(elf).with_context(|| format!("reading {}", elf.display()))?;
    let image = image::pack_elf(&data).with_context(|| format!("packing {}", elf.display()))?;
    let mut isp = connect(port)?;
    let total = image.len();
    let mut shown = 0;
    isp.flash(0, &image, |done| {
        let percent = done * 100 / total;
        if percent >= shown + 10 || done == total {
            shown = percent;
            eprintln!("  wrote {done} of {total} bytes ({percent}%)");
        }
    })?;
    eprintln!("verified {total} bytes, resetting");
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
