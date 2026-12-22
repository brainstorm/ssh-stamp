// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! SPI mode 0 master on a PIO state machine, on any pins, timed for read
//! margin at high clocks.
//!
//! embassy-rp's generic PIO SPI samples MISO on the rising SCK edge, half a
//! period after the peripheral starts driving the bit, through the GPIO input
//! synchroniser (two system clocks, ~13 ns at 150 MHz) and with SCK at the
//! default slow slew rate. This bus is mode 0 like that one, but:
//!
//! - samples MISO on the *falling* edge that ends each bit, a full SCK period
//!   after the peripheral started driving it. A mode 0 peripheral changes its
//!   output on the falling edge, and the sample is taken as that edge leaves
//!   the pin, so the old bit is still on the wire;
//! - bypasses the input synchroniser on MISO. The clock and the data are
//!   both ours, so there is nothing to synchronise;
//! - drives SCK and MOSI at 12 mA with fast slew.
//!
//! The peripheral must hold each bit until the falling edge reaches it, which
//! mode 0 parts do. How fast a given chip can go is for its own module to say.
//!
//! Only the bus is here; chip select stays with `ExclusiveDevice`.

use core::convert::Infallible;

use embassy_futures::join::join;
use embassy_rp::Peri;
use embassy_rp::clocks::clk_sys_freq;
use embassy_rp::dma;
use embassy_rp::gpio::{Drive, Level, SlewRate};
use embassy_rp::pio::program::pio_asm;
use embassy_rp::pio::{Common, Config, Direction, Instance, PioPin, ShiftDirection, StateMachine};
use fixed::FixedU32;
use fixed::types::extra::U8;

/// PIO cycles per SCK period: two low, two high.
const CYCLES_PER_BIT: u32 = 4;

/// Transfers up to this many bytes bypass DMA (about 4 µs at 37.5 MHz).
const POLLED_MAX: usize = 16;

/// A PIO state machine driving SCK and MOSI and sampling MISO.
pub struct PioSpi<'d, P: Instance, const SM: usize> {
    sm: StateMachine<'d, P, SM>,
    tx_dma: dma::Channel<'d>,
    rx_dma: dma::Channel<'d>,
    sck_hz: u32,
}

impl<'d, P: Instance, const SM: usize> PioSpi<'d, P, SM> {
    /// Takes over a state machine and three pins.
    ///
    /// SCK runs at the fastest whole-number division of the system clock
    /// that does not exceed `max_hz`, so every bit has the same length.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        common: &mut Common<'d, P>,
        mut sm: StateMachine<'d, P, SM>,
        sck: Peri<'d, impl PioPin>,
        mosi: Peri<'d, impl PioPin>,
        miso: Peri<'d, impl PioPin>,
        tx_dma: dma::Channel<'d>,
        rx_dma: dma::Channel<'d>,
        max_hz: u32,
    ) -> Self {
        // Each bit: drive MOSI with SCK low, hold SCK high for two cycles
        // (the peripheral samples MOSI on the rise), then lower SCK in the same
        // cycle that samples MISO. That sample sees the bit the peripheral
        // launched on the previous falling edge; the new edge has not
        // reached the peripheral yet.
        //
        // Autopush is off on purpose. An `in` that autopushes stalls when
        // the RX FIFO is full, and a stalled `in` samples late, after the
        // peripheral has moved on to the next bit. The explicit `push block`
        // stalls instead, with SCK low and the bit already taken. `out`
        // stalls on an empty TX FIFO, also with SCK low, so the clock only
        // runs while there is data.
        let prg = pio_asm!(
            ".side_set 1",
            "    set x, 7          side 0",
            "    jmp bit           side 0",
            "more:",
            "    in pins, 1        side 0",
            "bit:",
            ".wrap_target",
            "    out pins, 1       side 0",
            "    nop               side 1",
            "    jmp x-- more      side 1",
            "    in pins, 1        side 0",
            "    push block        side 0",
            "    set x, 7          side 0",
            ".wrap",
        );
        let program = common.load_program(&prg.program);

        let mut sck = common.make_pio_pin(sck);
        let mut mosi = common.make_pio_pin(mosi);
        let mut miso = common.make_pio_pin(miso);
        for pin in [&mut sck, &mut mosi] {
            pin.set_drive_strength(Drive::_12mA);
            pin.set_slew_rate(SlewRate::Fast);
        }
        miso.set_input_sync_bypass(true);

        let sys = clk_sys_freq();
        let div = sys.div_ceil(max_hz.max(1) * CYCLES_PER_BIT).max(1);
        let sck_hz = sys / (div * CYCLES_PER_BIT);

        let mut cfg = Config::default();
        cfg.use_program(&program, &[&sck]);
        cfg.set_out_pins(&[&mosi]);
        cfg.set_in_pins(&[&miso]);
        cfg.shift_out.auto_fill = true;
        cfg.shift_out.direction = ShiftDirection::Left;
        cfg.shift_out.threshold = 8;
        cfg.shift_in.auto_fill = false;
        cfg.shift_in.direction = ShiftDirection::Left;
        cfg.clock_divider = FixedU32::<U8>::from_num(div);

        sm.set_config(&cfg);
        sm.set_pins(Level::Low, &[&sck, &mosi]);
        sm.set_pin_dirs(Direction::Out, &[&sck, &mosi]);
        sm.set_pin_dirs(Direction::In, &[&miso]);
        sm.set_enable(true);

        Self {
            sm,
            tx_dma,
            rx_dma,
            sck_hz,
        }
    }

    /// SCK frequency within a byte; each byte adds two idle cycles.
    #[must_use]
    pub const fn sck_hz(&self) -> u32 {
        self.sck_hz
    }

    async fn exchange(&mut self, read: Option<&mut [u8]>, write: Option<&[u8]>, len: usize) {
        if len == 0 {
            return;
        }
        let (rx, tx) = self.sm.rx_tx();
        if len <= POLLED_MAX {
            // Through the FIFOs directly: a DMA round trip (two channel
            // setups, two interrupts, an executor wakeup) costs more than
            // clocking a few bytes while the CPU waits.
            let (mut sent, mut received) = (0, 0);
            let mut read = read;
            while received < len {
                if sent < len {
                    let byte = write.map_or(0, |w| w[sent]);
                    if tx.try_push(u32::from(byte) << 24) {
                        sent += 1;
                    }
                }
                if let Some(word) = rx.try_pull() {
                    if let Some(buf) = read.as_deref_mut() {
                        // The byte was shifted in from the bottom.
                        [buf[received], ..] = word.to_le_bytes();
                    }
                    received += 1;
                }
            }
            return;
        }
        let rx_ch = &mut self.rx_dma;
        let tx_ch = &mut self.tx_dma;
        let rx_fut = async move {
            match read {
                Some(buf) => rx.dma_pull(rx_ch, buf, false).await,
                None => rx.dma_pull_discard::<u8>(rx_ch, len).await,
            }
        };
        let tx_fut = async move {
            match write {
                Some(buf) => tx.dma_push(tx_ch, buf, false).await,
                None => tx.dma_push_zeros::<u8>(tx_ch, len).await,
            }
        };
        // TX first, so the state machine starts clocking while the RX
        // channel is still being set up (the other order measured ~20%
        // slower). RX finishes last: its final byte is pushed after the
        // last falling edge, so the bus is idle when this returns.
        join(tx_fut, rx_fut).await;
    }
}

impl<P: Instance, const SM: usize> embedded_hal_async::spi::ErrorType for PioSpi<'_, P, SM> {
    type Error = Infallible;
}

impl<P: Instance, const SM: usize> embedded_hal_async::spi::SpiBus<u8> for PioSpi<'_, P, SM> {
    async fn read(&mut self, words: &mut [u8]) -> Result<(), Infallible> {
        let len = words.len();
        self.exchange(Some(words), None, len).await;
        Ok(())
    }

    async fn write(&mut self, words: &[u8]) -> Result<(), Infallible> {
        self.exchange(None, Some(words), words.len()).await;
        Ok(())
    }

    async fn transfer(&mut self, read: &mut [u8], write: &[u8]) -> Result<(), Infallible> {
        let common = read.len().min(write.len());
        let (read_head, read_tail) = read.split_at_mut(common);
        let (write_head, write_tail) = write.split_at(common);
        self.exchange(Some(read_head), Some(write_head), common)
            .await;
        if read_tail.is_empty() {
            self.exchange(None, Some(write_tail), write_tail.len())
                .await;
        } else {
            let len = read_tail.len();
            self.exchange(Some(read_tail), None, len).await;
        }
        Ok(())
    }

    async fn transfer_in_place(&mut self, words: &mut [u8]) -> Result<(), Infallible> {
        // DMA cannot read and write the same buffer without aliasing it, so
        // send a copy one chunk at a time.
        let mut out = [0u8; 256];
        for chunk in words.chunks_mut(out.len()) {
            let out = &mut out[..chunk.len()];
            out.copy_from_slice(chunk);
            let len = chunk.len();
            self.exchange(Some(chunk), Some(out), len).await;
        }
        Ok(())
    }

    fn flush(&mut self) -> impl Future<Output = Result<(), Infallible>> {
        // Every transfer returns only once its last bit is clocked.
        core::future::ready(Ok(()))
    }
}
