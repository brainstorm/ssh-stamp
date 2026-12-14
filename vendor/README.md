<!--
SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>

SPDX-License-Identifier: GPL-3.0-or-later
-->

# vendor/

Third-party crates carried in-tree because ssh-stamp needs a fix that has
no released version yet. Each is an unmodified upstream release plus a
minimal patch, kept diffable against the release it came from.

These are **not** workspace members (see `exclude` in the root
`Cargo.toml`), so `cargo fmt --all` and the workspace lints leave them
alone. They are wired in through `[patch.crates-io]`, which means every
crate in the graph gets the patched version, not just the one that asked
for it.

Nothing should live here without an exit plan. Each entry states what it
changes, where that change is going, and what to delete when it lands.

## embassy-net-wiznet 0.3.0

| | |
|---|---|
| Upstream | <https://github.com/embassy-rs/embassy/tree/main/embassy-net-wiznet> |
| Base | crates.io release 0.3.0, unmodified except for `src/device.rs` and `src/chip/w6300.rs` |
| Licence | MIT OR Apache-2.0 (see `.reuse/dep5`) |
| Status | fixes 1–3 on embassy `main`, 4–6 not yet proposed; see [Retiring this](#retiring-this) |

`src/device.rs` is 0.3.0's with `read_frame` and `write_frame` taken from
embassy `main`, plus a MAC readback check; `src/chip/w6300.rs` carries two
W6300 settings. Failure modes in the MACRAW path, all reachable on the
W6300-EVB-Pico2:

1. **A frame size header below 2 panics** (`raw - 2` underflows), and one
   larger than the caller's buffer indexes past it. Fixed on `main` by
   embassy#5706.
2. **`write_frame` starves the executor** while it waits for TX buffer
   space: the free size read can complete without suspending, so the loop
   never yields. Fixed on `main` by embassy#7299, which yields between
   reads.
3. **A corrupt header desynchronises RX for good.** `main` still skips by
   whatever size the header claims, so a header claiming more than was
   received moves the read pointer past the chip's write pointer. The
   driver then replays stale ring buffer contents as new frames. Injecting
   one such header every 50 frames on this board gave 38% ping loss, 345
   duplicate replies and multi-second RTTs. With the fix (discard what was
   received, as Espressif's driver does in `wiznet_reset_rx_buffer`) it
   gave the expected 2% loss and nothing else. Merged as embassy#7818.

Corrupt headers do not happen on this board at its 8 MHz SPI clock: none
in about 63,000 frames under floods and bursts with fix 3 disabled. They
come from SPI reads near the clock limit. embassy-rp's PIO SPI samples
MISO about 2 PIO cycles after SCK falls, which on this board stops working
between 15 and 15.5 MHz. Upstream's W6300 example runs at 15 MHz.

4. **The W6300 MAC filter was off.** Upstream disabled it because DHCP
   failed with it on. With the filter on, DHCP, ARP, SSH and every load
   test work at 8 MHz, so that failure was most likely the marginal SPI
   clock rather than the filter.
5. **The W6300 socket buffer was 4 KiB**, which holds two full-size frames:
   bursts of four 1,400-byte pings lost half their replies. At 16 KiB, the
   chip's whole RX memory, bursts of up to 11 frames get through.
6. **Init only checked one version byte.** At 15.5 MHz `VERSIONR` still read
   correctly while the MAC address read back with five of six bytes
   corrupted, and the driver then ran on a bus that returned garbage.
   Writing the MAC and reading it back turns that into
   `InitError::MacAddressMismatch`.

### Keeping it honest

`vendor/check.sh` runs in CI. It downloads the 0.3.0 release and fails if
anything other than `src/device.rs` and `src/chip/w6300.rs` differs, so an undocumented local
change cannot slip in, and it warns as soon as crates.io carries a newer
release, which is the cue to retire the copy. Run it locally the same way:

```
vendor/check.sh
```

### Retiring this

Fixes 1–3 are on embassy `main` but unreleased; the next
`embassy-net-wiznet` release will be 0.4.0, built on the new `xarxa-driver`
API, so taking it means moving this port off `embassy-net` 0.8. Fixes 4–6
apply unchanged to `main` and have not been proposed yet.

When a release carries all six: delete `vendor/embassy-net-wiznet/`
and `vendor/check.sh`'s entry for it, drop the `[patch.crates-io]` block
and the `exclude` entry from the root `Cargo.toml`, drop the
`vendor/embassy-net-wiznet/*` stanza from `.reuse/dep5`, and bump
`embassy-net-wiznet` in `ssh-stamp-rp2350/Cargo.toml`.

A git dependency on embassy's `main` is not an option in the meantime:
patching one crate out of that monorepo resolves its sibling path deps
from git as well, which pulls in a second `embassy-time-driver`, and cargo
refuses two packages declaring the same `links = "embassy-time"` as
embassy-rp already does.
