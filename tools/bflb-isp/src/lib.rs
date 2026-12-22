// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Flash Bouffalo BL616 boards over USB, without vendor tools.
//!
//! [`image`] packs a firmware ELF linked to run from flash into the image the
//! boot ROM boots, and [`isp`] writes it through the boot ROM's ISP mode.
//!
//! ```no_run
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let elf = std::fs::read("firmware")?;
//! let image = bflb_isp::image::pack_elf(&elf)?;
//! let mut isp = bflb_isp::isp::Isp::connect(bflb_isp::open_isp(None)?)?;
//! isp.flash(0, &image, |_| {})?;
//! isp.reset()?;
//! # Ok(())
//! # }
//! ```

pub mod image;
pub mod isp;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The boot ROM's ISP mode on USB.
pub const ISP_USB_ID: (u16, u16) = (0x349b, 0x6160);

/// The serial ports of the USB device `id` (vendor, product), from Linux's
/// sysfs; empty elsewhere.
#[must_use]
pub fn ports_of(id: (u16, u16)) -> Vec<PathBuf> {
    let Ok(ttys) = fs::read_dir("/sys/class/tty") else {
        return Vec::new();
    };
    let mut ports: Vec<PathBuf> = ttys
        .filter_map(Result::ok)
        .filter(|tty| {
            // `device` is the USB interface; its parent is the device.
            let device = tty.path().join("device/..");
            let read = |name| {
                fs::read_to_string(device.join(name))
                    .ok()
                    .and_then(|hex| u16::from_str_radix(hex.trim(), 16).ok())
            };
            read("idVendor") == Some(id.0) && read("idProduct") == Some(id.1)
        })
        .map(|tty| Path::new("/dev").join(tty.file_name()))
        .collect();
    ports.sort();
    ports
}

/// Open `port`, or the first boot ROM in ISP mode on USB.
///
/// # Errors
///
/// When no port is found or it cannot be opened.
pub fn open_isp(port: Option<&Path>) -> io::Result<serial2::SerialPort> {
    let path = match port {
        Some(path) => path.to_path_buf(),
        None => ports_of(ISP_USB_ID).into_iter().next().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "no BL616 in ISP mode found: hold BOOT while plugging the board in, or pass --port",
            )
        })?,
    };
    // The ROM's USB serial port ignores the line rate; the vendor tool's is used.
    serial2::SerialPort::open(path, 2_000_000)
}
