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
| Base | crates.io release 0.3.0, unmodified except for `src/device.rs` |
| Licence | MIT OR Apache-2.0 (see `.reuse/dep5`) |
| Status | part on embassy `main`, part pending upstream; see [Retiring this](#retiring-this) |

`src/device.rs` is 0.3.0's with `read_frame` and `write_frame` taken from
embassy `main`, plus one pending fix. Three failure modes in the MACRAW
path, all reachable on the W6300-EVB-Pico2:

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
   gave the expected 2% loss and nothing else. Pending upstream.

This matters more here than it looks: the W6300 init path disables the
MAC address filter (upstream found DHCP fails with it on), so every frame
on the segment reaches this code.

### Keeping it honest

`vendor/check.sh` runs in CI. It downloads the 0.3.0 release and fails if
anything other than `src/device.rs` differs, so an undocumented local
change cannot slip in, and it warns as soon as crates.io carries a newer
release, which is the cue to retire the copy. Run it locally the same way:

```
vendor/check.sh
```

### Retiring this

Fixes 1 and 2 are on embassy `main` (`70938e8`) but unreleased. Fix 3
is the branch `wiznet-rx-resync` on <https://github.com/brainstorm/embassy>,
to be proposed upstream with a reference to this port's PR.

When a release carries all three: delete `vendor/embassy-net-wiznet/`
and `vendor/check.sh`'s entry for it, drop the `[patch.crates-io]` block
and the `exclude` entry from the root `Cargo.toml`, drop the
`vendor/embassy-net-wiznet/*` stanza from `.reuse/dep5`, and bump
`embassy-net-wiznet` in `ssh-stamp-rp2350/Cargo.toml`.

A git dependency on embassy's `main` is not an option in the meantime:
patching one crate out of that monorepo resolves its sibling path deps
from git as well, which pulls in a second `embassy-time-driver`, and cargo
refuses two packages declaring the same `links = "embassy-time"` as
embassy-rp already does.
