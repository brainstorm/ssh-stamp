// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Wired Ethernet through a W5500 module on SPI2, behind the generic
//! [`NetworkProviderHal`].
//!
//! The chip only moves frames (`MACRAW`); TCP/IP is `embassy-net`'s. The
//! board joins the network like any client, over DHCP, and falls back to a
//! fixed address where nobody hands one out.

use core::net::Ipv4Addr;

use bao1x_embassy::gpio::AsyncInput;
use bao1x_embassy::hal::gpio::pin::{Input, Output, PC03, PC07, PC08, Pin};
use bao1x_embassy::spi::Spi;
use embassy_executor::Spawner;
use embassy_net::{Config, ConfigV4, Ipv4Cidr, Stack, StackResources, StaticConfigV4};
use embassy_net_wiznet::chip::W5500;
use embassy_net_wiznet::{Device, Runner, State};
use embassy_time::{Delay, Duration, with_timeout};
use embedded_hal_bus::spi::ExclusiveDevice;
use log::{error, info, warn};
use ssh_stamp::json;
use ssh_stamp_hal::{HalError, NetworkProviderHal, WifiError};
use static_cell::StaticCell;

use crate::rng;

/// Within the 33.3 MHz the W5500 guarantees, with room for jumper wires.
pub const SPI_MAX_HZ: u32 = 20_000_000;

const DHCP_TIMEOUT: Duration = Duration::from_secs(20);

/// The shared error type has no name for a network that is not Wi-Fi.
const FAILED: HalError = HalError::Wifi(WifiError::Initialization);

type Bus = ExclusiveDevice<Spi, Pin<PC03, Output>, Delay>;
type Interrupt = AsyncInput<PC07>;
type Reset = Pin<PC08, Output>;
type EthernetRunner = Runner<'static, W5500, Bus, Interrupt, Reset>;

/// What the module is wired to.
pub struct Wiring {
    pub spi: Spi,
    pub cs: Pin<PC03, Output>,
    pub interrupt: Pin<PC07, Input>,
    pub reset: Reset,
}

/// A W5500 module, before it is brought up.
pub struct Ethernet {
    spawner: Spawner,
    mac: [u8; 6],
    address: Option<StaticConfigV4>,
    fallback: Ipv4Addr,
    parts: Option<(Bus, Interrupt, Reset)>,
}

impl Ethernet {
    /// Without a stored `address` the board asks for a DHCP lease, and takes
    /// `fallback`, in a /24, if none comes.
    ///
    /// # Errors
    ///
    /// If the pin interrupts are all in use.
    pub fn new(
        spawner: Spawner,
        mac: [u8; 6],
        address: Option<StaticConfigV4>,
        fallback: Ipv4Addr,
        wiring: Wiring,
    ) -> Result<Self, HalError> {
        let bus = ExclusiveDevice::new(wiring.spi, wiring.cs, Delay).map_err(|_| FAILED)?;
        let interrupt = AsyncInput::new(wiring.interrupt).ok_or(FAILED)?;
        Ok(Self {
            spawner,
            mac,
            address,
            fallback,
            parts: Some((bus, interrupt, wiring.reset)),
        })
    }
}

impl NetworkProviderHal for Ethernet {
    async fn bring_up(&mut self) -> Result<Stack<'static>, HalError> {
        static STATE: StaticCell<State<4, 4>> = StaticCell::new();
        static RESOURCES: StaticCell<StackResources<3>> = StaticCell::new();

        let (bus, interrupt, reset) = self.parts.take().ok_or(FAILED)?;
        let state = STATE.init(State::new());
        let (device, runner) = embassy_net_wiznet::new(self.mac, state, bus, interrupt, reset)
            .await
            .map_err(|e| {
                // The chip's version is the first thing read: 0x00 or 0xff
                // means that nothing answered.
                error!("W5500: {e:?}; check its wiring and power");
                FAILED
            })?;
        self.spawner
            .spawn(ethernet_task(runner).map_err(|_| FAILED)?);

        let config = match &self.address {
            Some(address) => Config::ipv4_static(address.clone()),
            None => Config::dhcpv4(Default::default()),
        };
        let seed = u64::from_le_bytes(rng::array()?);
        let (stack, runner) =
            embassy_net::new(device, config, RESOURCES.init(StackResources::new()), seed);
        self.spawner.spawn(net_task(runner).map_err(|_| FAILED)?);

        info!("Ethernet: waiting for a cable");
        stack.wait_link_up().await;
        if with_timeout(DHCP_TIMEOUT, stack.wait_config_up())
            .await
            .is_err()
        {
            warn!("Ethernet: no DHCP lease, using {}", self.fallback);
            stack.set_config_v4(ConfigV4::Static(StaticConfigV4 {
                address: Ipv4Cidr::new(self.fallback, 24),
                gateway: None,
                dns_servers: Default::default(),
            }));
            stack.wait_config_up().await;
        }
        let ip = stack.config_v4().ok_or(FAILED)?.address.address();
        info!(
            "{}",
            json::Pretty::new(json::NetUp {
                ssid: "",
                role: "ethernet",
                ip,
            })
        );
        Ok(stack)
    }
}

#[embassy_executor::task]
async fn ethernet_task(runner: EthernetRunner) -> ! {
    runner.run().await
}

#[embassy_executor::task]
async fn net_task(mut runner: embassy_net::Runner<'static, Device<'static>>) -> ! {
    runner.run().await
}
