// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! `ssh-stamp` firmware for Bouffalo BL616 boards.
//!
//! Boot flow: clocks → heap → USB log console → TRNG → config from flash →
//! UART bridge task → Wi-Fi (soft AP or station) →
//! [`ssh_stamp::app::run_app`].
//!
//! Logs go out over the BL616's own USB port as a CDC serial port
//! (`/dev/ttyACM0`), so no adapter is needed to see why the network did not
//! come up.
//!
//! # Pin assignments
//!
//! UART pins are defined per board in `boards/*.toml` in the
//! `ssh-stamp-bl616-boards` crate. Select a board via a `board-<name>`
//! feature.

#![no_std]
#![no_main]

extern crate alloc;

use bl_hal::efuse::Efuse;
use bl_hal::uart::Uart;
use bl_hal::usb::{self, Driver as UsbDriver};
use bl_hal::wb::Wb;
use embassy_executor::Spawner;
use embassy_time::Timer;
use log::{debug, error, info, warn};
use ssh_stamp::app;
use ssh_stamp::config::{SSHStampConfig, UartPins};
use ssh_stamp::platform::PlatformServices;
use ssh_stamp_bl616::uart::uart_config;
use ssh_stamp_bl616::{
    Bl616OtaWriter, Bl616Platform, Bl616Serial, Bl616Wifi, Irqs, UART_BUF, flash, platform, rng,
    uart_task,
};
use ssh_stamp_bl616_boards::Board;
use ssh_stamp_hal::{HalError, NetworkProviderHal, OtaActions, WifiError, WifiHal};
use static_cell::{ConstStaticCell, StaticCell};
use sunset_async::SunsetMutex;

/// The heap sunset and the executor allocate from.
///
/// `linked_list_allocator` because it takes its memory without `unsafe`
/// ([`init_from_slice`](linked_list_allocator::Heap::init_from_slice)). Its
/// spinlock is fine as long as no interrupt handler allocates, and none do.
#[global_allocator]
static HEAP: linked_list_allocator::LockedHeap = linked_list_allocator::LockedHeap::empty();
const HEAP_SIZE: usize = 64 * 1024;
static HEAP_MEM: ConstStaticCell<[core::mem::MaybeUninit<u8>; HEAP_SIZE]> =
    ConstStaticCell::new([core::mem::MaybeUninit::uninit(); HEAP_SIZE]);

/// USB CDC logger: `log::*` shows up on /dev/ttyACM0.
#[embassy_executor::task]
async fn logger_task(driver: UsbDriver<'static>) {
    embassy_usb_logger::run!(4096, log::LevelFilter::Info, driver);
}

#[embassy_executor::main]
async fn main(spawner: Spawner) -> ! {
    // Running in place from flash: without the instruction cache every
    // instruction is a flash read.
    bl_hal::cache::enable_icache();
    let p = bl_hal::init(bl_hal::Config::default());

    // Before any allocation.
    HEAP.lock().init_from_slice(HEAP_MEM.take());

    let usb = UsbDriver::new(p.USB, Irqs, usb::Config { high_speed: false });
    spawner.spawn(logger_task(usb).expect("logger task spawn failed"));
    // Let the host enumerate the CDC port before the first log line.
    Timer::after_secs(2).await;
    info!("ssh-stamp bl616: booting");

    platform::init_reset(bl_hal::timer::split(p.TIMER0).wdt);

    let crypto = bl_hal::crypto::split(p.SEC_ENG);
    rng::init(crypto.trng);

    let efuse = Efuse::new(p.EFUSE);
    let mac = efuse.mac_address().unwrap_or_else(random_mac);

    // Board selection — the generated select_board! macro expands to the
    // active board's struct as B. Pin numbers come from boards/*.toml.
    ssh_stamp_bl616_boards::select_board!();
    debug!("Active board: {}", B::NAME);
    let (rx, tx, rx_num, tx_num) = ssh_stamp_bl616_boards::take_uart_pins!(p);
    let (rx_mux, tx_mux) = ssh_stamp_bl616_boards::take_uart_mux!(p);

    if flash::init(p.FLASH).is_err() {
        halt("No usable config flash").await;
    }
    // On first boot this mints the SSH host key and the Wi-Fi PSK from the
    // TRNG. A stored config that fails its checks is fatal on purpose:
    // recreating it would regenerate the host key and reopen the
    // unauthenticated first-login window.
    let pins = UartPins {
        rx: rx_num,
        tx: tx_num,
    };
    let flash_config = match flash::CONFIG_STORE.load_or_create(mac, pins).await {
        Ok(config) => config,
        Err(e) => {
            error!("config: {e:?}");
            halt("Stored config is present but invalid; erase the config sector to reprovision")
                .await
        }
    };

    // The bridge is configured once, so `SSH_STAMP_UART_*` changes take
    // effect on the next boot.
    let uart_params = flash_config.uart_params;
    static CONFIG: StaticCell<SunsetMutex<SSHStampConfig>> = StaticCell::new();
    let config: &'static SunsetMutex<SSHStampConfig> = CONFIG.init(SunsetMutex::new(flash_config));

    let uart = match Uart::new(
        p.UART0,
        tx,
        tx_mux,
        rx,
        rx_mux,
        Irqs,
        uart_config(uart_params),
    ) {
        Ok(uart) => uart,
        Err(e) => {
            error!("UART0 rejected the stored line settings ({e:?})");
            halt("No serial bridge").await
        }
    };
    let uart_buf: &'static Bl616Serial = UART_BUF.init(Bl616Serial::new());
    spawner.spawn(uart_task(uart_buf, uart).expect("uart task spawn failed"));

    let platform = Bl616Platform::new();

    // Creates the Wi-Fi PSK if the config did not already carry one.
    let Ok(ap_config) = app::prepare_ap_config(config, &platform).await else {
        halt("Failed to prepare the AP config").await
    };

    let wb = match Wb::new(p.WB).initialize(efuse.device_info().package) {
        Ok(wb) => wb,
        Err((_, e)) => {
            error!("RF calibration failed: {e:?}");
            halt("No radio").await
        }
    };
    let wifi = match wb.into_wifi() {
        Ok((wifi, _reunion)) => wifi,
        Err((_, e)) => {
            error!("Wi-Fi init failed: {e:?}");
            halt("No radio").await
        }
    };
    let wifi = wifi.with_hw_crypto(crypto.aes, crypto.sha);

    let ipv4_static = config.lock().await.ipv4_static.clone();
    let mut net = Bl616Wifi::new(spawner, wifi, ipv4_static);
    if net.configure_ap(ap_config).is_err() {
        halt("The stored Wi-Fi settings are not usable on this radio").await;
    }
    let stack = match net.bring_up().await {
        Ok(stack) => stack,
        Err(HalError::Wifi(WifiError::StationMode)) => {
            let mut config_guard = config.lock().await;
            config_guard.wifi_sta_ssid = heapless::String::<32>::new();
            let _ = platform.save_config(&config_guard).await;
            warn!("Station Mode failed to connect. Rebooting into Access Point mode...");
            platform::reset();
        }
        Err(e) => {
            error!("Wi-Fi bring-up failed: {e:?}");
            platform::reset();
        }
    };

    // An update keeps itself only once its network is up: an image that
    // resets before this is rolled back by the bootloader.
    if let Err(e) = Bl616OtaWriter::try_validating_current_ota_partition().await {
        warn!("Could not confirm this image: {e:?}");
    }

    if let Err(e) = app::run_app(stack, uart_buf, config, &platform).await {
        error!("run_app exited with error: {e}");
    }

    warn!("End of main, resetting");
    platform::reset();
}

/// Stop on a boot error that a reset would only repeat, keeping the USB log
/// up so the reason can still be read.
async fn halt(reason: &str) -> ! {
    error!("{reason}; halting");
    loop {
        Timer::after_secs(3600).await;
    }
}

/// A locally administered MAC from the TRNG, for chips with none in efuse.
fn random_mac() -> [u8; 6] {
    let mut mac = rng::array().unwrap_or([0x02, 0xB6, 0x16, 0, 0, 1]);
    mac[0] = (mac[0] | 0b0000_0010) & 0b1111_1110;
    mac
}

/// Reset on panic. No logging: the panic may have happened inside the
/// logger's critical section, and logging again from here would deadlock.
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    platform::reset()
}
