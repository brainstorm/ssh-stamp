// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Build script for ssh-stamp-bl616-boards.
//!
//! Reads `boards/*.toml` and generates `OUT_DIR/boards_gen.rs` and
//! `OUT_DIR/board_catalog.md`. Everything that is not BL616-specific lives in
//! `ssh-stamp-board-codegen`; this file declares only the pin spelling and
//! the `take_uart_mux!` macro.
//!
//! Adding a board = add a `boards/{name}.toml` file + a `board-{name}`
//! feature in `Cargo.toml`. No `.rs` file, no macro editing.

use board_codegen::emit::{MacroShell, PinField::Pin};
use board_codegen::{
    Board, Result, Target, emit, load_boards, validate, write_catalog, write_generated,
};
use serde::Deserialize;

const TARGET: Target = Target {
    crate_name: "ssh-stamp-bl616-boards",
    pin_token: |n| format!("$peripherals.P{n}"),
};

/// GPIOs reach a UART through one of twelve signal-matrix slots,
/// `UART_MUX{pin % 12}`, and `bl_hal::uart::Uart::new` takes the slot
/// alongside the pin.
const MUX: Target = Target {
    pin_token: |n| format!("$peripherals.UART_MUX{}", n % 12),
    ..TARGET
};

const UART_MUX: MacroShell = MacroShell {
    name: "take_uart_mux",
    doc: r"/// Extract the `UART_MUX` slots the board's UART pins are routed through.
///
/// Returns `(rx_mux, tx_mux)`, to go with `take_uart_pins!`.
///
/// # Panics
///
/// Compile-time error if no board feature is selected.
",
};

const CATALOG_NOTES: &str = "
The port routes the pins to UART0 through `UART_MUX` slot `pin % 12`.
";

/// The BL616 adds no tables of its own to a `boards/*.toml`.
#[derive(Debug, Deserialize)]
struct Bl616 {}

fn main() -> Result<()> {
    println!("cargo:rerun-if-changed=boards/");

    let boards: Vec<Board<Bl616>> = load_boards()?;
    validate::features(&boards)?;

    let mut out = String::new();
    emit::header(&mut out);
    emit::board_trait(&mut out);
    emit::structs(&mut out, &boards)?;
    emit::uart_pins(&mut out, &TARGET, &boards);
    emit::pin_macro(&mut out, &MUX, &UART_MUX, &boards, |b| {
        Ok(vec![Pin(b.uart_rx), Pin(b.uart_tx)])
    });
    emit::select_board(&mut out, &boards);
    write_generated(&out)?;

    write_catalog(&emit::catalog(&boards, &[], CATALOG_NOTES)?)
}
