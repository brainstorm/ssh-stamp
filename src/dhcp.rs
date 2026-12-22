// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The DHCP server for the clients of a port's `WiFi` access point.

use core::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

use edge_dhcp::io::{self, DEFAULT_SERVER_PORT};
use edge_dhcp::server::{Server, ServerOptions};
use edge_nal::UdpBind;
use edge_nal_embassy::{Udp, UdpBuffers};
use embassy_net::{Ipv4Cidr, Stack};
use embassy_time::{Duration, Timer};
use log::{error, warn};

use crate::ipv4;

/// Leases addresses from [`ipv4::lease_range`] on `stack`, whose own address
/// is `cidr`. Await this from a task of its own; it only returns if the
/// server's socket cannot be bound.
pub async fn serve(stack: Stack<'static>, cidr: Ipv4Cidr) {
    let ip = cidr.address();
    let mut buf = [0u8; 1500];
    let mut gw_buf = [Ipv4Addr::UNSPECIFIED];

    let buffers = UdpBuffers::<3, 1024, 1024, 10>::new();
    let unbound_socket = Udp::new(stack, &buffers);
    let mut bound_socket = match unbound_socket
        .bind(SocketAddr::V4(SocketAddrV4::new(
            Ipv4Addr::UNSPECIFIED,
            DEFAULT_SERVER_PORT,
        )))
        .await
    {
        Ok(socket) => socket,
        Err(e) => {
            warn!("Failed to bind DHCP server socket: {e:?}");
            return;
        }
    };

    let mut options = ServerOptions::new(ip, Some(&mut gw_buf));
    options.subnet = Some(ipv4::netmask(cidr));

    let (range_start, range_end) = ipv4::lease_range(ip);

    loop {
        let mut server = Server::<_, 64>::new_with_et(ip);
        server.range_start = range_start;
        server.range_end = range_end;

        if let Err(e) = io::server::run(&mut server, &options, &mut bound_socket, &mut buf).await {
            error!("DHCP server error: {e:?}");
        }
        Timer::after(Duration::from_millis(500)).await;
    }
}
