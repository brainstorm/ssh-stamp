// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The USB device: a CDC-NCM network adapter and a CDC-ACM log port.
//!
//! The two take all four IN endpoints that the controller has. With Ethernet
//! there is only the log.

use bao1x_embassy::hal::gpio::pin::{Output, PC13, Pin};
use bao1x_embassy::usb::Driver;
use core::fmt::Write as _;
use embassy_executor::{SpawnError, Spawner};
use embassy_usb::class::cdc_acm::{self, CdcAcmClass};
#[cfg(not(feature = "board-dabao-w5500"))]
use embassy_usb::class::cdc_ncm::{self, CdcNcmClass, embassy_net as ncm_net};
use embassy_usb::{Builder, Config, UsbDevice};
use embassy_usb_logger::{DummyHandler, UsbLogger};
use heapless::String;
use static_cell::StaticCell;

/// The chip's USB device controller, with the pin that shorts the data lines.
pub type UsbDriver = Driver<Pin<PC13, Output>>;

#[cfg(not(feature = "board-dabao-w5500"))]
/// An Ethernet frame without its checksum.
const MTU: usize = 1514;
/// Bulk packets at full speed.
const PACKET: u16 = 64;

/// The network device for `embassy-net`.
#[cfg(not(feature = "board-dabao-w5500"))]
pub type Device = ncm_net::Device<'static, MTU>;

type Logger = UsbLogger<4096, DummyHandler>;
static LOGGER: Logger = UsbLogger::with_custom_style(|record, out| {
    let _ = write!(out, "{} - {}\r\n", record.level(), record.args());
});

/// Start collecting log records. They are held until a host reads them.
pub fn init_logger() {
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
}

/// Connect to the host with the network link and the log. `mac` is this end of
/// the link; the host's end gets an address derived from it, so its interface
/// name stays the same.
///
/// # Errors
///
/// If called twice.
#[cfg(not(feature = "board-dabao-w5500"))]
pub fn start(spawner: Spawner, driver: UsbDriver, mac: [u8; 6]) -> Result<Device, SpawnError> {
    static NCM: StaticCell<cdc_ncm::State> = StaticCell::new();
    static NET: StaticCell<ncm_net::State<MTU, 8, 8>> = StaticCell::new();

    let mut builder = builder(driver, mac);
    let mut host_mac = mac;
    host_mac[5] ^= 1;
    let ncm = CdcNcmClass::new(
        &mut builder,
        NCM.init(cdc_ncm::State::new()),
        host_mac,
        PACKET,
    );
    let (runner, device) = ncm.into_embassy_net_device(NET.init(ncm_net::State::new()), mac);
    spawner.spawn(ncm_task(runner)?);
    run_with_log(spawner, builder)?;
    Ok(device)
}

/// Connect to the host with the log alone. `mac` makes the serial number.
///
/// # Errors
///
/// If called twice.
#[cfg(feature = "board-dabao-w5500")]
pub fn start(spawner: Spawner, driver: UsbDriver, mac: [u8; 6]) -> Result<(), SpawnError> {
    run_with_log(spawner, builder(driver, mac))
}

fn builder(driver: UsbDriver, mac: [u8; 6]) -> Builder<'static, UsbDriver> {
    static CONFIG_DESC: StaticCell<[u8; 256]> = StaticCell::new();
    static BOS_DESC: StaticCell<[u8; 64]> = StaticCell::new();
    static CONTROL: StaticCell<[u8; 128]> = StaticCell::new();
    static SERIAL: StaticCell<String<12>> = StaticCell::new();

    let serial = SERIAL.init(String::new());
    for byte in mac {
        let _ = write!(serial, "{byte:02X}");
    }
    // embassy's test ID, which `cargo xtask` looks for to find the log.
    let mut config = Config::new(0xc0de, 0xcafe);
    config.manufacturer = Some("ssh-stamp");
    config.product = Some("ssh-stamp Baochip-1x");
    config.serial_number = Some(serial);

    Builder::new(
        driver,
        config,
        CONFIG_DESC.init([0; 256]),
        BOS_DESC.init([0; 64]),
        &mut [],
        CONTROL.init([0; 128]),
    )
}

/// Add the log port, the last function, and start the device.
fn run_with_log(
    spawner: Spawner,
    mut builder: Builder<'static, UsbDriver>,
) -> Result<(), SpawnError> {
    static ACM: StaticCell<cdc_acm::State> = StaticCell::new();

    let acm = CdcAcmClass::new(&mut builder, ACM.init(cdc_acm::State::new()), PACKET);
    spawner.spawn(usb_task(builder.build())?);
    spawner.spawn(log_task(acm)?);
    Ok(())
}

#[embassy_executor::task]
async fn usb_task(mut device: UsbDevice<'static, UsbDriver>) {
    device.run().await;
}

#[cfg(not(feature = "board-dabao-w5500"))]
#[embassy_executor::task]
async fn ncm_task(runner: ncm_net::Runner<'static, UsbDriver, MTU>) {
    runner.run().await;
}

#[embassy_executor::task]
async fn log_task(acm: CdcAcmClass<'static, UsbDriver>) {
    LOGGER.create_future_from_class(acm).await;
}
