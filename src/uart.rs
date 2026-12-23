// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
// SPDX-FileCopyrightText: 2026 Julio Beltran Ortega <jubeormk1@gmail.com>
// SPDX-FileCopyrightText: 2026 Angus Gratton <gus@projectgus.com>
// SPDX-FileCopyrightText: 2026 Sergio Gasquez <sergio.gasquez@gmail.com>
// SPDX-FileCopyrightText: 2026 pancake <pancake@nopcode.org>
// SPDX-FileCopyrightText: 2026 Gabriel Ku Wei Bin <gabriel.ku@fsfe.org>
// SPDX-FileCopyrightText: 2026 Anthony Tambasco <anthony.tambasco@fastmail.com>
// SPDX-FileCopyrightText: 2026 Marko Malenic <mmalenic1@gmail.com>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The software-buffered UART every port shares.
//!
//! [`BufferedUart`] is async and full-duplex, and satisfies
//! [`BufferedSerial`]. The bridge can poll the same UART from two futures (TX
//! and RX) concurrently because both sides take `&self`. A port only
//! configures its hardware and hands the two halves to [`BufferedUart::run`].

use core::future::Future;

use embassy_sync::pipe::TryWriteError;
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, pipe::Pipe};
use embedded_io_async::{Read, Write};
use portable_atomic::{AtomicUsize, Ordering};

use crate::serial::BufferedSerial;

const UART_BUF_SZ: usize = 64;

/// Bidirectional pipe buffer for UART communications.
///
/// `INWARD` bytes are buffered from the UART to SSH, `OUTWARD` the other way.
/// When `INWARD` fills up, because nothing is attached to the SSH end, the
/// oldest bytes are dropped: the most recent output is what someone attaching
/// to a console wants to see.
pub struct BufferedUart<const INWARD: usize = 512, const OUTWARD: usize = 256> {
    outward: Pipe<CriticalSectionRawMutex, OUTWARD>,
    inward: Pipe<CriticalSectionRawMutex, INWARD>,
    dropped_rx_bytes: AtomicUsize,
}

impl<const INWARD: usize, const OUTWARD: usize> BufferedUart<INWARD, OUTWARD> {
    #[must_use]
    pub const fn new() -> Self {
        BufferedUart {
            outward: Pipe::new(),
            inward: Pipe::new(),
            dropped_rx_bytes: AtomicUsize::new(0),
        }
    }

    /// Transfer data between UART hardware and internal buffers.
    ///
    /// `uart_rx` must return as soon as any bytes are available rather than
    /// wait for a full buffer. Where the port has an `InterruptExecutor`, await
    /// this from a task running on it for lower latency.
    pub async fn run(&self, mut uart_rx: impl Read, mut uart_tx: impl Write) {
        let mut rx_buf = [0u8; UART_BUF_SZ];
        let mut tx_buf = [0u8; UART_BUF_SZ];

        loop {
            use embassy_futures::select::select;

            let rd_from = async {
                loop {
                    let Ok(n) = uart_rx.read(&mut rx_buf).await else {
                        continue;
                    };

                    let mut rx_slice = &rx_buf[..n];

                    while !rx_slice.is_empty() {
                        rx_slice = match self.inward.try_write(rx_slice) {
                            Ok(w) => &rx_slice[w..],
                            Err(TryWriteError::Full) => {
                                let mut drop_buf = [0u8; UART_BUF_SZ];
                                let dropped = self
                                    .inward
                                    .try_read(&mut drop_buf[..rx_slice.len()])
                                    .unwrap_or(0);
                                self.count_dropped(dropped);
                                rx_slice
                            }
                        };
                    }
                }
            };

            let rd_to = async {
                loop {
                    let n = self.outward.read(&mut tx_buf).await;

                    // This must take into consideration the length returned by `write`,
                    // as it may be less than the full buffer. Follow-up loop iterations
                    // then write any remainder.
                    let mut tx_slice = &tx_buf[..n];
                    while !tx_slice.is_empty() {
                        match uart_tx.write(tx_slice).await {
                            Ok(0) | Err(_) => break,
                            Ok(written) => tx_slice = &tx_slice[written..],
                        }
                    }
                }
            };

            select(rd_from, rd_to).await;
        }
    }

    pub async fn read(&self, buf: &mut [u8]) -> usize {
        self.inward.read(buf).await
    }

    pub async fn write(&self, buf: &[u8]) {
        self.outward.write_all(buf).await;
    }

    /// Add to the dropped bytes, for losses only the port can see, such as an
    /// overflowing hardware FIFO.
    pub fn count_dropped(&self, bytes: usize) {
        let _ = self
            .dropped_rx_bytes
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |d| {
                Some(d.saturating_add(bytes))
            });
    }

    /// Number of bytes the RX side dropped since the last call. Resets the counter.
    pub fn check_dropped_bytes(&self) -> usize {
        self.dropped_rx_bytes.swap(0, Ordering::Relaxed)
    }
}

impl<const INWARD: usize, const OUTWARD: usize> Default for BufferedUart<INWARD, OUTWARD> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const INWARD: usize, const OUTWARD: usize> BufferedSerial for BufferedUart<INWARD, OUTWARD> {
    fn read(&self, buf: &mut [u8]) -> impl Future<Output = usize> {
        Self::read(self, buf)
    }

    fn write(&self, buf: &[u8]) -> impl Future<Output = ()> {
        Self::write(self, buf)
    }

    fn check_dropped_bytes(&self) -> usize {
        Self::check_dropped_bytes(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::convert::Infallible;
    use core::future::{pending, ready};
    use embassy_futures::block_on;
    use embassy_futures::select::select;
    use std::sync::Mutex;
    use std::vec::Vec;

    /// A device that says `self.0`, then stays quiet.
    struct Rx(&'static [u8]);

    impl embedded_io_async::ErrorType for Rx {
        type Error = Infallible;
    }

    impl Read for Rx {
        async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Infallible> {
            if self.0.is_empty() {
                return pending().await;
            }
            let n = self.0.len().min(buf.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    /// Takes at most three bytes per write, as a small FIFO might.
    struct Tx<'a>(&'a Mutex<Vec<u8>>);

    impl embedded_io_async::ErrorType for Tx<'_> {
        type Error = Infallible;
    }

    impl Write for Tx<'_> {
        fn write(&mut self, buf: &[u8]) -> impl Future<Output = Result<usize, Infallible>> {
            let n = buf.len().min(3);
            self.0.lock().unwrap().extend_from_slice(&buf[..n]);
            ready(Ok(n))
        }

        fn flush(&mut self) -> impl Future<Output = Result<(), Infallible>> {
            ready(Ok(()))
        }
    }

    /// Runs the pump until it has nothing left to do.
    fn pump<const I: usize, const O: usize>(
        uart: &BufferedUart<I, O>,
        rx: &'static [u8],
    ) -> Vec<u8> {
        let sent = Mutex::new(Vec::new());
        block_on(select(
            uart.run(Rx(rx), Tx(&sent)),
            embassy_futures::yield_now(),
        ));
        sent.into_inner().unwrap()
    }

    #[test]
    fn overflow_keeps_the_newest_bytes_and_counts_the_rest() {
        let uart = BufferedUart::<8, 8>::new();
        pump(&uart, b"0123456789ab");

        // The buffer is a ring, so what it holds may take two reads.
        let mut kept = [0; 8];
        let n = block_on(uart.read(&mut kept));
        if n < kept.len() {
            block_on(uart.read(&mut kept[n..]));
        }
        assert_eq!(&kept, b"456789ab");
        assert_eq!(uart.check_dropped_bytes(), 4);
        assert_eq!(uart.check_dropped_bytes(), 0);
    }

    #[test]
    fn short_writes_are_followed_up() {
        let uart = BufferedUart::<8, 16>::new();
        block_on(uart.write(b"hello world"));
        assert_eq!(pump(&uart, b""), b"hello world");
    }

    #[test]
    fn losses_seen_by_the_port_are_reported() {
        let uart = BufferedUart::<8, 8>::new();
        uart.count_dropped(1);
        uart.count_dropped(usize::MAX);
        assert_eq!(uart.check_dropped_bytes(), usize::MAX);
    }
}
