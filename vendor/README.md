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
| Status | backport: every fix below is merged on embassy `main`, none released yet; see [Retiring this](#retiring-this) |

Both files are taken from embassy `main` (at ea66fbdf), so this is 0.3.0's
API with `main`'s driver behaviour. `src/chip/w6300.rs` is byte-identical
to `main`'s. `src/device.rs` differs from `main` only in logging: 0.3.0 has
no `fmt.rs`, so the chip version error goes through `defmt` directly and
the bogus-size warning is left out.

Failure modes in the MACRAW path this fixes, all reachable on the
W6300-EVB-Pico2:

1. **A frame size header below 2 panics** (`raw - 2` underflows), and one
   larger than the caller's buffer indexes past it. embassy#5706.
2. **`write_frame` starves the executor** while it waits for TX buffer
   space: the free size read can complete without suspending, so the loop
   never yields. embassy#7299.
3. **A corrupt header desynchronises RX for good.** 0.3.0 skips by
   whatever size the header claims, so a header claiming more than was
   received moves the read pointer past the chip's write pointer. The
   driver then replays stale ring buffer contents as new frames. Injecting
   one such header every 50 frames on this board gave 38% ping loss, 345
   duplicate replies and multi-second RTTs. With the fix (discard what was
   received, as Espressif's driver does in `wiznet_reset_rx_buffer`) it
   gave the expected 2% loss and nothing else. embassy#7818.
4. **The W6300 MAC filter was off.** Upstream disabled it because DHCP
   failed with it on. With the filter on, DHCP, ARP, SSH and every load
   test work, so that failure was most likely the marginal SPI clock
   rather than the filter. embassy#7838.
5. **The W6300 socket buffers were 4 KiB**, which holds two full-size
   frames: bursts of four 1,400-byte pings lost half their replies. At
   16 KiB, the chip's whole RX memory, bursts of up to 11 frames get
   through. embassy#7838.
6. **Every W6300 access was four SPI operations**: instruction, address
   and dummy phases each as a separate write, then the data. Each
   operation is a DMA round trip, and one echoed frame takes about 13
   accesses. Sending the three header phases as one 4-byte write, and
   reading data with `Operation::Read` rather than `TransferInPlace`,
   raised echo throughput from 12.1 to 14.9 Mbit/s and small-frame echoes
   from 3,300 to 4,300 per second. embassy#7838.

Corrupt headers do not happen on this board with a working SPI bus: none
in about 63,000 frames under floods and bursts with fix 3 disabled at
8 MHz, nor in 75,000 at 37.5 MHz on `ssh-stamp-rp2350/src/pio_spi.rs`.
They come from SPI reads past the bus's timing limit: embassy-rp's generic
PIO SPI sampled MISO through the input synchroniser, which on this board
stops working between 15 and 15.5 MHz (bypassed upstream by embassy#7836).

A MAC address readback on init was tried and dropped (embassy#7839): it
breaks the W6100, whose MAC write needs an unlock first, and `VERSIONR`
already catches a dead bus.

### Keeping it honest

`vendor/check.sh` runs in CI. It downloads the 0.3.0 release and fails if
anything other than `src/device.rs` and `src/chip/w6300.rs` differs, so
an undocumented local change cannot slip in, and it warns as soon as
crates.io carries a newer release, which is the cue to retire the copy.
Run it locally the same way:

```
vendor/check.sh
```

### Retiring this

The next `embassy-net-wiznet` release (0.4.0) is built on `xarxa-driver`
0.2, which only the unreleased xarxa-based `embassy-net` accepts. Taking it
means porting ssh-stamp's network stack (shared with the ESP32 targets)
off `embassy-net` 0.8, which also needs a replacement for
`edge-nal-embassy`.

A git dependency on embassy `main` works for dependency resolution only if
the whole time/sync family is patched from the same rev
(`embassy-net-driver-channel`, `-time`, `-time-driver`,
`-time-queue-utils`, `-executor`, `-executor-macros`,
`-executor-timer-queue`, `-sync`, `-futures`); patching
`embassy-net-wiznet` alone pulls a second `embassy-time-driver` and cargo
refuses two packages with `links = "embassy-time"`. It still does not
compile until the stack is ported, for the reason above.

Once ported: delete `vendor/embassy-net-wiznet/` and `vendor/check.sh`'s
entry for it, drop the `[patch.crates-io]` block and the `exclude` entry
from the root `Cargo.toml`, drop the `vendor/embassy-net-wiznet/*` stanza
from `.reuse/dep5` and the `vendor/check.sh` CI step, and bump
`embassy-net-wiznet` in `ssh-stamp-rp2350/Cargo.toml`.
