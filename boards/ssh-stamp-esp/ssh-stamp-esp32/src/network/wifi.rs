// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
// SPDX-FileCopyrightText: 2026 Julio Beltran Ortega <jubeormk1@gmail.com>
// SPDX-FileCopyrightText: 2026 Angus Gratton <gus@projectgus.com>
// SPDX-FileCopyrightText: 2026 Sergio Gasquez <sergio.gasquez@gmail.com>
// SPDX-FileCopyrightText: 2026 pancake <pancake@nopcode.org>
// SPDX-FileCopyrightText: 2026 Gabriel Ku Wei Bin <gabriel.ku@fsfe.org>
// SPDX-FileCopyrightText: 2026 Anthony Tambasco <anthony.tambasco@fastmail.com>
// SPDX-FileCopyrightText: 2026 Marko Malenic <mmalenic1@gmail.com>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! `WiFi` implementation for ESP32 family.
//!
//! Wraps `esp-radio` AP-mode `WiFi` behind the generic [`NetworkProviderHal`]
//! and [`WifiHal`] traits so the app layer never names ESP-specific types.

use core::net::Ipv4Addr;
use core::net::SocketAddrV4;
use ssh_stamp::{ipv4, json};

use edge_dhcp::io::{self, DEFAULT_SERVER_PORT};
use edge_dhcp::server::{Server, ServerOptions};
use edge_nal::UdpBind;
use edge_nal_embassy::{Udp, UdpBuffers};
use embassy_executor::Spawner;
use embassy_net::DhcpConfig;
use embassy_net::tcp::TcpSocket;
use embassy_net::{
    ConfigV4, IpListenEndpoint, Ipv4Cidr, Runner, Stack, StackResources, StaticConfigV4,
};
use embassy_time::{Duration, Timer};
use esp_hal::peripherals::WIFI;
use esp_radio::wifi::{
    AuthenticationMethodConfig, BandMode as RadioBandMode, Config as RadioConfig, ControllerConfig,
    Interface, Password, Ssid, WifiController, ap::AccessPointConfig, ap::EventInfo,
    sta::StationConfig,
};
use log::info;
use log::{debug, error, warn};
use ssh_stamp::settings::STATION_MODE_MAX_RETRY_SECONDS;
use ssh_stamp_esp32_entropy::{self as entropy, BootEntropy};
use ssh_stamp_hal::{
    BandMode, HalError, NetworkProviderHal, WifiApConfigStatic, WifiError, WifiHal,
};
use static_cell::StaticCell;

extern crate alloc;

/// Handle for bringing up ESP32-family `WiFi` as an access point.
///
/// Construct with [`EspWifi::new`] once all ESP peripherals are available,
/// call [`WifiHal::configure_ap`] with the desired SSID/PSK/MAC, then call
/// [`NetworkProviderHal::bring_up`] to start the radio, spawn the driver
/// tasks, and return a ready [`embassy_net::Stack`].
pub struct EspWifi {
    spawner: Spawner,
    wifi_peri: Option<WIFI<'static>>,
    entropy: Option<BootEntropy>,
    ap_config: Option<WifiApConfigStatic>,
    ipv4_static: Option<StaticConfigV4>,
}

impl EspWifi {
    /// Create a new uninitialised ESP32 `WiFi` handle.
    ///
    /// `entropy` is the boot-time entropy source, which
    /// [`NetworkProviderHal::bring_up`] hands over to the radio as it starts
    /// it. It stays on until then, so randomness can still be valid between
    /// here and `bring_up`.
    ///
    /// `ipv4_static` is the stored `SSH_STAMP_IPV4` address, if any. In
    /// access-point mode the device serves on it, or on
    /// [`ssh_stamp::ipv4::DEFAULT_ADDRESS`] without one; in station mode it
    /// replaces DHCP.
    #[must_use]
    pub fn new(
        spawner: Spawner,
        wifi_peri: WIFI<'static>,
        entropy: BootEntropy,
        ipv4_static: Option<StaticConfigV4>,
    ) -> Self {
        Self {
            spawner,
            wifi_peri: Some(wifi_peri),
            entropy: Some(entropy),
            ap_config: None,
            ipv4_static,
        }
    }
}

impl WifiHal for EspWifi {
    fn configure_ap(&mut self, config: WifiApConfigStatic) -> Result<(), HalError> {
        self.ap_config = Some(config);
        Ok(())
    }
}

impl NetworkProviderHal for EspWifi {
    async fn bring_up(&mut self) -> Result<Stack<'static>, HalError> {
        static RESOURCES_CELL: StaticCell<StackResources<3>> = StaticCell::new();
        static STA_SSID_CELL: StaticCell<heapless::String<32>> = StaticCell::new();

        let ap_config = self
            .ap_config
            .clone()
            .ok_or(HalError::Wifi(WifiError::Initialization))?;
        let wifi_peri = self
            .wifi_peri
            .take()
            .ok_or(HalError::Wifi(WifiError::Initialization))?;
        let boot_entropy = self
            .entropy
            .take()
            .ok_or(HalError::Wifi(WifiError::Initialization))?;

        // MAC must be set on eFuse before bringing up the radio.
        esp_hal::efuse::override_mac_address(esp_hal::efuse::MacAddress::new_eui48(ap_config.mac))
            .map_err(|_| HalError::Wifi(WifiError::Initialization))?;

        let sta_ssid_static: &'static str = STA_SSID_CELL.init(ap_config.sta_ssid.clone()).as_str();
        let (ap_radio_config, net_config, wifi_interface) =
            build_radio_config(&ap_config, sta_ssid_static, self.ipv4_static.as_ref());

        // The ssh-stamp workload is relatively small, mostly smaller packets, and
        // unlikely to have many connections, so these values are safe to reduce.
        let controller_config = ControllerConfig::default()
            .with_initial_config(ap_radio_config)
            .with_static_rx_buf_num(4)
            .with_dynamic_rx_buf_num(16)
            .with_dynamic_tx_buf_num(16)
            .with_ampdu_rx_enable(false)
            .with_ampdu_tx_enable(false);
        // Starting the controller starts the RF subsystem, which takes over
        // from the boot time entropy source.
        let mut wifi_controller = boot_entropy
            .hand_over_to_radio(|| WifiController::new(wifi_peri, controller_config))
            .map_err(|_| HalError::Wifi(WifiError::Initialization))?;

        // Set the WiFi band mode (AP mode only). Only the ESP32-C5 supports
        // 5GHz; other chips ignore the setting.
        if sta_ssid_static.is_empty() {
            set_band_mode(&mut wifi_controller, ap_config.band);
        }

        let mut seed = [0u8; 8];
        entropy::fill(&mut seed).map_err(|_| HalError::Rng)?;
        let seed = u64::from_le_bytes(seed);

        let (ap_stack, runner) = embassy_net::new(
            wifi_interface,
            net_config,
            RESOURCES_CELL.init(StackResources::<3>::new()),
            seed,
        );

        self.spawner.spawn(
            wifi_up(wifi_controller, sta_ssid_static)
                .map_err(|_| HalError::Wifi(WifiError::Initialization))?,
        );
        self.spawner
            .spawn(net_up(runner).map_err(|_| HalError::Wifi(WifiError::Initialization))?);

        if sta_ssid_static.is_empty() {
            self.spawner.spawn(
                dhcp_server(
                    ap_stack,
                    ipv4::address_or_default(self.ipv4_static.as_ref()),
                )
                .map_err(|_| HalError::Wifi(WifiError::Initialization))?,
            );
            wait_for_ap(ap_stack, ap_config.ap_ssid.as_str()).await;
        } else {
            wait_for_station(ap_stack, sta_ssid_static, self.ipv4_static.is_some()).await?;
        }

        Ok(ap_stack)
    }
}

/// Waits for the access point to come up and announces its address.
async fn wait_for_ap(stack: Stack<'static>, ssid: &str) {
    loop {
        debug!("Checking if link is up");
        if stack.is_link_up() {
            if let Some(config) = stack.config_v4() {
                esp_println::println!(
                    "{}",
                    json::Pretty::new(json::NetUp {
                        ssid,
                        role: "ap",
                        ip: config.address.address(),
                    })
                );
            }
            return;
        }
        Timer::after(Duration::from_millis(500)).await;
    }
}

/// Waits for the station to get an address and announces it.
///
/// Associated but without a DHCP lease, it falls back to
/// [`ipv4::DEFAULT_ADDRESS`] so the board stays reachable on that network.
///
/// # Errors
///
/// [`WifiError::StationMode`] if the station never associates (wrong
/// credentials or no such AP), or never gets an address despite a stored
/// static one; the caller answers by falling back to AP mode.
async fn wait_for_station(
    stack: Stack<'static>,
    ssid: &str,
    has_static: bool,
) -> Result<(), HalError> {
    let mut retry_count = 0;
    let mut fell_back = false;
    loop {
        debug!("Checking if station has received IP address");
        if stack.is_config_up() {
            if let Some(config) = stack.config_v4() {
                esp_println::println!(
                    "{}",
                    json::Pretty::new(json::NetUp {
                        ssid,
                        role: "station",
                        ip: config.address.address(),
                    })
                );
            }
            return Ok(());
        }
        retry_count += 1;
        if retry_count > STATION_MODE_MAX_RETRY_SECONDS {
            if fell_back || has_static || !stack.is_link_up() {
                return Err(HalError::Wifi(WifiError::StationMode));
            }
            warn!(
                "Wifi station: no DHCP lease after {STATION_MODE_MAX_RETRY_SECONDS}s, \
                 falling back to {} (set SSH_STAMP_IPV4 to choose another)",
                ipv4::DEFAULT_ADDRESS
            );
            stack.set_config_v4(ConfigV4::Static(ipv4::fallback_config()));
            fell_back = true;
            continue;
        }
        Timer::after(Duration::from_millis(1000)).await;
    }
}

/// Convert a stored SSID into esp-radio's [`Ssid`].
///
/// The config holds it in a `heapless::String<32>` and `Ssid` accepts up to
/// 32 bytes, so the conversion cannot fail — the capacities are the proof,
/// not the length of any particular SSID.
fn ssid(stored: &heapless::String<32>) -> Ssid {
    Ssid::try_from(stored.as_str()).expect("SSID capacity is 32 bytes, the Ssid limit")
}

/// Convert a stored `WiFi` password into esp-radio's [`Password`].
///
/// As with [`ssid`], the config's `heapless::String<63>` cannot exceed the
/// 64-byte `Password` limit.
fn password(stored: &heapless::String<63>) -> Password {
    Password::try_from(stored.as_str()).expect("password capacity is 63 bytes, under the 64 limit")
}

/// Build the esp-radio config, embassy-net config, and interface for AP or
/// Station mode based on whether a Station SSID is configured.
fn build_radio_config(
    ap_config: &WifiApConfigStatic,
    sta_ssid: &str,
    ipv4_static: Option<&StaticConfigV4>,
) -> (RadioConfig, embassy_net::Config, Interface) {
    if sta_ssid.is_empty() {
        info!("Wifi configuring Access Point Mode");
        let radio = RadioConfig::AccessPoint(
            AccessPointConfig::default()
                .with_ssid(ssid(&ap_config.ap_ssid))
                .with_authentication(AuthenticationMethodConfig::Wpa2Personal(password(
                    &ap_config.ap_password,
                )))
                .with_channel(ap_config.channel),
        );
        let address = ipv4::address_or_default(ipv4_static);
        let net = embassy_net::Config::ipv4_static(StaticConfigV4 {
            address,
            gateway: Some(address.address()),
            dns_servers: Default::default(),
        });
        (radio, net, Interface::access_point())
    } else {
        info!("Wifi configuring Station Mode");
        let radio = RadioConfig::Station(
            StationConfig::default()
                .with_ssid(ssid(&ap_config.sta_ssid))
                .with_authentication(AuthenticationMethodConfig::Wpa2Personal(password(
                    &ap_config.sta_password,
                ))),
        );
        let net = match ipv4_static {
            Some(s) => {
                info!("Wifi station using static IPv4 {}", s.address);
                embassy_net::Config::ipv4_static(s.clone())
            }
            None => embassy_net::Config::dhcpv4(DhcpConfig::default()),
        };
        (radio, net, Interface::station())
    }
}

/// Set the `WiFi` band mode on the controller. Only the ESP32-C5 supports 5GHz;
/// on other chips `set_band_mode` returns an error that is logged and ignored.
fn set_band_mode(wifi_controller: &mut WifiController<'static>, band: BandMode) {
    let radio_band = match band {
        BandMode::Band2_4G => RadioBandMode::_2_4G,
        // _5G and Auto only exist when wifi_has_5g cfg is set (ESP32-C5).
        // On other chips, fall back to 2.4GHz.
        #[cfg(wifi_has_5g)]
        BandMode::Band5G => RadioBandMode::_5G,
        #[cfg(wifi_has_5g)]
        BandMode::Auto => RadioBandMode::Auto,
        #[cfg(not(wifi_has_5g))]
        _ => RadioBandMode::_2_4G,
    };
    match wifi_controller.set_band_mode(radio_band.clone()) {
        Ok(()) => debug!("Set WiFi band mode: {radio_band:?}"),
        Err(e) => warn!("Failed to set band mode {radio_band:?}: {e:?} (non-5G chip?)"),
    }
}

/// Accept an incoming TCP connection on port 22.
/// Returns a connected `TcpSocket` ready for SSH processing.
///
/// # Errors
/// Returns an error if the socket cannot be accepted.
/// Note that this function will block until a connection is accepted, and will
/// only return an error if there is a failure in the underlying socket operations.
pub async fn accept_requests<'a>(
    tcp_stack: Stack<'a>,
    rx_buffer: &'a mut [u8],
    tx_buffer: &'a mut [u8],
) -> Result<TcpSocket<'a>, HalError> {
    let mut tcp_socket = TcpSocket::new(tcp_stack, rx_buffer, tx_buffer);

    debug!("Waiting for SSH client...");
    if let Err(_e) = tcp_socket
        .accept(IpListenEndpoint {
            addr: None,
            port: 22,
        })
        .await
    {
        error!("Failed to accept incoming TCP connection");
        return Err(HalError::Wifi(WifiError::SocketAccept));
    }
    debug!("Connected, port 22");

    Ok(tcp_socket)
}

/// Manages the `WiFi` access point lifecycle.
#[embassy_executor::task]
pub async fn wifi_up(mut wifi_controller: WifiController<'static>, sta_ssid: &'static str) {
    // The controller keeps the radio alive.
    if sta_ssid.is_empty() {
        // Access Point Mode
        debug!("Wifi AP starting...");
        // If the radio ever goes down (e.g. hardware fault), esp-radio
        // currently has no public event API to detect it.
        loop {
            let ev = wifi_controller
                .wait_for_access_point_connected_event_async()
                .await;
            match ev {
                Ok(EventInfo::Connected(info)) => {
                    esp_println::println!(
                        "{}",
                        json::Pretty::new(format_args!(
                            r#"{},"mac":"{}","aid":{}}}"#,
                            json::Head("station_connected"),
                            json::Mac(info.mac),
                            info.aid
                        ))
                    );
                }
                Ok(EventInfo::Disconnected(info)) => {
                    esp_println::println!(
                        "{}",
                        json::Pretty::new(format_args!(
                            r#"{},"mac":"{}","aid":{},"reason":"{}"}}"#,
                            json::Head("station_disconnected"),
                            json::Mac(info.mac),
                            info.aid,
                            json::Esc(format_args!("{:?}", info.reason))
                        ))
                    );
                }
                _ => (),
            }
            Timer::after(Duration::from_millis(5000)).await;
        }
    }

    // Station Mode
    // If the connection is lost it will attempt to reconnect.
    loop {
        debug!("Connecting to access point...");

        match wifi_controller.connect_async().await {
            Ok(info) => {
                esp_println::println!(
                    "{}",
                    json::Pretty::new(format_args!(
                        r#"{},"ssid":"{}","bssid":"{}","channel":{}}}"#,
                        json::Head("wifi_connected"),
                        json::Esc(info.ssid.as_str()),
                        json::Mac(info.bssid),
                        info.channel
                    ))
                );

                // Wait until we're no longer connected
                match wifi_controller.wait_for_disconnect_async().await {
                    Ok(info) => esp_println::println!(
                        "{}",
                        json::Pretty::new(format_args!(
                            r#"{},"ssid":"{}","bssid":"{}","reason":"{}"}}"#,
                            json::Head("wifi_disconnected"),
                            json::Esc(info.ssid.as_str()),
                            json::Mac(info.bssid),
                            json::Esc(format_args!("{:?}", info.reason))
                        ))
                    ),
                    Err(e) => info!("Disconnected: {e:?}"),
                }
            }
            Err(e) => {
                info!("Failed to connect to wifi: {e:?}");
            }
        }
        Timer::after(Duration::from_millis(1000)).await;
    }
}

/// Network task for Embassy executor.
#[embassy_executor::task]
pub async fn net_up(mut runner: Runner<'static, Interface>) {
    debug!("Bringing up network stack...");
    runner.run().await;
}

/// DHCP server task for Embassy executor.
#[embassy_executor::task]
pub async fn dhcp_server(stack: Stack<'static>, cidr: Ipv4Cidr) {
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
