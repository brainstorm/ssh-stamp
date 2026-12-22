// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Wired IPv4 bring-up: link, then a static address, DHCP or the fallback.
//!
//! Nothing here knows which Ethernet controller is fitted. The controller's
//! module starts its driver, passes the resulting device to [`new_stack`],
//! spawns the runner it gets back and then calls [`wait_for_address`].

use embassy_net::driver::Driver;
use embassy_net::{Config as NetConfig, ConfigV4, Runner, Stack, StackResources, StaticConfigV4};
use embassy_time::{Duration, with_timeout};
use log::{error, info, warn};
use ssh_stamp::ipv4;
use ssh_stamp_hal::{HalError, NetworkError};
use static_cell::StaticCell;

/// How long to wait for the PHY to report a link before giving up.
///
/// The link either comes up in a second or two or something is wrong; a
/// board with no cable should say so rather than hang forever.
const LINK_TIMEOUT: Duration = Duration::from_secs(20);

/// How long to wait for a DHCP lease.
///
/// Generous: some switches hold a port down for several seconds of
/// spanning-tree learning before forwarding the first DISCOVER.
const DHCP_TIMEOUT: Duration = Duration::from_secs(45);

static RESOURCES: StaticCell<StackResources<3>> = StaticCell::new();

/// Creates the network stack on `device`. Call once per boot.
///
/// `ipv4_static` is used instead of DHCP when set. The caller spawns the
/// runner, since Embassy tasks cannot be generic over the driver.
pub fn new_stack<D: Driver>(
    device: D,
    seed: u64,
    ipv4_static: Option<&StaticConfigV4>,
) -> (Stack<'static>, Runner<'static, D>) {
    let net_config = match ipv4_static {
        Some(s) => NetConfig::ipv4_static(s.clone()),
        None => NetConfig::dhcpv4(embassy_net::DhcpConfig::default()),
    };
    embassy_net::new(
        device,
        net_config,
        RESOURCES.init(StackResources::<3>::new()),
        seed,
    )
}

/// Waits for the link and an address.
///
/// `has_static` says that [`new_stack`] got a static address. Without one, no
/// DHCP lease means falling back to [`ssh_stamp::ipv4::DEFAULT_ADDRESS`].
///
/// # Errors
///
/// [`HalError::Network`] if the link never comes up or no address can be
/// configured.
pub async fn wait_for_address(stack: Stack<'static>, has_static: bool) -> Result<(), HalError> {
    // Bounded and logged rather than a bare await: these two calls
    // block forever on a board with no cable, an unsupported PHY bit or
    // no DHCP server, and a silent hang gives no clue which it was.
    info!(
        "Ethernet: waiting for link (up to {}s)",
        LINK_TIMEOUT.as_secs()
    );
    if with_timeout(LINK_TIMEOUT, stack.wait_link_up())
        .await
        .is_err()
    {
        error!(
            "Ethernet: no link after {}s. Check the cable, and compare the \
             driver's PHY status above against what the other end reports.",
            LINK_TIMEOUT.as_secs()
        );
        return Err(HalError::Network(NetworkError::NoLink));
    }

    if has_static {
        info!("Ethernet: link up, using the static IPv4 set by SSH_STAMP_IPV4");
    } else {
        info!(
            "Ethernet: link up, requesting DHCP lease (up to {}s)",
            DHCP_TIMEOUT.as_secs()
        );
        if with_timeout(DHCP_TIMEOUT, stack.wait_config_up())
            .await
            .is_err()
        {
            // Directly attached to a laptop, or on a segment with no DHCP
            // server: take the build-time default so the board is still
            // reachable.
            warn!(
                "Ethernet: no DHCP lease after {}s, falling back to {} \
                 (set SSH_STAMP_IPV4 to choose another)",
                DHCP_TIMEOUT.as_secs(),
                ipv4::DEFAULT_ADDRESS,
            );
            stack.set_config_v4(ConfigV4::Static(ipv4::fallback_config()));
        }
    }

    // Applying a static config completes immediately, but wait so the
    // address is actually live before anything binds to it.
    if with_timeout(Duration::from_secs(5), stack.wait_config_up())
        .await
        .is_err()
    {
        error!("Ethernet: static IPv4 did not come up");
        return Err(HalError::Network(NetworkError::NoAddress));
    }

    if let Some(cfg) = stack.config_v4() {
        info!("Ethernet: IPv4 {} (ssh to port 22)", cfg.address);
    }

    Ok(())
}
