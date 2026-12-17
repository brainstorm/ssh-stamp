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

This builds the firmware and ssh-stamp's bootloader, writes the bootloader
behind the 4 KiB boot header the boot ROM expects at offset 0, clears the
update records, writes the firmware into slot A, checks the flash's SHA-256,
resets the board and prints the firmware's USB log. The flasher is
[`tools/bflb-isp`](../../tools/bflb-isp), which speaks the boot ROM's ISP
protocol directly, so no vendor tool is needed. Set `BFLB_PORT` to pick the
port if several boards are in ISP mode.

## Flash layout

| Offset | Size | Contents |
|---|---|---|
| `0x000000` | 56 KiB | Boot header and bootloader ([`ssh-stamp-bl616-boot`](ssh-stamp-bl616-boot)) |
| `0x00E000` | 8 KiB | Update records |
| `0x010000` | 1984 KiB | Slot A, written by a USB flash |
| `0x200000` | 1984 KiB | Slot B |
| `0x3FF000` | 4 KiB | ssh-stamp config (host key, Wi-Fi credentials, users) |

The boot ROM starts the bootloader, which picks a slot and maps it at
`0xA000_0000`, so the firmware runs in place from either slot unchanged.

To reprovision, put the board in ISP mode again and erase the config sector:

```sh
cargo xtask reset --board sipeed-m0s-dock
```

## OTA updates

Build with `sftp-ota`, and take the update from the ELF as it sits in a slot:

```sh
cargo xtask sipeed-m0s-dock build --release --features sftp-ota
rust-objcopy -O binary \
  target/boards/sipeed-m0s-dock/riscv32imac-unknown-none-elf/release/ssh-stamp-bl616 \
  ssh-stamp.bin
cargo packer -- ssh-stamp.bin
sftp 192.168.4.1 <<< $'put ssh-stamp.ota'
```

`rust-objcopy` comes with `cargo install cargo-binutils` and
`rustup component add llvm-tools`. The firmware writes the update into the
slot it is not running from, checks its SHA-256 and resets. The bootloader
checks it again and starts it on trial; the new firmware confirms itself once
its network is up. If it resets before then, the bootloader rolls back to
the previous slot.

While a new image is still on trial, further uploads are refused: the other
slot is its fallback.

## Limitations

- **A trial image that hangs** without resetting stays hung until a power
  cycle, which then rolls it back; nothing watches it yet.
- **2.4 GHz only.** The radio has no 5 GHz band, so a 5 GHz band setting is
  ignored with a warning in the log.
- **Group frames from the soft AP** go out as one unicast copy per associated
  station: bl-hal's soft AP has no group-key transmit path yet.
