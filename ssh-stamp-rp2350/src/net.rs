// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Wired IPv4 bring-up: link, then a static address, DHCP or the fallback.
//!
//! Nothing here knows which Ethernet controller is fitted. The controller's
//! module (e.g. [`crate::w6300`]) starts its driver and passes the resulting
//! device to [`bring_up`].

use embassy_executor::Spawner;
use embassy_net::{Config as NetConfig, ConfigV4, Stack, StackResources, StaticConfigV4};
use embassy_time::{Duration, with_timeout};
use log::{error, info, warn};
use ssh_stamp::ipv4;
use ssh_stamp_hal::{HalError, NetworkError};
use static_cell::StaticCell;

/// The network device the stack runs on. Embassy tasks cannot be generic, so
/// this names the one driver in use.
pub type EthernetDevice = embassy_net_wiznet::Device<'static>;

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

/// Pumps the embassy-net stack (ARP, DHCP, TCP timers).
#[embassy_executor::task]
async fn net_task(mut runner: embassy_net::Runner<'static, EthernetDevice>) -> ! {
    runner.run().await
}

/// Starts the network stack on `device` and waits for it to get an address.
///
/// `ipv4_static` is used instead of DHCP when set. Without it, no lease means
/// falling back to [`ssh_stamp::ipv4::DEFAULT_ADDRESS`]. Call once per boot.
///
/// # Errors
///
/// [`HalError::Network`] if the link never comes up, no address can be
/// configured, or the stack task cannot be spawned.
pub async fn bring_up(
    spawner: Spawner,
    device: EthernetDevice,
    seed: u64,
    ipv4_static: Option<&StaticConfigV4>,
) -> Result<Stack<'static>, HalError> {
    let init_failed = || HalError::Network(NetworkError::Initialization);

    let net_config = match ipv4_static {
        Some(s) => NetConfig::ipv4_static(s.clone()),
        None => NetConfig::dhcpv4(embassy_net::DhcpConfig::default()),
    };
    let (stack, net_runner) = embassy_net::new(
        device,
        net_config,
        RESOURCES.init(StackResources::<3>::new()),
        seed,
    );

    spawner.spawn(net_task(net_runner).map_err(|_| init_failed())?);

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

    if ipv4_static.is_some() {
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

    Ok(stack)
}
