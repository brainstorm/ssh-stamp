// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Wired IPv4 bring-up: link, then a static address, DHCP or the fallback.
//!
//! Nothing here knows which Ethernet controller is fitted. The controller's
//! module starts its driver, passes the resulting device to [`new_stack`],
//! spawns the runner it gets back and then calls [`wait_for_address`].

use embassy_net::driver::Driver;
use embassy_net::{Runner, Stack, StackResources, StaticConfigV4};
use embassy_time::Duration;
use ssh_stamp::net;
use ssh_stamp_hal::HalError;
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
    embassy_net::new(
        device,
        net::client_config(ipv4_static),
        RESOURCES.init(StackResources::<3>::new()),
        seed,
    )
}

/// Waits for the link and an address, see [`net::wait_for_address`].
///
/// # Errors
///
/// [`HalError::Network`] if the link never comes up or no address can be
/// configured.
pub async fn wait_for_address(stack: Stack<'static>) -> Result<(), HalError> {
    net::wait_for_address(stack, LINK_TIMEOUT, DHCP_TIMEOUT)
        .await
        .map_err(HalError::Network)?;
    Ok(())
}
