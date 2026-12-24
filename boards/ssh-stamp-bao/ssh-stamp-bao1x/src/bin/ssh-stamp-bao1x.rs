// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! `ssh-stamp` firmware for Baochip-1x boards.
//!
//! Boot flow: heap → TRNG → config from RRAM → USB (log, and network unless
//! there is Ethernet) → UART bridge task → network → [`ssh_stamp::app::run_app`].

#![no_std]
#![no_main]

extern crate alloc;

use bao1x_embassy::hal::gpio::Pins;
use bao1x_embassy::hal::udma::UdmaCtrl;
#[cfg(feature = "board-dabao-w5500")]
use bao1x_embassy::spi::Spi;
use bao1x_embassy::trng::Trng;
use bao1x_embassy::{reset, uart as hal_uart, usb as hal_usb};
use core::mem::MaybeUninit;
use embassy_executor::Spawner;
use embassy_time::Timer;
#[cfg(feature = "board-dabao-w5500")]
use embedded_hal::digital::OutputPin;
use log::{error, info, warn};
use ssh_stamp::config::{SSHStampConfig, UartPins};
use ssh_stamp::platform::PlatformServices;
use ssh_stamp::settings::DEFAULT_IP;
use ssh_stamp::{app, json};
#[cfg(not(feature = "board-dabao-w5500"))]
use ssh_stamp_bao1x::UsbNetwork;
#[cfg(feature = "board-dabao-w5500")]
use ssh_stamp_bao1x::ethernet::{self, Ethernet};
use ssh_stamp_bao1x::uart::{uart_config, uart_task};
use ssh_stamp_bao1x::{Bao1xPlatform, Bao1xSerial, rng, storage, usb};
use ssh_stamp_hal::{HalError, NetworkProviderHal};
use static_cell::{ConstStaticCell, StaticCell};
use sunset_async::SunsetMutex;

#[cfg(not(feature = "board-dabao"))]
compile_error!("No board feature selected. Pass --features board-dabao or board-dabao-w5500.");

/// UART2 on the Dabao's header, the only UART it brings out. The stored
/// numbers count 16 pins per port: PB13 is 29.
const UART_PINS: UartPins = UartPins { rx: 29, tx: 30 };

/// Its spinlock is fine as long as no interrupt handler allocates.
#[global_allocator]
static HEAP: linked_list_allocator::LockedHeap = linked_list_allocator::LockedHeap::empty();
const HEAP_SIZE: usize = 128 * 1024;
static HEAP_MEM: ConstStaticCell<[MaybeUninit<u8>; HEAP_SIZE]> =
    ConstStaticCell::new([MaybeUninit::uninit(); HEAP_SIZE]);

#[embassy_executor::main]
async fn main(spawner: Spawner) -> ! {
    // Before any allocation.
    HEAP.lock().init_from_slice(HEAP_MEM.take());
    let Some(p) = bao1x_embassy::init() else {
        reset()
    };
    usb::init_logger();
    info!("ssh-stamp bao1x: booting");

    let pins = Pins::new(p.iox);
    match Trng::new(p.trng) {
        Ok(trng) => rng::init(trng),
        Err(e) => error!("TRNG: {e:?}"),
    }
    let loaded = match storage::init(p.rrc).await {
        Ok(()) => load_config().await,
        Err(e) => Err(e),
    };

    // The network link carries the stored address, and the log comes up with
    // it whether there is a config or not.
    let mac = loaded
        .as_ref()
        .ok()
        .and_then(|config| config.resolve_mac().ok())
        .unwrap_or([0x02, 0xBA, 0x01, 0, 0, 0]);
    let driver = hal_usb::Driver::new(
        p.irqarray1,
        pins.pc13.into_output(),
        hal_usb::Config::default(),
    );
    let Ok(usb_device) = usb::start(spawner, driver, mac) else {
        reset()
    };

    let stored = match loaded {
        Ok(config) => config,
        Err(e) => halt(&e).await,
    };

    // The bridge is configured once, so `SSH_STAMP_UART_*` changes take
    // effect on the next boot.
    let mut udma = UdmaCtrl::new(p.udma_ctrl);
    let opened = hal_uart::open(
        p.udma_uart_2,
        &mut udma,
        pins.pb13.into_mode(),
        pins.pb14.into_mode(),
        uart_config(stored.uart_params),
    );
    static SERIAL: Bao1xSerial = Bao1xSerial::new();
    match opened {
        Ok((tx, rx)) => match uart_task(&SERIAL, tx, rx) {
            Ok(task) => spawner.spawn(task),
            Err(e) => error!("UART task: {e:?}"),
        },
        Err(e) => error!("UART2: {e:?}"),
    }

    let platform = Bao1xPlatform;
    platform.console_print(format_args!(
        "{}",
        json::Pretty::new(json::Boot {
            config: &stored,
            mac,
            channel: 0,
        })
    ));

    #[cfg(not(feature = "board-dabao-w5500"))]
    let mut network = UsbNetwork::new(spawner, usb_device, DEFAULT_IP);
    #[cfg(feature = "board-dabao-w5500")]
    let mut network = {
        let () = usb_device;
        let mut cs = pins.pc03.into_output();
        let _ = cs.set_high();
        let mut interrupt = pins.pc07;
        interrupt.set_pullup(true);
        let wiring = ethernet::Wiring {
            spi: Spi::new(
                p.udma_spim_2,
                &mut udma,
                pins.pc00,
                pins.pc01,
                pins.pc02,
                ethernet::SPI_MAX_HZ,
            ),
            cs,
            interrupt,
            // Held in reset until the driver starts.
            reset: pins.pc08.into_output(),
        };
        let address = stored.ipv4_static.clone();
        match Ethernet::new(spawner, mac, address, DEFAULT_IP, wiring) {
            Ok(ethernet) => ethernet,
            Err(e) => halt(&e).await,
        }
    };

    static CONFIG: StaticCell<SunsetMutex<SSHStampConfig>> = StaticCell::new();
    let config: &'static SunsetMutex<SSHStampConfig> = CONFIG.init(SunsetMutex::new(stored));

    let stack = match network.bring_up().await {
        Ok(stack) => stack,
        Err(e) => halt(&e).await,
    };
    if let Err(e) = app::run_app(stack, &SERIAL, config, &platform).await {
        error!("run_app exited with error: {e}");
    }

    warn!("End of main, resetting");
    reset()
}

/// Load the config. The first boot creates it, with a host key and a random
/// network address.
async fn load_config() -> Result<SSHStampConfig, HalError> {
    let mut mac: [u8; 6] = rng::array()?;
    // Unicast, locally administered.
    mac[0] = (mac[0] & 0xFC) | 0x02;
    storage::load_or_create(mac, UART_PINS).await
}

/// Stop on an error that a reset would only repeat, keeping the USB log up so
/// the reason can still be read.
async fn halt(e: &HalError) -> ! {
    error!("{e}; halting");
    loop {
        Timer::after_secs(3600).await;
    }
}

/// Reset on panic. No logging: the panic may have happened inside the
/// logger's critical section.
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    reset()
}
