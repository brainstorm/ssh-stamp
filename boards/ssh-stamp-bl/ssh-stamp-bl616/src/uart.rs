// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The serial port ssh-stamp bridges to an SSH channel.
//!
//! Two pipes and a task that moves bytes between them and UART0: `inward`
//! carries what the device said, `outward` what the SSH client typed. The
//! two directions run concurrently on the split UART, so a slow write never
//! stalls reading and the 32-byte RX FIFO keeps draining.
//!
//! # Overflow drops the oldest, and says so
//!
//! When nothing is attached to the SSH end, the inward pipe fills. Dropping
//! the *oldest* bytes keeps the most recent output, which is what someone
//! attaching to a console wants to see, and `check_dropped_bytes` reports the
//! loss so the session can say so rather than silently showing a gap.

use core::sync::atomic::{AtomicUsize, Ordering};

use bl_hal::mode::Async;
use bl_hal::peripherals::UART0;
use bl_hal::uart::{Config, DataBits, Error, Parity, StopBits, Uart, UartRx, UartTx};
use embassy_futures::join::join;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::pipe::{Pipe, TryWriteError};
use embassy_sync::signal::Signal;
use ssh_stamp::serial::BufferedSerial;
use ssh_stamp_hal::{Parity as LineParity, UartParams};
use static_cell::StaticCell;

/// Buffered in each direction.
const INWARD_BUF_SZ: usize = 2048;
const OUTWARD_BUF_SZ: usize = 512;
/// Bytes moved at a time in either direction.
const CHUNK: usize = 64;

/// Raised when an SSH session attaches; the bridge does not run before.
pub static UART_SIGNAL: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// The bridge, shared between the task and the SSH session.
pub static UART_BUF: StaticCell<Bl616Serial> = StaticCell::new();

/// A serial port with a buffer on each side.
pub struct Bl616Serial {
    /// Device to SSH.
    inward: Pipe<CriticalSectionRawMutex, INWARD_BUF_SZ>,
    /// SSH to device.
    outward: Pipe<CriticalSectionRawMutex, OUTWARD_BUF_SZ>,
    dropped_rx_bytes: AtomicUsize,
}

impl Default for Bl616Serial {
    fn default() -> Self {
        Self::new()
    }
}

impl Bl616Serial {
    #[must_use]
    pub const fn new() -> Self {
        Bl616Serial {
            inward: Pipe::new(),
            outward: Pipe::new(),
            dropped_rx_bytes: AtomicUsize::new(0),
        }
    }

    /// Move bytes between the pipes and the hardware. Never returns.
    pub async fn run(&self, uart: Uart<'static, UART0, Async>) -> ! {
        let (tx, rx) = uart.split();
        join(self.pump_in(rx), self.pump_out(tx)).await;
        unreachable!("both pumps loop forever")
    }

    async fn pump_in(&self, mut rx: UartRx<'static, UART0, Async>) -> ! {
        let mut buf = [0u8; CHUNK];
        loop {
            match rx.read(&mut buf).await {
                Ok(n) => self.push_inward(&buf[..n]),
                // The FIFO overflowed: an unknown number of bytes is gone.
                // Count one so the session still reports a gap.
                Err(Error::Overrun) => {
                    self.dropped_rx_bytes.fetch_add(1, Ordering::Relaxed);
                }
                Err(_) => {}
            }
        }
    }

    async fn pump_out(&self, mut tx: UartTx<'static, UART0, Async>) -> ! {
        let mut buf = [0u8; CHUNK];
        loop {
            let n = self.outward.read(&mut buf).await;
            let mut sent = 0;
            while sent < n {
                match tx.write(&buf[sent..n]).await {
                    Ok(w) => sent += w,
                    Err(_) => break,
                }
            }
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

impl BufferedSerial for Bl616Serial {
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
    serial.run(uart).await;
}
