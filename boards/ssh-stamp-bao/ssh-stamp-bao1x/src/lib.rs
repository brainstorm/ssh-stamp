// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! ssh-stamp on the Baochip-1x, over [`bao1x_embassy`].
//!
//! The chip has no radio, so SSH runs over its USB port: the board shows up on
//! the host as a network adapter, plus a serial port that carries the log. With
//! `board-dabao-w5500` it runs over a wired Ethernet module instead, and USB
//! has just the log.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(feature = "board-dabao-w5500")]
pub mod ethernet;
#[cfg(not(feature = "board-dabao-w5500"))]
pub mod network;
pub mod platform;
pub mod rng;
pub mod storage;
pub mod uart;
pub mod usb;

#[cfg(feature = "board-dabao-w5500")]
pub use ethernet::Ethernet;
#[cfg(not(feature = "board-dabao-w5500"))]
pub use network::UsbNetwork;
pub use platform::Bao1xPlatform;
pub use uart::Bao1xSerial;
