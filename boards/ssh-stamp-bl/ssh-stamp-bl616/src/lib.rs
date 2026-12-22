// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! ssh-stamp on the Bouffalo BL616, over [`bl_hal`].
//!
//! Everything below `ssh-stamp-hal` is Rust: [`bl_hal`] drives the radio
//! (station and soft AP, WPA2 in software), flash, TRNG, UART and USB without
//! linking Bouffalo's wireless libraries or running `FreeRTOS`. The firmware
//! runs in place from flash and logs over the BL616's own USB port.
//!
//! # What owns what
//!
//! [`bl_hal`] provides the embassy time driver (the E907 machine timer), the
//! `critical-section` implementation and the interrupt table. The binary owns
//! the global allocator and the executor.

#![no_std]
#![forbid(unsafe_code)]

pub mod flash;
pub mod network;
pub mod platform;
pub mod rng;
pub mod uart;

pub use network::Bl616Wifi;
pub use platform::{Bl616OtaWriter, Bl616Platform};
pub use uart::{Bl616Serial, UART_BUF, uart_task};

// The interrupts this port binds: Wi-Fi RX for the network runner, UART0 for
// the serial bridge and USB for the log console.
bl_hal::bind_interrupts!(pub struct Irqs {
    WIFI => bl_hal::wifi::InterruptHandler;
    UART0 => bl_hal::uart::InterruptHandler<bl_hal::peripherals::UART0>;
    USB => bl_hal::usb::InterruptHandler;
});
