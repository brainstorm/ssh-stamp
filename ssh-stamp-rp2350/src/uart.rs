// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! UART implementation for the RP2350.
//!
//! Pumps the hardware through the shared [`BufferedUart`]. embassy-rp's
//! interrupt-buffered UART rather than its DMA one, because that returns from
//! a read as soon as anything is available, which is what a byte bridge wants.

use embassy_rp::uart::{BufferedUart as RpBufferedUart, Config, DataBits, Parity, StopBits};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
pub use ssh_stamp::uart::BufferedUart;
use ssh_stamp_hal::{Parity as LineParity, UartParams};
use static_cell::StaticCell;

/// Static storage for the buffered UART singleton.
pub static UART_BUF: StaticCell<BufferedUart> = StaticCell::new();

/// Signal raised by [`ssh_stamp::platform::PlatformServices::activate_uart`]
/// to release [`uart_task`] from its initial wait.
pub static UART_SIGNAL: Signal<CriticalSectionRawMutex, u8> = Signal::new();

/// The RP2350 UART tops out at a sixteenth of its 150 MHz peripheral clock.
const MAX_BAUD: u32 = 150_000_000 / 16;

/// Translates the persisted, target-agnostic [`UartParams`] into an
/// embassy-rp [`Config`].
///
/// Values the peripheral cannot honour fall back to 8N1, so a stale or
/// corrupt stored config still leaves a usable serial console.
#[must_use]
pub fn uart_config(params: UartParams) -> Config {
    let mut config = Config::default();
    config.baudrate = params.baud.clamp(1, MAX_BAUD);
    config.data_bits = match params.data_bits {
        5 => DataBits::DataBits5,
        6 => DataBits::DataBits6,
        7 => DataBits::DataBits7,
        _ => DataBits::DataBits8,
    };
    config.parity = match params.parity {
        LineParity::Even => Parity::ParityEven,
        LineParity::Odd => Parity::ParityOdd,
        LineParity::None => Parity::ParityNone,
    };
    config.stop_bits = if params.stop_bits == 2 {
        StopBits::STOP2
    } else {
        StopBits::STOP1
    };
    config
}

/// Embassy task owning the hardware UART, pumping it through
/// [`BufferedUart::run`].
#[embassy_executor::task]
pub async fn uart_task(uart_buf: &'static BufferedUart, uart: RpBufferedUart) {
    UART_SIGNAL.wait().await;

    let (tx, rx) = uart.split();
    uart_buf.run(rx, tx).await;
}
