<!--
SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>

SPDX-License-Identifier: GPL-3.0-or-later
-->

# ssh-stamp on the Baochip-1x

The Baochip-1x has no radio, so SSH runs over its USB port by default: the board
shows up as a USB network adapter (CDC-NCM) with a serial port next to it for
the log.
The board is `192.168.4.1` and leases the host an address, without a gateway or
DNS server, so the host's Internet connection is left alone.

| Board | Feature | UART RX | UART TX |
|---|---|---|---|
| [Dabao](https://www.crowdsupply.com/baochip/dabao) | `board-dabao` (default) | PB13 | PB14 |
| Dabao with a W5500 module | `board-dabao-w5500` | PB13 | PB14 |

`dabao-w5500` uses [wired Ethernet](#wired-ethernet) instead of the USB network
link. **It has not run with a real W5500 yet.**

## Before the first flash

> **Flashing is irreversible.** The firmware is signed with Baochip's public
> developer key. The first time the chip's bootloader sees such an image, it
> erases the secrets the chip came with and marks it as a developer device for
> good. See "Security Model" in xous-core's
> [README-baochip.md](https://github.com/betrusted-io/xous-core/blob/main/README-baochip.md).

## Building and flashing

This directory is a cargo workspace of its own: the HAL links `riscv-rt` 0.18,
and cargo allows one `links = "riscv-rt"` per lockfile, which the root workspace
already uses. The drivers are in `bao1x-embassy`, which is expected next to the
ssh-stamp checkout.

Flashing needs `cargo install baoflash` and the board in boot1, its
bootloader: hold PROG while plugging it in.

```sh
cargo xtask dabao build --release
cargo xtask dabao run --release      # sign, flash, start, print the log
```

## Using it

```sh
export SSH_STAMP_PUBKEY="$(cat ~/.ssh/id_ed25519.pub)"
ssh -o SendEnv=SSH_STAMP_PUBKEY root@192.168.4.1
```

[docs/USING.md](../../docs/USING.md) has the rest. The Wi-Fi settings have no
effect here, and the `wifi_ap` part of the boot message can be ignored.

- **Set the key right away.** Until one is stored, whoever can reach the board
  over USB can store theirs.
- **Reboots stop in boot1 while "bootwait" is on**, and changing a UART setting
  reboots the board. Send `boot` on boot1's serial port to go on. To make the
  board start by itself, send `bootwait disable` there. That advances a one-way
  counter in the chip, which only has so many steps.
- **The target sees boot1's console** on the UART pins, at 1 Mbaud, during
  every boot.

If you lose the key, erase the config with the board in boot1:

```sh
cargo xtask reset --board dabao
```

## Wired Ethernet

Any W5500 module with a 3.3 V supply pin and INT on its header should do:
WIZnet's [WIZ850io](https://docs.wiznet.io/Product/ioModule/WIZ850io), or the
small boards sold as "W5500 Lite" or "USR-ES1". Go by the signal names, as the
pin order differs between modules:

| W5500 module | Dabao | Header pin |
|---|---|---|
| 3.3V | 3V3 | 36 |
| GND | GND | 13 |
| SCLK | PC0 | 14 |
| MOSI | PC1 | 12 |
| MISO | PC2 | 11 |
| SCSn (CS) | PC3 | 10 |
| INTn | PC7 | 9 |
| RSTn | PC8 | 7 |

INTn is needed: without it nothing is received. Keep the wires short.

**Store your key over USB before connecting the board to a network**, where
anyone could otherwise store theirs first. Both builds share the config:

```sh
cargo xtask dabao run --release        # then log in once, as above
cargo xtask dabao-w5500 run --release  # keeps the key
```

The board takes its address from DHCP and prints it to the USB log. If no lease
comes within 20 seconds of the cable being plugged in, it takes `192.168.4.1`.

For a board of your own, the chip is
[C32843](https://jlcpcb.com/partdetail/WIZNET-W5500/C32843) at LCSC and JLCPCB,
an Extended part. JLCPCB had no Ethernet controller or PHY among its Basic or
Preferred parts in December 2026.

## Memory layout

| Address | Size | Contents |
|---|---|---|
| `0x6000_0000` | 384 KiB | boot0 and boot1, never written |
| `0x6006_0000` | 1 MiB | Signature block and firmware |
| `0x6016_0000` | 4 KiB + 32 B | Marker and ssh-stamp config |

## Limitations

- **No OTA updates.** boot1 has a single program slot and starts nothing but
  signed images.
- **No odd parity.** The UART has even parity or none.
- **CAN and I2C** tunnelling are not ported.
