<!--
SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>

SPDX-License-Identifier: GPL-3.0-or-later
-->

# bflb-isp

Flashes Bouffalo BL616 boards over USB through the boot ROM's ISP mode, with
no vendor tools. `cargo xtask <board> run` and `cargo xtask reset` use it.

- `image` packs a firmware ELF that runs in place from flash behind the boot
  header the ROM checks: SDK default flash and clock settings, CRC32s and the
  image's SHA-256. It is derived from `bl-usb-load pack-flash` in
  [bl-hal](https://github.com/ArthurHeymans/bl-hal).
- `isp` talks to the ROM: handshake, boot info, flash setup, erase, write,
  SHA-256 read-back and reset. The BL616 ROM programs flash itself, so no
  loader is uploaded. The command set follows Bouffalo's MIT-licensed
  `bflb-iot-tool`.

Hold BOOT while plugging the board in to start ISP mode. The port is found by
its USB ID, `349b:6160`.

This is not a probe-rs probe: probe-rs flashes by halting the core and running
a flash algorithm, and the ISP protocol has no halt or register access. A
probe-rs target for the BL616 would go through JTAG instead.
