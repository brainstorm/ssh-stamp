// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
// SPDX-FileCopyrightText: 2026 Marko Malenic <mmalenic1@gmail.com>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The board catalog.
//!
//! Renders the pin allocation of every known board as a Markdown page, which
//! the BSP crate's `src/lib.rs` includes into its front-page documentation
//! (see [`crate::write_catalog`]). Every platform's BSP crate generates its
//! own, so the table always sits with the boards it describes instead of in a
//! top-level page or a Markdown file under `docs/`.

use std::fmt::Write as _;

use crate::error::Result;
use crate::load::Board;
use crate::render::render;

/// A target-specific catalog column, appended after `UART TX`.
pub struct Column<E> {
    pub header: &'static str,
    pub cell: fn(&Board<E>) -> String,
}

/// Prose around the generated pin table. `{table}` receives the rows,
/// `{notes}` any target-specific paragraphs (e.g. what `(mux)` means).
const CATALOG_TMPL: &str = r"# Board catalog

Pin allocation for every board of this platform, generated from its
`boards/*.toml` files on each `cargo doc` (`cargo xtask <board> doc`) run. The TOML
files are the single source of truth: this table is the only place the
allocation is written down, and no README, guide or hand-written doc page
repeats it.

{table}
Cells are GPIO numbers. `x` marks a bus that is neither supported nor tested
on that board yet — either the hardware does not break it out, or nothing has
driven it there so far. Adding the pins to the board's TOML is what fills the
cell in, here and in the firmware.
{notes}
Select a board with `cargo xtask <board> build`, or with
`--features board-<board>` when driving cargo directly.
";

/// Render the board catalog as a Markdown page.
///
/// `extra` columns follow the common `Board | Chip | UART RX | UART TX` ones;
/// `notes` is inserted verbatim after the table's legend (pass `""` for
/// none).
///
/// # Errors
///
/// Returns an error only if writing to the output string fails.
pub fn catalog<E>(boards: &[Board<E>], extra: &[Column<E>], notes: &str) -> Result<String> {
    let mut table = String::from("| Board | Chip | UART RX | UART TX |");
    let mut rule = String::from("|---|---|---|---|");
    for column in extra {
        write!(table, " {} |", column.header)?;
        rule.push_str("---|");
    }
    table.push('\n');
    table.push_str(&rule);
    table.push('\n');

    for b in boards {
        // The board name doubles as the link to the vendor's board page, so
        // the table stays narrow enough to read without a URL column.
        let name = match &b.url {
            Some(url) => format!("[`{}`]({url})", b.name),
            None => format!("`{}`", b.name),
        };
        write!(
            table,
            "| {name} | {} | {} | {} |",
            b.chip.as_deref().unwrap_or("x"),
            b.uart_rx,
            b.uart_tx
        )?;
        for column in extra {
            write!(table, " {} |", (column.cell)(b))?;
        }
        table.push('\n');
    }

    Ok(render(CATALOG_TMPL, &[("table", &table), ("notes", notes)]))
}
