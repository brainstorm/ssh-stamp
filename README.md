<!--
SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
SPDX-FileCopyrightText: 2026 Julio Beltran Ortega <jubeormk1@gmail.com>
SPDX-FileCopyrightText: 2026 Angus Gratton <gus@projectgus.com>
SPDX-FileCopyrightText: 2026 Anthony Tambasco <anthony.tambasco@fastmail.com>

SPDX-License-Identifier: GPL-3.0-or-later
-->

[![REUSE status](https://api.reuse.software/badge/github.com/brainstorm/ssh-stamp)](https://api.reuse.software/info/github.com/brainstorm/ssh-stamp)
[![crates.io](https://img.shields.io/crates/v/ssh-stamp.svg)](https://crates.io/crates/ssh-stamp)
[![docs.rs](https://img.shields.io/docsrs/ssh-stamp)](https://docs.rs/ssh-stamp)

# SSH Stamp

SSH-stamp is a bridge that connects SSH with well known electrical protocols such as UART, I2C, CAN, etc... aimed but not limited to embedded hardware hackers and tinkerers.

![what_is_ssh_stamp](./docs/img/ssh_stamp_architecture.svg)

It replaces traditional serial cables (a.k.a USB2TTL converters) with encrypted SSH access for debugging, automation, telemetry, and embedded development. 

The SSH connection can be established via WiFi, enabling untethered (and secure) access to, for instance, moving robots.

## Using

Refer to [building](./docs/BUILDING.md) if you are not using our binary releases and [using](./docs/USING.md) documentation.

## API documentation

The API docs for each crate are published on docs.rs:

- [ssh-stamp](https://docs.rs/ssh-stamp): platform-agnostic core (SSH server, configuration, serial bridging)
- [ssh-stamp-hal](https://docs.rs/ssh-stamp-hal): hardware abstraction traits a port implements
- [ssh-stamp-esp32](https://docs.rs/ssh-stamp-esp32): ESP32 port
- [ssh-stamp-esp32-boards](https://docs.rs/ssh-stamp-esp32-boards): supported boards and their pin assignments
- [ssh-stamp-esp32-entropy](https://docs.rs/ssh-stamp-esp32-entropy): ESP32 entropy source lifecycle and `getrandom` backend
- [ssh-stamp-ota](https://docs.rs/ssh-stamp-ota): SFTP-based OTA updates

## Targets

Espressif ICs are supported over WiFi, and the RP2350 over wired Ethernet on the [WIZnet W6300-EVB-Pico2](./ssh-stamp-rp2350/README.md). Other targets (i.e Dabao-1x) are planned in the future.

`cargo xtask list` shows every board and chip the tree can build; see [building](./docs/BUILDING.md).

## Acknowledgement

[This project][nlnet-grant] was funded through the NGI0 Commons Fund, a fund established by NLnet with financial support from the European Commission's Next Generation Internet programme, under the aegis of DG Communications Networks, Content and Technology under grant agreement No 101135429.

<table>
    <tr>
        <td align="center" width="50%"><img src="https://nlnet.nl/logo/banner.svg" alt="NLnet foundation logo" style="width:90%"></td>
        <td align="center"><img src="https://nlnet.nl/image/logos/NGI0_tag.svg" alt="NGI0 logo" style="width:90%"></td>
    </tr>
</table>

[nlnet-grant]: https://nlnet.nl/project/SSH-Stamp/
