// SPDX-FileCopyrightText: 2026 Marko Malenic <mmalenic1@gmail.com>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The hardware device tests for the flash config storage.

#![no_std]
#![no_main]

#[embedded_test::tests(default_timeout = 30, executor = esp_rtos::embassy::Executor::new())]
mod tests {
    use ssh_stamp::config::UartPins;
    use ssh_stamp::store::{create, load};
    use ssh_stamp_esp32::entropy::BootEntropy;
    use ssh_stamp_esp32::{boot, get_flash_n_buffer};

    /// The test init state.
    pub struct Context {
        _boot_entropy: BootEntropy,
    }

    #[init]
    fn init() -> Context {
        boot!(_peripherals, boot_entropy, _sw_int2);

        Context {
            _boot_entropy: boot_entropy,
        }
    }

    #[test]
    async fn config_flash_create_load(_context: Context) {
        let flash_guard = get_flash_n_buffer().expect("flash was initialised in init");
        let mut fb = flash_guard.lock().await;
        let (mut flash, buf) = fb.config_flash().expect("app_config partition");

        // Define a test mac to avoid confusion with any real board.
        let mac = [0x02, 0x03, 0x04, 0x05, 0x06, 0x07];
        let pins = UartPins { rx: 10, tx: 11 };

        let created = create(&mut flash, buf, mac, pins).expect("saving a config");
        let loaded = load(&mut flash, buf).expect("reading the config back");

        assert_eq!(loaded.mac, mac);
        assert_eq!(loaded.uart_pins, UartPins { rx: 10, tx: 11 });
        assert_eq!(loaded.wifi_ap_ssid, created.wifi_ap_ssid);
        // Avoid using assert_eq to not show any PSK or secret values on failure.
        // Block-scoped because this is inside a macro invocation and would otherwise
        // be ignored. `unknown_lints` is allowed because the esp toolchain's clippy
        // predates `manual_assert_eq`.
        #[allow(unknown_lints, clippy::manual_assert_eq)]
        {
            assert!(created == loaded);
        }
    }
}
