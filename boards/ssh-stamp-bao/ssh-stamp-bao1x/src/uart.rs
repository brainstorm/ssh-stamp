// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The serial port ssh-stamp bridges to an SSH channel.
//!
//! Two pipes and a task that moves bytes between them and the UART. When
//! nobody reads the SSH end, the *oldest* received bytes are dropped: the most
//! recent output is what someone attaching to a console wants to see.
//! `check_dropped_bytes` reports the loss to the session.

use core::sync::atomic::{AtomicUsize, Ordering};

use bao1x_embassy::uart::{Config, DataBits, Error, Rx, Tx, supports_baud};
use embassy_futures::join::join;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::pipe::{Pipe, TryWriteError};
use embassy_sync::signal::Signal;
use embedded_io_async::{Read, Write};
use log::warn;
use ssh_stamp::serial::BufferedSerial;
use ssh_stamp_hal::{Parity, UartParams};

const INWARD_BUF_SZ: usize = 8192;
const OUTWARD_BUF_SZ: usize = 1024;
/// Bytes moved at a time in either direction.
const CHUNK: usize = 256;

/// Raised when an SSH session attaches; the bridge does not run before.
pub static UART_SIGNAL: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// A serial port with a buffer on each side.
pub struct Bao1xSerial {
    /// Device to SSH.
    inward: Pipe<CriticalSectionRawMutex, INWARD_BUF_SZ>,
    /// SSH to device.
    outward: Pipe<CriticalSectionRawMutex, OUTWARD_BUF_SZ>,
    dropped_rx_bytes: AtomicUsize,
}

impl Default for Bao1xSerial {
    fn default() -> Self {
        Self::new()
    }
}

impl Bao1xSerial {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            inward: Pipe::new(),
            outward: Pipe::new(),
            dropped_rx_bytes: AtomicUsize::new(0),
        }
    }

    async fn pump_in(&self, mut rx: Rx) {
        let mut buf = [0u8; CHUNK];
        loop {
            match rx.read(&mut buf).await {
                Ok(n) => self.push_inward(&buf[..n]),
                // An unknown number of bytes is gone. Count one so the
                // session still reports a gap.
                Err(Error::Overrun) => {
                    self.dropped_rx_bytes.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    async fn pump_out(&self, mut tx: Tx) {
        let mut buf = [0u8; CHUNK];
        loop {
            let n = self.outward.read(&mut buf).await;
            // Sending has no way to fail on this UART.
            let _ = tx.write_all(&buf[..n]).await;
        }
    }

    /// Append to the inward pipe, discarding the oldest bytes when full.
    fn push_inward(&self, mut data: &[u8]) {
        while !data.is_empty() {
            match self.inward.try_write(data) {
                Ok(written) => data = &data[written..],
                Err(TryWriteError::Full) => {
                    let mut waste = [0u8; CHUNK];
                    let want = data.len().min(waste.len());
                    let dropped = self.inward.try_read(&mut waste[..want]).unwrap_or(0);
                    self.dropped_rx_bytes.fetch_add(dropped, Ordering::Relaxed);
                    if dropped == 0 {
                        self.dropped_rx_bytes
                            .fetch_add(data.len(), Ordering::Relaxed);
                        return;
                    }
                }
            }
        }
    }
}

impl BufferedSerial for Bao1xSerial {
    async fn read(&self, buf: &mut [u8]) -> usize {
        self.inward.read(buf).await
    }

    async fn write(&self, buf: &[u8]) {
        self.outward.write_all(buf).await;
    }

    fn check_dropped_bytes(&self) -> usize {
        self.dropped_rx_bytes.swap(0, Ordering::Relaxed)
    }
}

/// Line settings from the persisted, target-agnostic [`UartParams`].
///
/// Values the peripheral cannot honour fall back to 115200 8N1 rather than
/// leaving the board without its bridge.
#[must_use]
pub fn uart_config(params: UartParams) -> Config {
    let baud = if supports_baud(params.baud) {
        params.baud
    } else {
        warn!("uart: cannot run at {} baud, using 115200", params.baud);
        115_200
    };
    if params.parity == Parity::Odd {
        warn!("uart: this UART has no odd parity, using none");
    }
    Config {
        baud,
        data_bits: match params.data_bits {
            5 => DataBits::Five,
            6 => DataBits::Six,
            7 => DataBits::Seven,
            _ => DataBits::Eight,
        },
        even_parity: params.parity == Parity::Even,
        two_stop_bits: params.stop_bits == 2,
    }
}

/// Bridge the UART once an SSH session attaches.
#[embassy_executor::task]
pub async fn uart_task(serial: &'static Bao1xSerial, tx: Tx, rx: Rx) {
    UART_SIGNAL.wait().await;
    join(serial.pump_in(rx), serial.pump_out(tx)).await;
}
