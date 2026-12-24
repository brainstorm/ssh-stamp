<!--
SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
SPDX-FileCopyrightText: 2026 Marko Malenic <mmalenic1@gmail.com>

SPDX-License-Identifier: GPL-3.0-or-later
-->

# Building

Everything is driven by `cargo xtask`, which knows every board, chip,
toolchain and target triple the project supports. Start with:

```
cargo xtask list        # what can I build?
cargo xtask             # usage
```

Tooling is controlled by `rust-toolchain.toml`. On a fresh host you'll typically need the Rust source component and a flasher (we use `espflash` below as an example):

```
rustup toolchain install
cargo install espflash --locked
```

Xtensa targets (ESP32/ESP32-S2/S3) do require `espup` in addition to `rustup`:

```
cargo install espup
espup install
source $HOME/export-esp.sh
```

## Building

Name either a **board** (builds the firmware binary) or a library only **chip**
(for chips with no board definition yet), then write the rest of the line as
you would for plain cargo:

```
cargo xtask esp32c6-devkitc build --release                    # a board
cargo xtask esp32c3 build --release                            # a chip, library only
cargo xtask waveshare-esp32-s3-touch-lcd-43 build --release    # Xtensa, picks the esp toolchain itself
```

Because the rest of the line is cargo's, every cargo flag works unchanged:

```
cargo xtask esp32c6-devkitc build --release --features sftp-ota
cargo xtask waveshare-esp32-s3-touch-lcd-43 build --release --features can-no-ack
cargo xtask esp32c6-devkitc build --timings
cargo xtask esp32c6-devkitc tree -i esp-hal
```

You do not need to remember which targets need `+esp` or `-Zbuild-std`:
that lives in [`xtask/src/board.rs`](../xtask/src/board.rs), and
`cargo xtask list` prints the known boards.

## Flashing

`run` builds, flashes and opens the serial monitor (via the `runner`
configured per target triple in `.cargo/config.toml`):

```
cargo xtask esp32c6-devkitc run --release
```

## The BL616 port

The Bouffalo BL616 port lives in [`boards/ssh-stamp-bl`](../boards/ssh-stamp-bl/README.md),
a cargo workspace of its own because its HAL needs its own `riscv-rt`. xtask
builds it from there (`cargo xtask sipeed-m0s-dock build --release`), and
flashes it through the boot ROM with [`tools/bflb-isp`](../tools/bflb-isp); see
its README.

## The Baochip-1x port

The port to Baochip's Dabao board lives in
[`boards/ssh-stamp-bao`](../boards/ssh-stamp-bao/README.md), a cargo
workspace of its own because its HAL needs its own `riscv-rt`. It needs a
checkout of `bao1x-embassy`, its HAL, next to this repository. The board has no
radio: SSH runs over a USB network link (`dabao`) or a W5500 Ethernet module
(`dabao-w5500`). Read its README before flashing a board for the first time, as
that is irreversible.

## Everything CI checks

```
cargo xtask esp32c6-devkitc build --release    # one CI job per board and chip
cargo xtask esp32c6-devkitc clippy --release -- -D warnings
cargo clippy -p xtask --all-targets -- -D warnings
cargo fmt --all -- --check
cargo xtask esp32c6-devkitc doc --no-deps --lib --workspace --exclude xtask --exclude bflb-isp
cargo test              # host-side crates, scoped by workspace default-members
cargo fmt --all --manifest-path boards/ssh-stamp-bl/Cargo.toml -- --check
RUSTFLAGS='-C force-frame-pointers --cfg getrandom_backend="extern_impl"' \
  cargo publish --workspace --dry-run --target riscv32imac-unknown-none-elf
```

Docs build against a board so the build script generates a real pin layout
for the crate front pages.

## Adding a board

1. Drop a `boards/<name>.toml` into the relevant BSP crate, with the pin map
   and a `[build]` section naming its chip. BSP crates live under
   `boards/ssh-stamp-<manufacturer>/`; for Espressif boards the file goes in
   `boards/ssh-stamp-esp/ssh-stamp-esp32-boards/boards/`:
   ```toml
   [pins]
   uart_rx = 10
   uart_tx = 11
   # can_tx / can_rx and i2c_sda / i2c_scl for the buses the board breaks
   # out; leave out the ones it does not, they show up as `x` in the catalog

   [build]
   chip = "esp32c6"
   # features = ["can"]   # optional: features this board always needs
   ```
2. Add the matching `board-<name>` feature in that platform's `Cargo.toml`.
3. Register the board in `BOARDS` in
   [`xtask/src/board.rs`](../xtask/src/board.rs) using the name, feature, target
   triple, toolchain and RAM windows. This is what `cargo xtask list` will use.  
   Add it to the matrix in `.github/workflows/build.yml` if it should get its own CI job.

The `build.rs` validates the feature against the TOML files, and the
pin layout on the crate's documentation front page is regenerated from
them on the next doc build.

## Adding a chip

Add a `Chip` entry to `CHIPS` in [`xtask/src/board.rs`](../xtask/src/board.rs) with its target triple and
toolchain.

## Releasing

A `vX.Y.Z` tag builds firmware images for every board and attaches them to a
GitHub Release. The same tag publishes the crates to crates.io, and docs.rs
then builds their API documentation.

1. Bump `version` under `[workspace.package]` in the root `Cargo.toml`, and
   the matching `version` of the workspace crates under
   `[workspace.dependencies]`. Every crate shares that one version.
2. Merge, then tag and push: `git tag vX.Y.Z && git push origin vX.Y.Z`.

`ssh-stamp-esp32-hil` and `xtask` have `publish = false` and are never
published.

How docs.rs builds each crate (target, features, cfgs) is set in its
`[package.metadata.docs.rs]` table. It does not read `.cargo/config.toml`, so
settings from there that the docs need are repeated in that table.

The CI job publishes through crates.io trusted publishing, which needs the
crate to already exist on crates.io. The first release of a new crate is
therefore published by hand:

```
cargo login
RUSTFLAGS='-C force-frame-pointers --cfg getrandom_backend="extern_impl"' \
  cargo publish --workspace --target riscv32imac-unknown-none-elf
```

Then, in each crate's settings on crates.io, add `brainstorm/ssh-stamp` with
workflow `release.yml` as a trusted publisher, and invite the other
maintainers as owners.
