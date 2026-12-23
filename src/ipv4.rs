// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! IPv4 addressing: the build-time default and the per-device override.
//!
//! Two knobs, from coarse to fine:
//!
//! - **Build time**: `SSH_STAMP_CONFIG_IPV4_ADDRESS` (default
//!   `192.168.4.1/24`) sets [`DEFAULT_ADDRESS`]. The `WiFi` access point
//!   serves on it, and wired boards fall back to it when no DHCP server
//!   answers. A malformed value fails the build, not the boot.
//! - **Per device**: the `SSH_STAMP_IPV4` SSH env var, parsed by
//!   [`parse_env`] and stored in
//!   [`SSHStampConfig::ipv4_static`](crate::config::SSHStampConfig::ipv4_static).
//!   When set it wins over both DHCP and the build default; `dhcp` clears it.

use core::net::Ipv4Addr;
use core::str::FromStr;

use embassy_net::{Ipv4Cidr, StaticConfigV4};
use esp_config::esp_config_str;

/// Widest prefix accepted.
pub const MIN_PREFIX: u8 = 8;

/// Narrowest prefix accepted.
///
/// The `WiFi` access point's DHCP server leases from its address's `/24` (see
/// [`lease_range`]), so a narrower subnet would hand out addresses outside it.
pub const MAX_PREFIX: u8 = 24;

/// Prefix assumed when an address is given without one.
pub const DEFAULT_PREFIX: u8 = 24;

/// The build-time default address, from `SSH_STAMP_CONFIG_IPV4_ADDRESS`.
pub const DEFAULT_ADDRESS: Ipv4Cidr =
    match parse_cidr(esp_config_str!("SSH_STAMP_CONFIG_IPV4_ADDRESS")) {
        Some(cidr) => cidr,
        None => panic!(
            "SSH_STAMP_CONFIG_IPV4_ADDRESS must be a host address with an optional \
             /8 to /24 prefix, e.g. 192.168.4.1/24"
        ),
    };

/// Parses `a.b.c.d[/prefix]` into a host address and its subnet.
///
/// The prefix defaults to [`DEFAULT_PREFIX`] and must lie within
/// [`MIN_PREFIX`]..=[`MAX_PREFIX`]. The subnet's network and broadcast
/// addresses are rejected, since neither can be assigned to the device.
///
/// `const` so the build-time default is checked at compile time.
#[must_use]
pub const fn parse_cidr(text: &str) -> Option<Ipv4Cidr> {
    let bytes = text.as_bytes();
    let mut octets = [0u8; 4];
    let mut prefix = DEFAULT_PREFIX;
    // Fields 0..=3 are the octets, 4 is the prefix.
    let mut field = 0;
    let mut value: u8 = 0;
    let mut digits = 0;
    let mut pos = 0;
    loop {
        let end = pos == bytes.len();
        let byte = if end { 0 } else { bytes[pos] };
        if !end && byte.is_ascii_digit() {
            // Leading zeros are refused because some tools read them as
            // octal; anything past 255 overflows and is refused too.
            if digits == 1 && value == 0 {
                return None;
            }
            value = match value.checked_mul(10) {
                Some(v) => match v.checked_add(byte - b'0') {
                    Some(v) => v,
                    None => return None,
                },
                None => return None,
            };
            digits += 1;
        } else {
            let separator_ok = match field {
                0..=2 => byte == b'.',
                3 => end || byte == b'/',
                _ => end,
            };
            if !separator_ok || digits == 0 {
                return None;
            }
            if field < 4 {
                octets[field] = value;
            } else {
                prefix = value;
            }
            if end {
                break;
            }
            field += 1;
            value = 0;
            digits = 0;
        }
        pos += 1;
    }
    if prefix < MIN_PREFIX || prefix > MAX_PREFIX {
        return None;
    }
    let address = Ipv4Addr::new(octets[0], octets[1], octets[2], octets[3]);
    let host_mask = u32::MAX >> prefix;
    let host = address.to_bits() & host_mask;
    if host == 0 || host == host_mask {
        return None;
    }
    Some(Ipv4Cidr::new(address, prefix))
}

/// Parses an `SSH_STAMP_IPV4` value.
///
/// - `dhcp` or an empty value: `Some(None)`, clearing any static address.
/// - `a.b.c.d[/prefix]`: a static address with no gateway, enough to reach
///   the device from its own subnet.
/// - `a.b.c.d[/prefix],g.g.g.g`: the same with a gateway, which must be
///   another host on that subnet.
///
/// Returns `None` if the value is malformed.
#[must_use]
pub fn parse_env(value: &str) -> Option<Option<StaticConfigV4>> {
    let value = value.trim();
    if value.is_empty() || value.eq_ignore_ascii_case("dhcp") {
        return Some(None);
    }
    let (cidr, gateway) = match value.split_once(',') {
        Some((cidr, gw)) => (cidr.trim(), Some(gw.trim())),
        None => (value, None),
    };
    let address = parse_cidr(cidr)?;
    let gateway = match gateway {
        None => None,
        Some(gw) => {
            let gw = Ipv4Addr::from_str(gw).ok()?;
            if gw == address.address() || !address.contains_addr(&gw) {
                return None;
            }
            Some(gw)
        }
    };
    Some(Some(StaticConfigV4 {
        address,
        gateway,
        // The embassy-net heapless version differs from this crate's, so the
        // type cannot be named here.
        dns_servers: Default::default(),
    }))
}

/// The address the device serves on: the stored static address if any,
/// otherwise [`DEFAULT_ADDRESS`].
#[must_use]
pub fn address_or_default(stored: Option<&StaticConfigV4>) -> Ipv4Cidr {
    stored.map_or(DEFAULT_ADDRESS, |s| s.address)
}

/// The static config a board falls back to when no DHCP server answers:
/// [`DEFAULT_ADDRESS`], with no gateway and no resolver, since whatever is
/// on the other end is on the same subnet.
#[must_use]
pub fn fallback_config() -> StaticConfigV4 {
    StaticConfigV4 {
        address: DEFAULT_ADDRESS,
        gateway: None,
        dns_servers: Default::default(),
    }
}

/// The first and last address the access point's DHCP server may lease.
///
/// `.50`–`.200` of `server`'s `/24`. If `server` itself lies in there, only
/// the longer stretch on one side of it, so its own address is never leased.
#[must_use]
pub const fn lease_range(server: Ipv4Addr) -> (Ipv4Addr, Ipv4Addr) {
    const FIRST: u8 = 50;
    const LAST: u8 = 200;

    let [a, b, c, host] = server.octets();
    let (first, last) = if host < FIRST || host > LAST {
        (FIRST, LAST)
    } else if host - FIRST > LAST - host {
        (FIRST, host - 1)
    } else {
        (host + 1, LAST)
    };
    (Ipv4Addr::new(a, b, c, first), Ipv4Addr::new(a, b, c, last))
}

/// The subnet mask for `cidr`, e.g. `255.255.255.0` for a `/24`.
#[must_use]
pub fn netmask(cidr: Ipv4Cidr) -> Ipv4Addr {
    Ipv4Addr::from_bits(!(u32::MAX >> cidr.prefix_len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cidr(s: &str) -> Option<(Ipv4Addr, u8)> {
        parse_cidr(s).map(|c| (c.address(), c.prefix_len()))
    }

    #[test]
    fn default_is_the_historical_address() {
        assert_eq!(DEFAULT_ADDRESS.address(), Ipv4Addr::new(192, 168, 4, 1));
        assert_eq!(DEFAULT_ADDRESS.prefix_len(), 24);
    }

    #[test]
    fn accepts_addresses_with_and_without_prefix() {
        assert_eq!(
            cidr("10.0.2.50/24"),
            Some((Ipv4Addr::new(10, 0, 2, 50), 24))
        );
        assert_eq!(cidr("10.0.2.50"), Some((Ipv4Addr::new(10, 0, 2, 50), 24)));
        assert_eq!(
            cidr("172.16.0.1/16"),
            Some((Ipv4Addr::new(172, 16, 0, 1), 16))
        );
        assert_eq!(cidr("10.1.2.3/8"), Some((Ipv4Addr::new(10, 1, 2, 3), 8)));
    }

    #[test]
    fn rejects_malformed_input() {
        for bad in [
            "",
            "10.0.2",
            "10.0.2.50.1",
            "10.0.2.256",
            "10.0.2.50/",
            "10.0.2.50/33",
            "10.0.2.50/25",
            "10.0.2.50/7",
            "10..2.50",
            "10.0.2.050",
            "a.b.c.d",
            "10.0.2.50 ",
            "10.0.2.50/24/1",
            "1000.0.0.1",
        ] {
            assert_eq!(cidr(bad), None, "{bad:?} should be rejected");
        }
    }

    #[test]
    fn rejects_network_and_broadcast_addresses() {
        assert_eq!(cidr("10.0.2.0/24"), None);
        assert_eq!(cidr("10.0.2.255/24"), None);
        assert_eq!(cidr("10.0.0.0/16"), None);
        assert!(cidr("10.0.2.0/16").is_some());
    }

    #[test]
    fn env_dhcp_clears() {
        assert_eq!(parse_env("dhcp"), Some(None));
        assert_eq!(parse_env("DHCP"), Some(None));
        assert_eq!(parse_env(""), Some(None));
    }

    #[test]
    fn env_static_with_and_without_gateway() {
        let s = parse_env("10.0.2.50/24").unwrap().unwrap();
        assert_eq!(s.address, Ipv4Cidr::new(Ipv4Addr::new(10, 0, 2, 50), 24));
        assert_eq!(s.gateway, None);

        let s = parse_env("10.0.2.50/24, 10.0.2.1").unwrap().unwrap();
        assert_eq!(s.gateway, Some(Ipv4Addr::new(10, 0, 2, 1)));
    }

    #[test]
    fn env_rejects_bad_gateways() {
        assert_eq!(parse_env("10.0.2.50/24,10.0.3.1"), None);
        assert_eq!(parse_env("10.0.2.50/24,10.0.2.50"), None);
        assert_eq!(parse_env("10.0.2.50/24,nope"), None);
        assert_eq!(parse_env("10.0.2.300"), None);
    }

    #[test]
    fn lease_range_never_contains_the_server() {
        let hosts = |host| {
            let (first, last) = lease_range(Ipv4Addr::new(10, 0, 2, host));
            assert_eq!(first.octets()[..3], [10, 0, 2]);
            assert_eq!(last.octets()[..3], [10, 0, 2]);
            (first.octets()[3], last.octets()[3])
        };
        assert_eq!(hosts(1), (50, 200));
        assert_eq!(hosts(50), (51, 200));
        assert_eq!(hosts(200), (50, 199));
        for host in 0..=255 {
            let (first, last) = hosts(host);
            assert!(!(first..=last).contains(&host));
            // At least the 64 leases the server has room for.
            assert!(last - first >= 64);
        }
    }

    #[test]
    fn netmask_matches_prefix() {
        assert_eq!(
            netmask(Ipv4Cidr::new(Ipv4Addr::new(10, 0, 2, 1), 24)),
            Ipv4Addr::new(255, 255, 255, 0)
        );
        assert_eq!(
            netmask(Ipv4Cidr::new(Ipv4Addr::new(10, 0, 0, 1), 16)),
            Ipv4Addr::new(255, 255, 0, 0)
        );
    }
}
