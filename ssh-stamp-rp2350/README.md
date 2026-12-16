<!--
SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>

SPDX-License-Identifier: GPL-3.0-or-later
-->

# ssh-stamp-rp2350

RP2350 / Pico 2 port of `ssh-stamp` for the [W6300-EVB-Pico2]: SSH in,
UART out, over **wired Ethernet** via the onboard WIZnet W6300.

[W6300-EVB-Pico2]: https://docs.wiznet.io/Product/Chip/Ethernet/W6300/w6300-evb-pico2

> **Status: working on hardware.** Verified end to end on a W6300-EVB-Pico2:
> the W6300 comes up over PIO SPI, the PHY links, DHCP hands out an address
> and an SSH session bridges to the UART. See
> [Verified](#what-is-actually-verified) for what that covers and
> [Not yet](#what-is-not) for what it does not.

## Prerequisites

```
rustup target add thumbv8m.main-none-eabihf
cargo install probe-rs-tools --locked   # SWD flashing + logs
# or, for drag-and-drop flashing without a probe:
cargo install elf2uf2-rs --locked
```

## Build and flash

This port is not wired into the workspace's `xtask` runner yet, so build
it with plain cargo. The `thumbv8m.main-none-eabihf` runner in
`.cargo/config.toml` is probe-rs, so `cargo run` flashes and attaches over
SWD:

```
cargo build --release -p ssh-stamp-rp2350 --target thumbv8m.main-none-eabihf
cargo run   --release -p ssh-stamp-rp2350 --target thumbv8m.main-none-eabihf
```

Logs come out of the Pico 2's **USB port as a CDC serial device**, so no
debug probe is required just to watch it boot:

```
picocom /dev/ttyACM0        # any baud rate
```

There is a deliberate 2-second pause after boot so the host has time to
enumerate the port before the first log line.

Without a probe, flash over BOOTSEL: hold BOOTSEL while plugging USB (or
send `b` on the log port of a running board), then load the ELF. Use
`picotool`; `elf2uf2-rs` tags its blocks with the RP2040 family ID, which
the RP2350 boot ROM rejects:

```
picotool load -x target/thumbv8m.main-none-eabihf/release/ssh-stamp-rp2350
```

## Pinout

Pins live in the [`ssh-stamp-rp2350-boards`](../ssh-stamp-rp2350-boards)
BSP crate. Each PCB is one `boards/*.toml`, and `build.rs` generates the `take_uart_pins!`,
`take_ethernet_pins!` and `select_board!` macros the binary uses; nothing
here hard-codes a GPIO number. `cargo doc -p ssh-stamp-rp2350-boards
--target thumbv8m.main-none-eabihf --features board-w6300-evb-pico2`
renders the generated board catalog on the crate's front page.

| Signal         | GPIO | How it is driven                              |
|----------------|------|-----------------------------------------------|
| UART0 TX / RX  | 0/1  | hardware UART — this is the bridged serial line |
| W6300 INTn     | 15   | GPIO input, pull-up; driver waits on the edge |
| W6300 CSn      | 16   | GPIO output, toggled by `ExclusiveDevice`     |
| W6300 SCLK     | 17   | PIO side-set                                  |
| W6300 IO0/MOSI | 18   | PIO `OUT`                                     |
| W6300 IO1/MISO | 19   | PIO `IN`                                      |
| W6300 IO2/IO3  | 20/21| **unused** — single-SPI only, see below       |
| W6300 RSTn     | 22   | GPIO output, pulsed by the driver at init     |

Adding another RP-based board means dropping in a TOML plus a
`board-<name>` feature — no Rust changes. The macros hand back embassy-rp's
concrete `PIN_n` singletons instead of erasing to `AnyPin`, because
embassy-rp constrains UART pins with per-instance `TxPin`/`RxPin` traits
that `AnyPin` does not implement.

### Why PIO instead of hardware SPI

The board's `(CS, SCK, IO0, IO1) = (16, 17, 18, 19)` does not match the
RP2350's SPI0 function map (`16=RX, 17=CSn, 18=SCK, 19=TX`). PIO can put
SPI on arbitrary pins; the hardware block cannot, short of rewiring.

### Why single SPI, not QSPI

The board's headline feature is quad SPI (>80 Mbps). `embassy-net-wiznet`
0.3 implements the W6300 in **single-SPI mode only** — quad support is
[embassy-rs/embassy#4662] (PR #5809), still open. So IO2/IO3 stay
unconfigured and the bus runs single-bit at 37.5 MHz, about 15 Mbit/s
each way. An SSH terminal bridge needs kilobits.

### Why our own PIO SPI program

embassy-rp's generic PIO SPI reads MISO half an SCK period after the W6300
starts driving it, through the GPIO input synchroniser, with slow SCK
edges. On this board that breaks between 15 and 15.5 MHz: `VERSIONR`
still reads `0x11`, but longer reads come back corrupted.
`src/pio_spi.rs` samples on the falling edge that ends each bit, a full
period after the chip drives it (as WIZnet's own driver does), skips the
synchroniser and drives SCK hard. It runs at 37.5 MHz with no errors.

Measured on this board, cabled straight to a laptop, with ICMP echoes of
1472 bytes:

| Bus | SPI clock | Echo throughput, each way |
|---|---|---|
| embassy-rp generic PIO SPI | 8 MHz | 3.5 Mbit/s |
| embassy-rp generic PIO SPI | 18.75 MHz | fails init (`VERSION=0x08`) |
| `pio_spi` | 37.5 MHz | 14.8 Mbit/s, 0 lost in 75,000 |

[embassy-rs/embassy#4662]: https://github.com/embassy-rs/embassy/issues/4662

## Flash map

```
0x10000000  .vector_table
0x10000114  .start_block      <- RP2350 IMAGE_DEF, must be in first 4 KiB
0x10000128  .text / .rodata   (~309 KiB today)
   ...
0x103FF000  ssh-stamp config  <- 4 KiB, one erase sector
0x10400000  end of declared 4 MiB
```

`flash.rs` hands the config store the top sector through the shared
`ssh_stamp::store::ConfigWindow`, which rejects every access outside it, so
a store bug cannot scribble on the firmware.

## First boot

The address comes from DHCP, or from the static fallback (`192.168.4.1/24` unless built with
`SSH_STAMP_CONFIG_IPV4_ADDRESS`) when nothing answers. Once provisioned,
`SSH_STAMP_IPV4` pins a static address and skips DHCP; see
[USING.md](../docs/USING.md).

1. Flash (see above) and watch the USB log for `W6300: IPv4 <addr>`.
2. `ssh -o SendEnv=SSH_STAMP_PUBKEY root@<addr>` with `SSH_STAMP_PUBKEY`
   set to your public key. The host key fingerprint is printed at boot;
   compare it on first connect.

The MAC is drawn at random on first boot and persisted with the rest
of the config, so it is stable across reboots.

## What is actually verified

On a real W6300-EVB-Pico2:

- The W6300 answers over PIO SPI at 37.5 MHz (`VERSION=0x11`), the PHY
  reports link, and DHCP hands out an address.
- SSH in over that address, with the UART bridged to the session.
- Randomness comes from a ChaCha20 DRBG seeded and periodically reseeded
  from the RP2350 TRNG, not the ROSC counter. It generates the SSH host
  key, and the key survives reboots along with the rest of the config in
  the top flash sector.
- The static fallback takes over when no DHCP server answers, so a board
  cabled straight to a laptop is still reachable.

And at build time:

- Compiles and links clean for `thumbv8m.main-none-eabihf`; clippy clean
  at `-D warnings`.
- `.start_block` lands at `0x10000114`, inside the first 4 KiB where the
  boot ROM looks for it (`readelf -S`).
- Image ends around `0x1004D500`, far below the config sector.

## What is not

- **Quad SPI is unused.** Single-bit only, for the upstream reason above.
- **OTA is not implemented.** Booting a new image needs a bootloader jump
  or the boot ROM's trial-boot calls, and both need `unsafe`, which the
  workspace forbids. Every `OtaActions` method refuses rather than
  accepting an upload that could never boot. Reflash over USB or SWD.
- The `embassy-net-wiznet` driver is vendored (`vendor/`): its fixes are
  merged upstream, but the release carrying them needs the xarxa-based
  `embassy-net`, which ssh-stamp has not been ported to yet.
