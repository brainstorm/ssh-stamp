// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The serial port ssh-stamp bridges to an SSH channel.
//!
//! Configures UART0 and pumps it through the shared [`BufferedUart`].

use bl_hal::mode::Async;
use bl_hal::peripherals::UART0;
use bl_hal::uart::{Config, DataBits, Error, Parity, StopBits, Uart, UartRx};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embedded_io_async::{ErrorType, Read};
use ssh_stamp::uart::BufferedUart;
use ssh_stamp_hal::{Parity as LineParity, UartParams};
use static_cell::StaticCell;

/// The shared serial buffer, with room for 2 KiB from the device and 512
/// bytes to it.
pub type Bl616Serial = BufferedUart<2048, 512>;

/// Raised when an SSH session attaches; the bridge does not run before.
pub static UART_SIGNAL: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// The bridge, shared between the task and the SSH session.
pub static UART_BUF: StaticCell<Bl616Serial> = StaticCell::new();

/// The receiving half, reporting FIFO overflows to the bridge.
struct CountOverruns<'a> {
    rx: UartRx<'static, UART0, Async>,
    serial: &'a Bl616Serial,
}

impl ErrorType for CountOverruns<'_> {
    type Error = Error;
}

impl Read for CountOverruns<'_> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        let result = self.rx.read(buf).await;
        // An unknown number of bytes is gone. Count one so the session still
        // reports a gap.
        if matches!(result, Err(Error::Overrun)) {
            self.serial.count_dropped(1);
        }
        result
    }
}

/// UART0 line settings from the persisted, target-agnostic [`UartParams`].
///
/// Values the peripheral cannot honour fall back to the 8N1 defaults rather
/// than refusing to bring the bridge up, so a stale stored config still leaves
/// a usable serial console. `Uart::new` rejects a baud rate it cannot divide.
#[must_use]
pub fn uart_config(params: UartParams) -> Config {
    Config {
        baudrate: params.baud,
        data_bits: match params.data_bits {
            5 => DataBits::Five,
            6 => DataBits::Six,
            7 => DataBits::Seven,
            _ => DataBits::Eight,
        },
        parity: match params.parity {
            LineParity::Even => Parity::Even,
            LineParity::Odd => Parity::Odd,
            LineParity::None => Parity::None,
        },
        stop_bits: if params.stop_bits == 2 {
            StopBits::Stop2
        } else {
            StopBits::Stop1
        },
    }
}

/// Bridge UART0 once an SSH session attaches.
#[embassy_executor::task]
pub async fn uart_task(serial: &'static Bl616Serial, uart: Uart<'static, UART0, Async>) {
    UART_SIGNAL.wait().await;
    let (tx, rx) = uart.split();
    serial.run(CountOverruns { rx, serial }, tx).await;
}
