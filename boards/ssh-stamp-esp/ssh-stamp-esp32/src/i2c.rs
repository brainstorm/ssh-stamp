// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The I2C master behind the SSH `i2c` subsystem. The protocol lives in
//! [`ssh_stamp::i2c`], which runs on any `embedded-hal-async` bus.

use esp_hal::Async;
use esp_hal::gpio::AnyPin;
use esp_hal::i2c::master::{Config, I2c};
use esp_hal::peripherals::I2C0;
use sunset_async::SunsetMutex;

/// The bus, locked by the SSH session using it.
pub type EspI2c = SunsetMutex<I2c<'static, Async>>;

/// Sets up the I2C master at the esp-hal default speed (100 kHz standard
/// mode). The pins come from the board's TOML in the
/// `ssh-stamp-esp32-boards` crate.
///
/// # Panics
///
/// If esp-hal rejects its own default configuration.
#[must_use]
pub fn new_i2c(i2c0: I2C0<'static>, sda: AnyPin<'static>, scl: AnyPin<'static>) -> EspI2c {
    let i2c = I2c::new(i2c0, Config::default())
        .expect("I2C config error")
        .with_sda(sda)
        .with_scl(scl)
        .into_async();
    SunsetMutex::new(i2c)
}
