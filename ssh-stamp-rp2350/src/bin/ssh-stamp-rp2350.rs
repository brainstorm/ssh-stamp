// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! `ssh-stamp` firmware for the `WIZnet` W6300-EVB-Pico2 (RP2350 + W6300).
//!
//! Boot flow: peripherals → RNG → config from flash → UART bridge task →
//! W6300 Ethernet (DHCP) → [`ssh_stamp::app::run_app`].
//!
//! Logs go out over the Pico 2's built-in USB as a CDC serial port
//! (`/dev/ttyACM0`), so no debug probe or TTL adapter is needed to see why
//! the network did not come up.

#![no_std]
#![no_main]

extern crate alloc;

use embassy_executor::Spawner;
use embassy_rp::bind_interrupts;
use embassy_rp::gpio::{Input, Level, Output, Pull};
use embassy_rp::peripherals::{DMA_CH0, DMA_CH1, PIO0, TRNG, UART0, USB};
use embassy_rp::pio::{InterruptHandler as PioInterruptHandler, Pio};
use embassy_rp::trng::{InterruptHandler as TrngInterruptHandler, Trng};
use embassy_rp::uart::{BufferedInterruptHandler, BufferedUart as RpBufferedUart};
use embassy_rp::usb::{Driver as UsbDriver, InterruptHandler as UsbInterruptHandler};
use embassy_rp::{dma, trng};
use embassy_time::{Delay, Timer};
use embassy_usb_logger::ReceiverHandler as _;
use embedded_hal_bus::spi::ExclusiveDevice;
use log::{debug, error, info};
use ssh_stamp::config::{SSHStampConfig, UartPins};
use ssh_stamp::platform::PlatformServices;
use ssh_stamp::{app, store};
use ssh_stamp_hal::NetworkProviderHal;
use ssh_stamp_rp2350::pio_spi::W6300PioSpi;
use ssh_stamp_rp2350::{
    BufferedUart, Rp2350Platform, UART_BUF, W6300Ethernet, flash, net, rng, uart_task,
};
use ssh_stamp_rp2350_boards::Board;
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
/// Handed to [`HEAP`] once at boot; `ConstStaticCell` so the 64 KiB never
/// passes through the stack.
static HEAP_MEM: ConstStaticCell<[core::mem::MaybeUninit<u8>; HEAP_SIZE]> =
    ConstStaticCell::new([core::mem::MaybeUninit::uninit(); HEAP_SIZE]);

bind_interrupts!(struct Irqs {
    PIO0_IRQ_0 => PioInterruptHandler<PIO0>;
    UART0_IRQ => BufferedInterruptHandler<UART0>;
    USBCTRL_IRQ => UsbInterruptHandler<USB>;
    TRNG_IRQ => TrngInterruptHandler<TRNG>;
    DMA_IRQ_0 => dma::InterruptHandler<DMA_CH0>, dma::InterruptHandler<DMA_CH1>;
});

/// Liveness beacon: blinks the onboard LED and logs a counter, so a stalled
/// executor is visible even when the boot log was missed.
#[embassy_executor::task]
async fn heartbeat_task(mut led: Output<'static>) {
    let mut n: u32 = 0;
    loop {
        led.toggle();
        debug!("alive {n}");
        n = n.wrapping_add(1);
        Timer::after_secs(2).await;
    }
}

/// Reboots into the ROM bootloader when the host sends `b`, so reflashing
/// needs no button press. Open the port with echo off: a terminal that
/// echoes the log back sends the `b` in "booting".
struct BootselOnB;

impl embassy_usb_logger::ReceiverHandler for BootselOnB {
    async fn handle_data(&self, data: &[u8]) {
        if data.contains(&b'b') {
            info!("host asked for BOOTSEL, rebooting into the bootloader");
            // Let the line reach the host before USB disappears.
            Timer::after_millis(100).await;
            embassy_rp::rom_data::reset_to_usb_boot(0, 0);
        }
    }

    fn new() -> Self {
        Self
    }
}

/// USB CDC logger: `log::*` shows up on /dev/ttyACM0.
///
/// Also accepts `b` on the same port to reboot into the bootloader; see
/// [`BootselOnB`].
#[embassy_executor::task]
async fn logger_task(driver: UsbDriver<'static, USB>) {
    embassy_usb_logger::run!(4096, log::LevelFilter::Debug, driver, BootselOnB);
}

#[embassy_executor::main]
async fn main(spawner: Spawner) -> ! {
    let p = embassy_rp::init(embassy_rp::config::Config::default());

    // Before any allocation.
    HEAP.lock().init_from_slice(HEAP_MEM.take());

    spawner.spawn(logger_task(UsbDriver::new(p.USB, Irqs)).expect("logger task spawn failed"));
    // Let the host enumerate the CDC port before the first log line.
    Timer::after_secs(2).await;
    info!("ssh-stamp rp2350: booting (W6300-EVB-Pico2)");

    // GPIO25: the Pico 2's onboard LED.
    spawner.spawn(heartbeat_task(Output::new(p.PIN_25, Level::Low)).expect("heartbeat spawn"));

    // A longer inverter chain than the default: at `One` this board kept
    // failing the TRNG's autocorrelation test, down to ~2.4 bytes/second.
    let mut trng_config = trng::Config::default();
    trng_config.inverter_chain_length = trng::InverterChainLength::Four;
    let mut trng = Trng::new(p.TRNG, Irqs, trng_config);
    if rng::seed(&mut trng).await.is_err() {
        error!("TRNG gave no seed; randomness stays unavailable until it does");
    }
    spawner.spawn(rng::reseed_task(trng).expect("reseed task spawn failed"));

    let mut seed_bytes = [0u8; 8];
    if rng::fill_bytes(&mut seed_bytes).is_err() {
        error!("no entropy for the network stack seed; continuing with zeros");
    }
    let seed = u64::from_le_bytes(seed_bytes);

    let mac = mac_address();

    // Board selection — the generated select_board! macro expands to the
    // active board's struct as B. Pin numbers come from boards/*.toml via
    // build.rs codegen; no per-board lines here.
    ssh_stamp_rp2350_boards::select_board!();
    debug!("Active board: {}", B::NAME);

    debug!("Initialising config flash");
    flash::init(p.FLASH);

    let (uart_rx_pin, uart_tx_pin, uart_rx_num, uart_tx_num) =
        ssh_stamp_rp2350_boards::take_uart_pins!(p);
    let uart_pins = UartPins {
        rx: uart_rx_num,
        tx: uart_tx_num,
    };

    debug!("Loading config");
    let flash_config = {
        let Some(guard) = flash::get_flash_n_buffer() else {
            panic!("Could not acquire flash storage lock");
        };
        let mut view = guard.lock().await;
        let (storage, buf) = view.split_ref_mut();
        store::load_or_create(storage, buf, mac, uart_pins)
    }
    .expect("Could not load or create SSHStampConfig");

    static CONFIG: StaticCell<SunsetMutex<SSHStampConfig>> = StaticCell::new();
    let config: &'static SunsetMutex<SSHStampConfig> = CONFIG.init(SunsetMutex::new(flash_config));

    // The bridged UART: GPIO0/1 at 115200 8N1.
    static TX_BUF: StaticCell<[u8; 256]> = StaticCell::new();
    static RX_BUF: StaticCell<[u8; 256]> = StaticCell::new();
    let uart = RpBufferedUart::new(
        p.UART0,
        uart_tx_pin,
        uart_rx_pin,
        Irqs,
        TX_BUF.init([0u8; 256]),
        RX_BUF.init([0u8; 256]),
        embassy_rp::uart::Config::default(),
    );

    let uart_buf = UART_BUF.init(BufferedUart::new());
    spawner.spawn(uart_task(uart_buf, uart).expect("uart task spawn failed"));

    // W6300 over PIO SPI (the board's pins do not match hardware SPI0).
    debug!("Initialising W6300 over PIO SPI");
    let (int_pin, cs_pin, sck_pin, io0_pin, io1_pin, rst_pin) =
        ssh_stamp_rp2350_boards::take_ethernet_pins!(p);

    let mut pio = Pio::new(p.PIO0, Irqs);
    let spi_bus = W6300PioSpi::new(
        &mut pio.common,
        pio.sm0,
        sck_pin,
        io0_pin,
        io1_pin,
        dma::Channel::new(p.DMA_CH0, Irqs),
        dma::Channel::new(p.DMA_CH1, Irqs),
        net::W6300_SPI_CLK_HZ,
    );
    let cs = Output::new(cs_pin, Level::High);
    let spi = ExclusiveDevice::new(spi_bus, cs, Delay).expect("CS pin accepted");

    let int = Input::new(int_pin, Pull::Up);
    let reset = Output::new(rst_pin, Level::High);

    let platform = Rp2350Platform::new();
    {
        let guard = config.lock().await;
        app::print_hostkey_fingerprint(&guard.hostkey);
    }

    // The persisted MAC: `mac` above is only the first-boot default, and
    // using it would change the board's address on every power cycle.
    let (stored_mac, ipv4_static) = {
        let c = config.lock().await;
        (c.mac, c.ipv4_static.clone())
    };
    let mut ethernet = W6300Ethernet::new(spawner, stored_mac, seed, ipv4_static, spi, int, reset);
    let stack = match ethernet.bring_up().await {
        Ok(stack) => stack,
        Err(e) => {
            error!("Ethernet bring-up failed: {e:?}");
            error!("Check the RJ45 cable, then SPI wiring/clock (see net.rs)");
            platform.reset();
        }
    };

    if let Err(e) = app::run_app(stack, uart_buf, config, &platform).await {
        error!("run_app exited with error: {e}");
    }

    error!("End of main, resetting");
    platform.reset();
}

/// Mint a locally-administered MAC.
///
/// The W6300 has no MAC of its own, so the first boot draws a random one,
/// which `store` persists. Without a seeded RNG it falls back to zeros, still
/// a valid locally administered address.
fn mac_address() -> [u8; 6] {
    let mut mac = [0u8; 6];
    if rng::fill_bytes(&mut mac).is_err() {
        error!("no entropy for a MAC address");
    }
    // Locally administered, unicast.
    mac[0] = (mac[0] | 0b0000_0010) & 0b1111_1110;
    mac
}

/// Reset on panic. No logging: the panic may have happened inside the
/// logger's critical section, and logging again from here would deadlock.
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    cortex_m::peripheral::SCB::sys_reset()
}
