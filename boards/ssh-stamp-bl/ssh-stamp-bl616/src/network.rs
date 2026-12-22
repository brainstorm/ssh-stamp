// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The BL616 radio behind the generic [`NetworkProviderHal`] and [`WifiHal`].
//!
//! Both modes are bl-hal's pure-Rust 802.11 and WPA2:
//!
//! * **Access point** (no station SSID stored): a WPA2-PSK soft AP through
//!   [`SoftApNetDriver`], the stored `SSH_STAMP_IPV4` address or
//!   [`ipv4::DEFAULT_ADDRESS`], and a DHCP server for clients.
//! * **Station**: scan channels 1–13 for the stored SSID, join the strongest
//!   match with WPA2 and use the stored `SSH_STAMP_IPV4` address, or take one
//!   over DHCP, falling back to [`ipv4::DEFAULT_ADDRESS`] without a lease.
//!   [`WifiNetDriver`] rejoins on its own if the link drops later.
//!
//! The BL616 radio is 2.4 GHz only. A 5 GHz band setting is ignored with a
//! warning, as on the 2.4 GHz-only ESP32s: refusing it would leave a board
//! that was provisioned with one unable to boot.

use core::net::{Ipv4Addr, SocketAddrV4};

use bl_hal::wifi::{
    ApInfo, Error as RadioError, RATE_54M_OFDM, Reassociate, SoftAp, SoftApConfig, SoftApEntropy,
    SoftApNetDriver, SoftApSecurity, Wifi, WifiNetDriver,
};
use edge_dhcp::io::{self, DEFAULT_SERVER_PORT};
use edge_dhcp::server::{Server, ServerOptions};
use edge_nal::UdpBind;
use edge_nal_embassy::{Udp, UdpBuffers};
use embassy_executor::Spawner;
use embassy_net::{
    Config, ConfigV4, DhcpConfig, Ipv4Cidr, Runner, Stack, StackResources, StaticConfigV4,
};
use embassy_time::{Duration, Timer, with_timeout};
use heapless::String;
use log::{error, info, warn};
use ssh_stamp::ipv4;
use ssh_stamp::json;
use ssh_stamp::settings::STATION_MODE_MAX_RETRY_SECONDS;
use ssh_stamp_hal::{
    BandMode, HalError, NetworkProviderHal, WifiApConfigStatic, WifiError, WifiHal,
};
use static_cell::StaticCell;

use crate::{Irqs, rng};

/// Channel used when the stored one is outside 1–13.
const DEFAULT_CHANNEL: u8 = 6;
/// Beacon interval, in 1.024 ms time units.
const BEACON_INTERVAL_TU: u16 = 100;
/// How long to listen on each channel when looking for the station's AP.
const SCAN_MS: u32 = 150;
/// Budget for the first WPA2 join, which includes the 4-way handshake.
const JOIN_TIMEOUT_MS: u32 = 5000;

fn init_failed<E: core::fmt::Debug>(what: &str) -> impl FnOnce(E) -> HalError + '_ {
    move |e| {
        error!("wifi: {what}: {e:?}");
        HalError::Wifi(WifiError::Initialization)
    }
}

/// The BL616 radio, before and while it is brought up.
pub struct Bl616Wifi {
    spawner: Spawner,
    wifi: Option<Wifi<'static>>,
    config: Option<WifiApConfigStatic>,
    ipv4_static: Option<StaticConfigV4>,
}

impl Bl616Wifi {
    /// Wrap a radio from `bl_hal::wb::Wb::into_wifi`. `ipv4_static`
    /// is the stored `SSH_STAMP_IPV4` address, if any.
    #[must_use]
    pub fn new(spawner: Spawner, wifi: Wifi<'static>, ipv4_static: Option<StaticConfigV4>) -> Self {
        Self {
            spawner,
            wifi: Some(wifi),
            config: None,
            ipv4_static,
        }
    }

    async fn start_ap(
        &mut self,
        wifi: Wifi<'static>,
        cfg: &WifiApConfigStatic,
        seed: u64,
    ) -> Result<Stack<'static>, HalError> {
        static RESOURCES: StaticCell<StackResources<3>> = StaticCell::new();

        let channel = if (1..=13).contains(&cfg.channel) {
            cfg.channel
        } else {
            DEFAULT_CHANNEL
        };
        // Independent secrets: the group keys are handed to every client,
        // `secret` never leaves the AP.
        let entropy = SoftApEntropy {
            gtk: rng::array()?,
            igtk: rng::array()?,
            secret: rng::array()?,
        };
        let ap = SoftAp::new(
            cfg.mac,
            &SoftApConfig {
                ssid: cfg.ap_ssid.as_bytes(),
                channel,
                beacon_interval_tu: BEACON_INTERVAL_TU,
                security: SoftApSecurity::Wpa2Psk(cfg.ap_password.as_bytes()),
            },
            entropy,
        )
        .map_err(init_failed("soft AP"))?;
        let driver = SoftApNetDriver::new(wifi, ap, Irqs).map_err(init_failed("AP mode"))?;

        let address = ipv4::address_or_default(self.ipv4_static.as_ref());
        let net = Config::ipv4_static(StaticConfigV4 {
            address,
            gateway: Some(address.address()),
            dns_servers: Default::default(),
        });
        let (stack, runner) =
            embassy_net::new(driver, net, RESOURCES.init(StackResources::new()), seed);
        self.spawner
            .spawn(ap_runner(runner).map_err(init_failed("ap_runner"))?);
        self.spawner
            .spawn(dhcp_server(stack, address).map_err(init_failed("dhcp_server"))?);

        stack.wait_link_up().await;
        info!(
            "{}",
            json::Pretty::new(json::NetUp {
                ssid: cfg.ap_ssid.as_str(),
                role: "ap",
                ip: address.address(),
            })
        );
        Ok(stack)
    }

    async fn start_station(
        &mut self,
        mut wifi: Wifi<'static>,
        cfg: &WifiApConfigStatic,
        seed: u64,
    ) -> Result<Stack<'static>, HalError> {
        static RESOURCES: StaticCell<StackResources<3>> = StaticCell::new();
        static STATION: StaticCell<Station> = StaticCell::new();

        let station_failed = |what: &str| {
            warn!("wifi: station: {what}");
            HalError::Wifi(WifiError::StationMode)
        };

        wifi.set_data_rate(RATE_54M_OFDM);
        let mut station = Station {
            ssid: cfg.sta_ssid.clone(),
            password: cfg.sta_password.clone(),
            ap: ApInfo::EMPTY,
            scan: None,
        };
        station.ap = station
            .scan_all(&mut wifi)
            .ok_or_else(|| station_failed("no access point with that SSID"))?;
        station
            .join(&mut wifi, JOIN_TIMEOUT_MS)
            .map_err(|_| station_failed("join failed"))?;

        let driver = WifiNetDriver::new(wifi, Irqs).with_recovery(STATION.init(station));
        let net = match &self.ipv4_static {
            Some(config) => {
                info!("wifi: station using static IPv4 {}", config.address);
                Config::ipv4_static(config.clone())
            }
            None => Config::dhcpv4(DhcpConfig::default()),
        };
        let (stack, runner) =
            embassy_net::new(driver, net, RESOURCES.init(StackResources::new()), seed);
        self.spawner
            .spawn(sta_runner(runner).map_err(init_failed("sta_runner"))?);

        let budget = Duration::from_secs(u64::from(STATION_MODE_MAX_RETRY_SECONDS));
        if with_timeout(budget, stack.wait_config_up()).await.is_err() {
            if self.ipv4_static.is_some() || !stack.is_link_up() {
                return Err(station_failed("no connection"));
            }
            warn!(
                "wifi: station: no DHCP lease after {STATION_MODE_MAX_RETRY_SECONDS}s, \
                 falling back to {} (set SSH_STAMP_IPV4 to choose another)",
                ipv4::DEFAULT_ADDRESS
            );
            stack.set_config_v4(ConfigV4::Static(ipv4::fallback_config()));
            with_timeout(budget, stack.wait_config_up())
                .await
                .map_err(|_| station_failed("no address"))?;
        }
        if let Some(config) = stack.config_v4() {
            info!(
                "{}",
                json::Pretty::new(json::NetUp {
                    ssid: cfg.sta_ssid.as_str(),
                    role: "station",
                    ip: config.address.address(),
                })
            );
        }
        Ok(stack)
    }
}

impl WifiHal for Bl616Wifi {
    fn configure_ap(&mut self, config: WifiApConfigStatic) -> Result<(), HalError> {
        if matches!(config.band, BandMode::Band5G) {
            warn!("wifi: the BL616 radio is 2.4 GHz only, ignoring the 5 GHz band setting");
        }
        self.config = Some(config);
        Ok(())
    }
}

impl NetworkProviderHal for Bl616Wifi {
    async fn bring_up(&mut self) -> Result<Stack<'static>, HalError> {
        let cfg = self
            .config
            .take()
            .ok_or(HalError::Wifi(WifiError::Initialization))?;
        let mut wifi = self
            .wifi
            .take()
            .ok_or(HalError::Wifi(WifiError::Initialization))?;
        wifi.set_mac_address(cfg.mac);
        let seed = u64::from_le_bytes(rng::array()?);

        if cfg.sta_ssid.is_empty() {
            self.start_ap(wifi, &cfg, seed).await
        } else {
            self.start_station(wifi, &cfg, seed).await
        }
    }
}

/// The station's target network, and the policy [`WifiNetDriver`] follows to
/// rejoin it.
struct Station {
    ssid: String<32>,
    password: String<63>,
    ap: ApInfo,
    /// While rediscovering: the next channel to scan and the best match yet.
    scan: Option<(u8, Option<ApInfo>)>,
}

impl Station {
    /// Fold the matches on `channel` into `best`, keeping the strongest.
    fn scan_channel(&self, wifi: &mut Wifi<'_>, channel: u8, best: &mut Option<ApInfo>) {
        let mut aps = [ApInfo::EMPTY; 16];
        let Ok(stats) = wifi.scan_channel(channel, SCAN_MS, &mut aps) else {
            return;
        };
        for ap in &aps[..stats.aps_found] {
            if ap.ssid_str() == self.ssid.as_str()
                && (1..=13).contains(&ap.channel)
                && best.is_none_or(|b| ap.rssi_dbm > b.rssi_dbm)
            {
                *best = Some(*ap);
            }
        }
    }

    /// The strongest access point with our SSID on any channel.
    fn scan_all(&self, wifi: &mut Wifi<'_>) -> Option<ApInfo> {
        let mut best = None;
        for channel in 1..=13 {
            self.scan_channel(wifi, channel, &mut best);
        }
        best
    }

    /// One join attempt with a fresh nonce.
    fn join(&mut self, wifi: &mut Wifi<'_>, timeout_ms: u32) -> Result<u16, RadioError> {
        if self.password.is_empty() {
            return wifi.connect_open(&self.ap, timeout_ms);
        }
        let snonce = rng::array().map_err(|_| RadioError::ConnectFailed)?;
        wifi.connect_wpa2(&self.ap, self.password.as_bytes(), snonce, timeout_ms)
    }
}

impl Reassociate for Station {
    fn poll_discovery(&mut self, wifi: &mut Wifi<'_>) -> core::task::Poll<Result<(), RadioError>> {
        use core::task::Poll;
        let Some((channel, mut best)) = self.scan.take() else {
            return Poll::Ready(Ok(()));
        };
        self.scan_channel(wifi, channel, &mut best);
        if channel < 13 {
            self.scan = Some((channel + 1, best));
            return Poll::Pending;
        }
        let Some(ap) = best else {
            // Start over on the next attempt.
            self.scan = Some((1, None));
            return Poll::Ready(Err(RadioError::ConnectFailed));
        };
        self.ap = ap;
        Poll::Ready(Ok(()))
    }

    fn rejoin(&mut self, wifi: &mut Wifi<'_>) -> Result<(), RadioError> {
        // Retry the known AP once; if that fails, rescan before the next try.
        self.scan = Some((1, None));
        self.join(wifi, 750)?;
        if !wifi.send_null_data()? {
            return Err(RadioError::ConnectFailed);
        }
        self.scan = None;
        Ok(())
    }
}

#[embassy_executor::task]
async fn ap_runner(mut runner: Runner<'static, SoftApNetDriver<'static>>) {
    runner.run().await;
}

#[embassy_executor::task]
async fn sta_runner(mut runner: Runner<'static, WifiNetDriver<'static>>) {
    runner.run().await;
}

/// DHCP server for the access point's clients.
#[embassy_executor::task]
async fn dhcp_server(stack: Stack<'static>, cidr: Ipv4Cidr) {
    let ip = cidr.address();
    let mut buf = [0u8; 1500];
    let mut gw_buf = [Ipv4Addr::UNSPECIFIED];

    let buffers = UdpBuffers::<3, 1024, 1024, 10>::new();
    let unbound_socket = Udp::new(stack, &buffers);
    let mut bound_socket = match unbound_socket
        .bind(core::net::SocketAddr::V4(SocketAddrV4::new(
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
