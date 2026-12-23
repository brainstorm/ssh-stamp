// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! IPv4 bring-up shared by the `WiFi` and Ethernet ports: what to configure
//! the network stack with, and how to wait until it is reachable.

use embassy_net::{Config, ConfigV4, DhcpConfig, Ipv4Cidr, Stack, StaticConfigV4};
use embassy_time::{Duration, with_timeout};
use log::{error, info, warn};
use ssh_stamp_hal::NetworkError;

use crate::ipv4;

/// The stack configuration for joining an existing network: the stored
/// `SSH_STAMP_IPV4` address if there is one, DHCP otherwise.
#[must_use]
pub fn client_config(ipv4_static: Option<&StaticConfigV4>) -> Config {
    match ipv4_static {
        Some(config) => Config::ipv4_static(config.clone()),
        None => Config::dhcpv4(DhcpConfig::default()),
    }
}

/// The stack configuration for an access point on `address`, which is also
/// its clients' gateway.
#[must_use]
pub fn access_point_config(address: Ipv4Cidr) -> Config {
    Config::ipv4_static(StaticConfigV4 {
        address,
        gateway: Some(address.address()),
        dns_servers: Default::default(),
    })
}

/// Waits for the link and then an address on a stack that was given
/// [`client_config`], and returns the address.
///
/// Without a DHCP lease in `dhcp_timeout` it falls back to
/// [`ipv4::DEFAULT_ADDRESS`], so the board stays reachable when attached
/// directly to a computer or to a network without a DHCP server.
///
/// The link comes first because a static address counts as configured even
/// with nothing on the other end.
///
/// # Errors
///
/// [`NetworkError::NoLink`] if there is no link in `link_timeout`, and
/// [`NetworkError::NoAddress`] if no address can be configured.
pub async fn wait_for_address(
    stack: Stack<'static>,
    link_timeout: Duration,
    dhcp_timeout: Duration,
) -> Result<Ipv4Cidr, NetworkError> {
    info!(
        "Network: waiting for link (up to {}s)",
        link_timeout.as_secs()
    );
    if with_timeout(link_timeout, stack.wait_link_up())
        .await
        .is_err()
    {
        error!("Network: no link after {}s", link_timeout.as_secs());
        return Err(NetworkError::NoLink);
    }

    info!(
        "Network: link up, waiting for an address (up to {}s)",
        dhcp_timeout.as_secs()
    );
    if with_timeout(dhcp_timeout, stack.wait_config_up())
        .await
        .is_err()
    {
        warn!(
            "Network: no DHCP lease after {}s, falling back to {} \
             (set SSH_STAMP_IPV4 to choose another)",
            dhcp_timeout.as_secs(),
            ipv4::DEFAULT_ADDRESS,
        );
        stack.set_config_v4(ConfigV4::Static(ipv4::fallback_config()));
    }

    let Some(config) = stack.config_v4() else {
        error!("Network: no IPv4 address");
        return Err(NetworkError::NoAddress);
    };
    info!("Network: IPv4 {} (ssh to port 22)", config.address);
    Ok(config.address)
}
