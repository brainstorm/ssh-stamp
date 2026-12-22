// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The `WIZnet` W6300 Ethernet controller: its SPI bus, driver and bring-up
//! checks, exposed as [`ssh_stamp_hal::NetworkProviderHal`].
//!
//! Addressing is not chip specific and lives in [`crate::net`].
//!
//! # Why PIO instead of the hardware SPI block
//!
//! The W6300-EVB-Pico2 wires `(CS, SCK, IO0, IO1) = (GPIO16, 17, 18, 19)`.
//! The RP2350's SPI0 function map wants `(16, 17, 18, 19) = (RX, CSn, SCK,
//! TX)` — SCK and the data lines do not line up, so the hardware block
//! cannot drive this board without rewiring. A PIO state machine can put
//! SPI on arbitrary pins, so that is what we use.
//!
//! # Why not embassy-rp's PIO SPI
//!
//! `embassy_rp`'s generic `pio_programs::spi` samples too early for this
//! chip: on this board it stops reading correctly between 15 and 15.5 MHz, a
//! fifth of the W6300's 75 MHz rating. [`crate::pio_spi`] samples on the
//! falling edge instead, as `WIZnet`'s own RP2350 driver does.
//!
//! # Why single SPI, not QSPI
//!
//! The board's selling point is quad SPI (IO2/IO3 on GPIO20/21, >80 Mbps).
//! `embassy-net-wiznet` 0.3 is single-SPI only for the W6300 — quad support
//! is embassy-rs/embassy#4662, still open. IO2/IO3 are therefore left
//! unconfigured and we run single-bit at [`W6300_SPI_CLK_HZ`], which tops
//! out around 15 Mbit/s each way. An SSH terminal bridge needs kilobits.
//!
//! # Why the driver is vendored
//!
//! `embassy-net-wiznet` is patched in-tree (`vendor/embassy-net-wiznet`)
//! because the released 0.3.0 can panic, starve the executor or lose RX
//! framing on this board. The patch is a single file, checked against the
//! release in CI; `vendor/README.md` describes it and how to retire it.

use crate::net;
use crate::pio_spi::PioSpi;
use embassy_executor::Spawner;
use embassy_net::{Stack, StaticConfigV4};
use embassy_net_wiznet::chip::W6300;
use embassy_net_wiznet::{Device, Runner, State};
use embassy_rp::gpio::{Input, Output};
use embassy_rp::peripherals::PIO0;
use embassy_time::{Delay, Duration, Timer};
use embedded_hal_async::spi::{Operation, SpiDevice};
use embedded_hal_bus::spi::ExclusiveDevice;
use log::{info, warn};
use ssh_stamp::json::Mac;
use ssh_stamp_hal::{HalError, NetworkError, NetworkProviderHal};
use static_cell::StaticCell;

/// Upper bound for the W6300 SPI clock.
///
/// 37.5 MHz is the fastest [`PioSpi`] runs from a 150 MHz system clock
/// (one PIO cycle per quarter bit), half the chip's 75 MHz rating. Read
/// timing has margin to spare there: MISO is sampled a full SCK period after
/// the chip drives it. embassy-rp's generic PIO SPI fails above 15 MHz on
/// this board; see [`crate::pio_spi`].
pub const W6300_SPI_CLK_HZ: u32 = 37_500_000;

/// Reads a W6300 register block directly, bypassing the driver.
///
/// `embassy-net-wiznet` seals its `Chip` trait, so the framing is repeated
/// here: block byte, big-endian address, one dummy byte, then the data
/// phase. Used only by [`probe_w6300`], before the driver takes the bus.
async fn raw_read<SPI: SpiDevice>(
    spi: &mut SPI,
    block: u8,
    addr: u16,
    data: &mut [u8],
) -> Result<(), SPI::Error> {
    let instruction = [block];
    let address = addr.to_be_bytes();
    let dummy = [0u8];
    spi.transaction(&mut [
        Operation::Write(&instruction),
        Operation::Write(&address),
        Operation::Write(&dummy),
        Operation::TransferInPlace(data),
    ])
    .await
}

/// Logs the chip's identity and PHY status before handing over the bus.
///
/// Two questions this answers when a board does not come up, which are
/// otherwise indistinguishable from each other:
///
/// - Does SPI work at all? `VERSION` reads `0x11` on a healthy W6300, and
///   `0x00`/`0xff` when MISO is dead or the clock is wrong.
/// - Does the PHY see a link? The driver decides this from bit 0 of
///   `PHYSR`, so the raw value is worth seeing next to what the host end of
///   the cable reports.
///
/// Read before the driver's own reset, so this reflects the state the chip
/// reached on its own since power-up.
async fn probe_w6300<SPI: SpiDevice>(spi: &mut SPI) {
    const COMMON: u8 = 0x00;
    const VERSION_ADDR: u16 = 0x0004;
    const PHYSR_ADDR: u16 = 0x3000;

    let mut version = [0u8];
    if raw_read(spi, COMMON, VERSION_ADDR, &mut version)
        .await
        .is_err()
    {
        warn!("W6300 probe: VERSION read failed (SPI error)");
        return;
    }
    info!("W6300 probe: VERSION=0x{:02x} (expect 0x11)", version[0]);

    // Sampled rather than read once: the PHY may still be negotiating, and
    // a bit that never sets is the interesting case.
    for i in 0..5 {
        let mut physr = [0u8];
        match raw_read(spi, COMMON, PHYSR_ADDR, &mut physr).await {
            Ok(()) => info!(
                "W6300 probe: PHYSR=0x{:02x} (link bit0={}) [{}/5]",
                physr[0],
                physr[0] & 1,
                i + 1
            ),
            Err(_) => warn!("W6300 probe: PHYSR read failed (SPI error)"),
        }
        Timer::after(Duration::from_millis(500)).await;
    }
}

/// Concrete SPI device handed to the `WIZnet` driver: the PIO bus plus a
/// manually toggled CS.
pub type W6300Spi = ExclusiveDevice<PioSpi<'static, PIO0, 0>, Output<'static>, Delay>;

type W6300Runner = Runner<'static, W6300, W6300Spi, Input<'static>, Output<'static>>;

/// Socket buffers for the driver. Two each is plenty for a shell session
/// and keeps RAM use modest.
static ETH_STATE: StaticCell<State<2, 2>> = StaticCell::new();

/// Pumps the `WIZnet` driver: `MACRAW` frames in and out of the chip.
#[embassy_executor::task]
async fn ethernet_task(runner: W6300Runner) -> ! {
    runner.run().await
}

/// Pumps the embassy-net stack (ARP, DHCP, TCP timers).
#[embassy_executor::task]
async fn net_task(mut runner: embassy_net::Runner<'static, Device<'static>>) -> ! {
    runner.run().await
}

/// Wired Ethernet provider for the W6300-EVB-Pico2.
pub struct W6300Ethernet {
    spawner: Spawner,
    mac: [u8; 6],
    seed: u64,
    /// The stored `SSH_STAMP_IPV4` address: used instead of DHCP when set.
    ipv4_static: Option<StaticConfigV4>,
    /// Taken by [`NetworkProviderHal::bring_up`]; `None` afterwards.
    parts: Option<(W6300Spi, Input<'static>, Output<'static>)>,
}

impl W6300Ethernet {
    /// `int` is the W6300's `INTn` (active low), `reset` its `RSTn` — the
    /// driver pulses reset itself during init.
    ///
    /// `ipv4_static` is the stored `SSH_STAMP_IPV4` address. Without one the
    /// board asks for a DHCP lease and falls back to
    /// [`ssh_stamp::ipv4::DEFAULT_ADDRESS`] when none comes.
    #[must_use]
    pub fn new(
        spawner: Spawner,
        mac: [u8; 6],
        seed: u64,
        ipv4_static: Option<StaticConfigV4>,
        spi: W6300Spi,
        int: Input<'static>,
        reset: Output<'static>,
    ) -> Self {
        Self {
            spawner,
            mac,
            seed,
            ipv4_static,
            parts: Some((spi, int, reset)),
        }
    }
}

impl NetworkProviderHal for W6300Ethernet {
    async fn bring_up(&mut self) -> Result<Stack<'static>, HalError> {
        let init_failed = || HalError::Network(NetworkError::Initialization);
        // `bring_up` may only run once: the hardware is moved into the driver.
        let (mut spi, int, reset) = self.parts.take().ok_or_else(init_failed)?;

        info!(
            "W6300: MAC {}, SPI {} Hz",
            Mac(self.mac),
            spi.bus().sck_hz()
        );
        probe_w6300(&mut spi).await;

        let state = ETH_STATE.init(State::<2, 2>::new());
        let (device, runner) =
            embassy_net_wiznet::new::<2, 2, W6300, _, _, _>(self.mac, state, spi, int, reset)
                .await
                .map_err(|e| {
                    // Almost always either the SPI wiring/clock or a chip
                    // that never left reset: the driver checks VERSIONR
                    // before anything else.
                    warn!("W6300 init failed ({e:?}); check SPI wiring, clock and RSTn");
                    init_failed()
                })?;

        self.spawner
            .spawn(ethernet_task(runner).map_err(|_| init_failed())?);

        let (stack, net_runner) = net::new_stack(device, self.seed, self.ipv4_static.as_ref());
        self.spawner
            .spawn(net_task(net_runner).map_err(|_| init_failed())?);

        net::wait_for_address(stack, self.ipv4_static.is_some()).await?;
        Ok(stack)
    }
}
