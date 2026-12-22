// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! RP2350 port of `ssh-stamp`, for the `WIZnet` [W6300-EVB-Pico2].
//!
//! The network is wired Ethernet through the onboard W6300 (the `w6300` module),
//! addressed by DHCP or a static IPv4 (see [`ssh_stamp::ipv4`]).
//!
//! [W6300-EVB-Pico2]: https://docs.wiznet.io/Product/Chip/Ethernet/W6300/w6300-evb-pico2
//!
//! # Board pinout
//!
//! Pin numbers come from the `ssh-stamp-rp2350-boards` BSP crate: each PCB
//! is a `boards/*.toml`, and `build.rs` generates the `take_uart_pins!` /
//! `take_ethernet_pins!` / `select_board!` macros the binary uses. Nothing
//! in this crate hard-codes a GPIO number.
//!
//! For the W6300-EVB-Pico2 that resolves to UART0 on GPIO0/1, and the
//! W6300 on GPIO15-22 (IO2/IO3 unused — single-SPI only, see the `w6300` module).

#![no_std]
#![forbid(unsafe_code)]

pub mod flash;
pub mod net;
pub mod pio_spi;
pub mod platform;
pub mod rng;
pub mod uart;
#[cfg(feature = "w6300")]
pub mod w6300;

pub use flash::{CONFIG_STORE, ConfigFlash};
pub use platform::{Rp2350OtaWriter, Rp2350Platform};
pub use uart::{BufferedUart, UART_BUF, UART_SIGNAL, uart_config, uart_task};
#[cfg(feature = "w6300")]
pub use w6300::{W6300Ethernet, W6300Spi};
