// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The bootloader: pick a slot from the otadata and start it.
//!
//! It runs behind the boot header the ROM checks, sets nothing up beyond what
//! reading flash needs, and leaves the rest to the firmware it starts. When
//! the flash or the records cannot be read, slot A boots, as on a board
//! fresh from a USB flash.

#![no_std]
#![no_main]

use bl_hal::flash::Flash;
use ssh_stamp_bl616_boot::{Slot, select};

#[riscv_rt::entry]
fn main() -> ! {
    // Hashing a new image runs in place from flash.
    bl_hal::cache::enable_icache();
    let p = bl_hal::init(bl_hal::Config::default());
    let slot = Flash::new_xip(p.FLASH)
        .ok()
        .and_then(|mut flash| select(&mut flash).ok())
        .unwrap_or(Slot::A);
    bl_hal::boot::boot_at(slot.offset())
}

/// Nothing here should panic; if it does, the USB-flashed slot is the safest
/// bet.
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    bl_hal::boot::boot_at(Slot::A.offset())
}
