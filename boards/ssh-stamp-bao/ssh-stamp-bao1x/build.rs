// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Links the firmware with `bao1x.x`, the image layout from `bao1x-embassy`,
//! followed by riscv-rt's `link.x`, which needs its `REGION_*` aliases.

fn main() {
    println!("cargo:rustc-link-arg-bins=-Tbao1x.x");
    println!("cargo:rustc-link-arg-bins=-Tlink.x");
    println!("cargo:rerun-if-changed=build.rs");
}
