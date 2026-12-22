// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
// SPDX-FileCopyrightText: 2026 Julio Beltran Ortega <jubeormk1@gmail.com>
// SPDX-FileCopyrightText: 2026 Angus Gratton <gus@projectgus.com>
// SPDX-FileCopyrightText: 2026 Sergio Gasquez <sergio.gasquez@gmail.com>
// SPDX-FileCopyrightText: 2026 pancake <pancake@nopcode.org>
// SPDX-FileCopyrightText: 2026 Gabriel Ku Wei Bin <gabriel.ku@fsfe.org>
// SPDX-FileCopyrightText: 2026 Anthony Tambasco <anthony.tambasco@fastmail.com>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! # SSH-Stamp Hardware Abstraction Layer
//!
//! Platform-agnostic traits for ssh-stamp, following the embedded-hal pattern
//! of fine-grained, composable traits. Each supported platform implements
//! these traits in a separate port crate (e.g. `ssh-stamp-esp32`).
//!
//! ## Overview
//!
//! - Peripheral traits: [`WifiHal`], [`NetworkProviderHal`],
//!   [`HashHal`], [`TimerHal`], [`OtaActions`]
//! - Configuration: [`WifiApConfigStatic`]
//! - Error handling: [`HalError`] with variants per peripheral type
//!
//! For standard peripheral traits (`Read`, `Write`, flash storage), this crate
//! defers to `embedded-io-async` and `embedded-storage-async` from the
//! embedded-hal ecosystem rather than redefining them.
//!
//! ## HAL trait map
//!
//! | Trait                    | Required?    | ESP32 impl      |
//! |-------------------------|--------------|------------------|
//! | [`NetworkProviderHal`]   | always       | `EspWifi`         |
//! | [`WifiHal`]              | `WiFi` ports | `EspWifi`         |
//! | `BufferedSerial`          | always       | `BufferedUart`    |
//! | [`OtaActions`]           | sftp-ota     | `EspOtaWriter`      |
//! | `PlatformServices`        | always       | `EspPlatform`      |
//!
//! [`WifiHal`] is required only for WiFi-based ports. Ethernet ports would
//! implement [`NetworkProviderHal`] directly.
//!
//! ## Adding a new port
//!
//! To port ssh-stamp to a new microcontroller family:
//!
//! 1. Create the port crate under the manufacturer's directory,
//!    `boards/ssh-stamp-<manufacturer>/ssh-stamp-<platform>/`, with a lib
//!    (`src/lib.rs`) and a bin (`src/bin/ssh-stamp-<platform>.rs`), and add
//!    it to `members` in the workspace `Cargo.toml`. Its board support crate
//!    (`ssh-stamp-<platform>-boards`) and HIL tests
//!    (`ssh-stamp-<platform>-hil`) sit next to it. The Espressif port in
//!    `boards/ssh-stamp-esp/` is the reference.
//! 2. Implement the needed traits from `ssh-stamp-hal/src/traits/`. At a
//!    minimum: a [`NetworkProviderHal`] (or [`WifiHal`]), [`OtaActions`], and
//!    a UART type implementing the `BufferedSerial` trait from the `ssh-stamp`
//!    crate.
//! 3. Implement the `PlatformServices` trait from `ssh-stamp::platform` for
//!    the platform, and provide a `getrandom` backend for a true
//!    random source, see `ssh-stamp-esp32-entropy`.
//! 4. In the binary, mirror the ESP32 boot flow: bring up peripherals, load
//!    config, spawn the UART task, bring up the network, call
//!    `ssh-stamp::app::run_app`. `ssh-stamp` has the parts that are the same
//!    everywhere: `store::ConfigStoreCell`, `uart::BufferedUart`, `net`,
//!    `dhcp` (feature `dhcp-server`) and `heap` (feature `heap`).
//! 5. Register the chips and boards in `xtask/src/board.rs` so that
//!    `cargo xtask <board> build` works for them.
//!
//! No changes are needed in `ssh-stamp` or `ssh-stamp-hal`.

#![no_std]
#![forbid(unsafe_code)]
#![deny(clippy::mem_forget)]
#![deny(unused_imports)]
#![deny(unused_variables)]

pub mod config;
pub mod error;
pub mod rng;
pub mod traits;

pub use config::{BandMode, Parity, UartConfig, UartParams, WifiApConfigStatic};
pub use error::{FlashError, HalError, HashError, NetworkError, UartError, WifiError};
pub use traits::*;
