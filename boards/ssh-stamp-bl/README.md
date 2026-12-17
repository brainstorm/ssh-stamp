<!--
SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>

SPDX-License-Identifier: GPL-3.0-or-later
-->

# ssh-stamp on the Bouffalo BL616

The BL616 port runs on [bl-hal](https://github.com/ArthurHeymans/bl-hal), a
pure-Rust HAL with Embassy drivers. The radio stack, WPA2 included, is Rust:
nothing links Bouffalo's wireless libraries and there is no `FreeRTOS`.

| Board | Feature | UART RX | UART TX |
|---|---|---|---|
| [Sipeed M0S Dock](https://wiki.sipeed.com/hardware/en/maixzero/m0s/m0s.html) | `board-sipeed-m0s-dock` (default) | GPIO22 | GPIO21 |

## Building

This directory is a cargo workspace of its own. bl-hal links `riscv-rt` 0.18
and esp-hal links `esp-riscv-rt`, and cargo allows one `links = "riscv-rt"`
per lockfile, so these crates cannot share the root workspace. They take
`ssh-stamp` and `ssh-stamp-hal` by path.

xtask runs cargo from here for the board:

```sh
cargo xtask sipeed-m0s-dock build --release
cargo xtask sipeed-m0s-dock clippy --release -- -D warnings
cargo xtask size --board sipeed-m0s-dock
```

bl-hal is pinned to a revision of
[brainstorm/bl-hal](https://github.com/brainstorm/bl-hal) that adds the soft
AP's embassy-net driver and `Flash::new_xip`. Both are proposed upstream; the
pin moves to ArthurHeymans/bl-hal once they merge.

## Flashing

Hold BOOT while plugging in USB to start the boot ROM's ISP mode, then:

```sh
cargo xtask sipeed-m0s-dock run --release
```

This builds, packs the ELF behind the 4 KiB boot header the boot ROM expects
at offset 0, writes it through the boot ROM, checks the flash's SHA-256,
resets the board and prints the firmware's USB log. The flasher is
[`tools/bflb-isp`](../../tools/bflb-isp), which speaks the boot ROM's ISP
protocol directly, so no vendor tool is needed. Set `BFLB_PORT` to pick the
port if several boards are in ISP mode.

## Flash layout

| Offset | Size | Contents |
|---|---|---|
| `0x000000` | 4 KiB | Boot header |
| `0x001000` | up to 4 MiB − 8 KiB | Firmware, executed in place at `0xA000_0000` |
| `0x3FF000` | 4 KiB | ssh-stamp config (host key, Wi-Fi credentials, users) |

To reprovision, put the board in ISP mode again and erase the config sector:

```sh
cargo xtask reset --board sipeed-m0s-dock
```

## Limitations

- **No OTA.** The firmware boots straight from the boot ROM with no
  second-stage bootloader, so nothing would boot a second image. SFTP uploads
  are refused; reflash over USB.
- **2.4 GHz only.** The radio has no 5 GHz band, so a 5 GHz band setting is
  ignored with a warning in the log.
- **Group frames from the soft AP** go out as one unicast copy per associated
  station: bl-hal's soft AP has no group-key transmit path yet.
