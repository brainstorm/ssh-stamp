// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Board Support Package for ssh-stamp-bl616.
//!
//! Board definitions live in `boards/*.toml` (one file per board, containing
//! pin mappings and an optional documentation URL). The `build.rs` reads
//! those TOML files and generates all Rust code — board structs, the
//! [`take_uart_pins!`] and [`take_uart_mux!`] macros and the
//! [`select_board!`] macro — into `OUT_DIR/boards_gen.rs`, included here.
//!
//! The TOML files are the single source of truth for pin numbers. No human
//! writes or edits the generated Rust code.
#![doc = include_str!(concat!(env!("OUT_DIR"), "/board_catalog.md"))]
//! # Adding a board
//!
//! 1. Create `boards/{board-name}.toml` with a `[pins]` section (`uart_rx`
//!    and `uart_tx`), a `[build]` section naming its chip, and an optional
//!    `url`.
//! 2. Add `board-{name} = []` to `[features]` in `Cargo.toml`.
//!
//! No `.rs` file, no macro editing. The `build.rs` validates that selected
//! features have matching TOML files, and the board shows up in the catalog
//! above on the next `cargo doc`.
#![no_std]

include!(concat!(env!("OUT_DIR"), "/boards_gen.rs"));
