// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
// SPDX-FileCopyrightText: 2026 Marko Malenic <mmalenic1@gmail.com>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Build script for ssh-stamp-esp32-boards.
//!
//! Reads `boards/*.toml` and writes `OUT_DIR/boards_gen.rs`, plus
//! `OUT_DIR/board_catalog.md`, the UART/CAN/I2C pin table that `src/lib.rs`
//! includes into this crate's front page. Everything that is not
//! ESP32-specific lives in `ssh-stamp-board-codegen`; this file
//! declares only the three things that make the ESP32 BSP different:
//!
//! 1. pins erase to `AnyPin` via `$peripherals.GPIO{n}.into()`,
//! 2. the extra `[pins] can_tx`/`can_rx`/`i2c_sda`/`i2c_scl` keys and the
//!    `[can_mux]` table, plus the catalog columns built from them,
//! 3. the `take_can_pins!`, `take_i2c_pins!` and `setup_can_transceiver!` macros.
//!
//! Adding a board = add a `boards/{name}.toml` file + a `board-{name}`
//! feature in `Cargo.toml`. No `.rs` file, no macro editing.

use board_codegen::emit::{Column, MacroShell, PinField::Pin, Pins};
use board_codegen::{
    Board, Result, Target, emit, load_boards, or_x, render, validate, write_catalog,
    write_generated,
};
use serde::Deserialize;

/// esp-hal's GPIO singletons are named fields; `.into()` erases them to
/// `AnyPin`, which the esp-hal UART and TWAI drivers accept.
const TARGET: Target = Target {
    crate_name: "ssh-stamp-esp32-boards",
    pin_token: |n| format!("$peripherals.GPIO{n}.into()"),
};

fn main() -> Result<()> {
    println!("cargo:rerun-if-changed=boards/");

    let boards: Vec<Board<Esp32>> = load_boards()?;
    validate::features(&boards)?;

    let mut out = String::new();
    emit::header(&mut out);
    emit::board_trait(&mut out);
    emit::structs(&mut out, &boards)?;
    emit::uart_pins(&mut out, &TARGET, &boards);
    bus_pins(&mut out, &boards, &CAN_PINS, "CAN", |p| {
        (p.can_tx, p.can_rx)
    });
    bus_pins(&mut out, &boards, &I2C_PINS, "I2C", |p| {
        (p.i2c_sda, p.i2c_scl)
    });
    setup_can_transceiver(&mut out, &boards);
    emit::select_board(&mut out, &boards);
    write_generated(&out)?;

    let mux_note = if boards.iter().any(|b| b.ext.can_mux.is_some()) {
        CATALOG_MUX_NOTE
    } else {
        ""
    };
    write_catalog(&emit::catalog(&boards, &CATALOG_COLUMNS, mux_note)?)
}

// --- The ESP32-specific slice of a boards/*.toml ------------------------

/// Deserialized from the *same* document the shared loader reads. Serde
/// ignores the keys it does not name, so this picks up both the extra
/// `[pins]` keys and the whole `[can_mux]` table without any coordination
/// with the common schema.
#[derive(Debug, Deserialize)]
struct Esp32 {
    #[serde(default)]
    pins: ExtraPins,
    can_mux: Option<CanMux>,
}

#[derive(Debug, Default, Deserialize)]
struct ExtraPins {
    can_tx: Option<u8>,
    can_rx: Option<u8>,
    i2c_sda: Option<u8>,
    i2c_scl: Option<u8>,
}

/// Boards that share their CAN pins with other functions behind an
/// I2C-controlled mux (e.g. an IO expander driving an analog switch)
/// declare the routing here: the I2C pins and the `[address, value]`
/// register writes that select the CAN transceiver.
#[derive(Debug, Deserialize)]
struct CanMux {
    i2c_sda: u8,
    i2c_scl: u8,
    writes: Vec<[u8; 2]>,
}

// --- Catalog ------------------------------------------------------------

const CATALOG_COLUMNS: [Column<Esp32>; 4] = [
    Column {
        header: "CAN TX",
        cell: |b| or_x(b.ext.pins.can_tx),
    },
    Column {
        header: "CAN RX",
        cell: |b| or_x(b.ext.pins.can_rx),
    },
    Column {
        header: "I2C SDA",
        cell: |b| {
            i2c_cell(
                b.ext.pins.i2c_sda,
                b.ext.can_mux.as_ref().map(|m| m.i2c_sda),
            )
        },
    },
    Column {
        header: "I2C SCL",
        cell: |b| {
            i2c_cell(
                b.ext.pins.i2c_scl,
                b.ext.can_mux.as_ref().map(|m| m.i2c_scl),
            )
        },
    },
];

/// Appended to the catalog when at least one board has a `[can_mux]`.
const CATALOG_MUX_NOTE: &str = "
Pins marked `(mux)` are not a bus of their own: the firmware drives them to
steer an on-board switch or IO expander (the `[can_mux]` section of the
board's TOML) before it can use the bus they route.
";

/// An I2C cell. A board can expose I2C pins in `[pins]`, or carry them only
/// as the control bus of a `[can_mux]`; the two are worth telling apart.
fn i2c_cell(pin: Option<u8>, mux_pin: Option<u8>) -> String {
    match (pin, mux_pin) {
        (Some(n), _) => n.to_string(),
        (None, Some(n)) => format!("{n} (mux)"),
        (None, None) => "x".to_string(),
    }
}

// --- take_can_pins!, take_i2c_pins! -----------------------------------------------------

const CAN_PINS: MacroShell = MacroShell {
    name: "take_can_pins",
    doc: r"/// Extract CAN GPIO pins from `peripherals`.
///
/// Returns `(tx_pin, rx_pin)`. The pin numbers come from `boards/*.toml`.
/// Only call this macro when the `can` feature is enabled.
///
/// # Panics
///
/// Compile-time error if no board feature is selected, or if the selected
/// board does not have CAN pins defined.
",
};

const I2C_PINS: MacroShell = MacroShell {
    name: "take_i2c_pins",
    doc: r"/// Extract I2C GPIO pins from `peripherals`.
///
/// Returns `(sda_pin, scl_pin)`. The pin numbers come from `boards/*.toml`.
/// Only call this macro when the `i2c` feature is enabled.
///
/// # Panics
///
/// Compile-time error if no board feature is selected, or if the selected
/// board does not have I2C pins defined.
",
};

/// Emits the macro that takes the two pins of an optional bus.
fn bus_pins(
    out: &mut String,
    boards: &[Board<Esp32>],
    shell: &MacroShell,
    bus: &str,
    pins: fn(&ExtraPins) -> (Option<u8>, Option<u8>),
) {
    emit::pin_macro(out, &TARGET, shell, boards, |b| -> Pins {
        if let (Some(first), Some(second)) = pins(&b.ext.pins) {
            Ok(vec![Pin(first), Pin(second)])
        } else {
            Err(format!(
                "Board `{}` does not have {bus} pins defined. Enable the `{}` feature only for boards with {bus} support.",
                b.feature,
                bus.to_lowercase(),
            ))
        }
    });
}

// --- setup_can_transceiver! ---------------------------------------------
//
// The branch bodies are literal esp-hal code, so they live here rather than
// in the shared crate; `emit::macro_shell` supplies the macro skeleton, the
// `#[cfg(feature = ...)]` lines and the no-board-selected fallback.

const SETUP_CAN_TRANSCEIVER: MacroShell = MacroShell {
    name: "setup_can_transceiver",
    doc: r"/// Prepare the board's CAN transceiver routing, if it needs any.
///
/// Boards that share their CAN pins with other functions behind an
/// I2C-controlled mux declare the routing in the `[can_mux]` section of
/// their TOML (I2C pins plus `[address, value]` register writes); this
/// macro performs those writes. It only borrows the I2C peripheral and mux
/// pins, which may be the bus that `take_i2c_pins!` hands out afterwards.
/// Boards without a `[can_mux]` section expand to a no-op. Only call this
/// macro when the `can` feature is enabled.
///
/// # Panics
///
/// Panics if the I2C peripheral cannot be initialised. Compile-time error
/// if no board feature is selected.
",
};

/// The `[can_mux]` branch body. Single braces (not doubled) and the literal
/// `{e:?}` in [`CAN_MUX_WRITE`] are why the codegen substitutes named slots
/// rather than using `format!`.
const CAN_MUX_BRANCH: &str = r#"        {
            let mut i2c = ::esp_hal::i2c::master::I2c::new(
                $peripherals.I2C0.reborrow(),
                ::esp_hal::i2c::master::Config::default(),
            )
            .expect("I2C init error")
            .with_sda($peripherals.GPIO{sda}.reborrow())
            .with_scl($peripherals.GPIO{scl}.reborrow());
{writes}        }
"#;

/// One I2C register write inside a [`CAN_MUX_BRANCH`].
const CAN_MUX_WRITE: &str = r#"            if let Err(e) = i2c.write({addr}u8, &[{value}u8]) {
                ::log::warn!("CAN mux I2C write failed: {e:?}");
            }
"#;

fn setup_can_transceiver(out: &mut String, boards: &[Board<Esp32>]) {
    emit::macro_shell(out, &TARGET, &SETUP_CAN_TRANSCEIVER, boards, |b| {
        // Boards with no `[can_mux]` are skipped entirely: the macro
        // expands to nothing for them.
        let mux = b.ext.can_mux.as_ref()?;

        let mut writes = String::new();
        for [addr, value] in &mux.writes {
            writes.push_str(&render(
                CAN_MUX_WRITE,
                &[
                    ("addr", &format!("{addr:#04x}")),
                    ("value", &format!("{value:#04x}")),
                ],
            ));
        }

        Some(render(
            CAN_MUX_BRANCH,
            &[
                ("sda", &mux.i2c_sda.to_string()),
                ("scl", &mux.i2c_scl.to_string()),
                ("writes", &writes),
            ],
        ))
    });
}
