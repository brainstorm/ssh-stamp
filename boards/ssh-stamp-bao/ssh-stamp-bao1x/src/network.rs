// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! IP over the USB link, behind the generic [`NetworkProviderHal`].
//!
//! The board has a static address and leases one to the host. The lease names
//! no gateway and no DNS server: there is nothing behind the board, and a host
//! given a gateway would send its Internet traffic there.

use core::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

use edge_dhcp::io::{self, DEFAULT_SERVER_PORT};
use edge_dhcp::server::{Server, ServerOptions};
use edge_nal::UdpBind;
use edge_nal_embassy::{Udp, UdpBuffers};
use embassy_executor::Spawner;
use embassy_net::{Config, Ipv4Cidr, Runner, Stack, StackResources, StaticConfigV4};
use embassy_time::{Duration, Timer};
use log::{error, info};
use ssh_stamp::json;
use ssh_stamp_hal::{HalError, NetworkProviderHal, WifiError};
use static_cell::StaticCell;

use crate::rng;
use crate::usb::Device;

/// The shared error type has no name for a network that is not Wi-Fi.
const FAILED: HalError = HalError::Wifi(WifiError::Initialization);

/// The USB network link, before it is brought up.
pub struct UsbNetwork {
    spawner: Spawner,
    device: Option<Device>,
    address: Ipv4Addr,
}

impl UsbNetwork {
    /// `address` is the board's own, in a /24.
    #[must_use]
    pub fn new(spawner: Spawner, device: Device, address: Ipv4Addr) -> Self {
        Self {
            spawner,
            device: Some(device),
            address,
        }
    }
}

impl NetworkProviderHal for UsbNetwork {
    async fn bring_up(&mut self) -> Result<Stack<'static>, HalError> {
        static RESOURCES: StaticCell<StackResources<3>> = StaticCell::new();

        let device = self.device.take().ok_or(FAILED)?;
        let seed = u64::from_le_bytes(rng::array()?);
        let config = Config::ipv4_static(StaticConfigV4 {
            address: Ipv4Cidr::new(self.address, 24),
            gateway: None,
            dns_servers: Default::default(),
        });
        let (stack, runner) =
            embassy_net::new(device, config, RESOURCES.init(StackResources::new()), seed);
        self.spawner.spawn(net_task(runner).map_err(|_| FAILED)?);
        self.spawner
            .spawn(dhcp_server(stack, self.address).map_err(|_| FAILED)?);

        stack.wait_link_up().await;
        info!(
            "{}",
            json::Pretty::new(json::NetUp {
                ssid: "",
                role: "usb",
                ip: self.address,
            })
        );
        Ok(stack)
    }
}

#[embassy_executor::task]
async fn net_task(mut runner: Runner<'static, Device>) {
    runner.run().await;
}

#[embassy_executor::task]
async fn dhcp_server(stack: Stack<'static>, ip: Ipv4Addr) {
    let mut buf = [0u8; 1500];
    let buffers = UdpBuffers::<1, 1024, 1024, 4>::new();
    let udp = Udp::new(stack, &buffers);
    let any = SocketAddr::V4(SocketAddrV4::new(
        Ipv4Addr::UNSPECIFIED,
        DEFAULT_SERVER_PORT,
    ));
    let mut socket = match udp.bind(any).await {
        Ok(socket) => socket,
        Err(e) => {
            error!("DHCP server: {e:?}");
            return;
        }
    };
    loop {
        if let Err(e) = io::server::run(
            &mut Server::<_, 8>::new_with_et(ip),
            &ServerOptions::new(ip, None),
            &mut socket,
            &mut buf,
        )
        .await
        {
            error!("DHCP server: {e:?}");
        }
        Timer::after(Duration::from_millis(500)).await;
    }
}
