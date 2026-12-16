#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
#
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Keeps vendor/ honest against upstream (see vendor/README.md):
#
#  1. Each vendored crate must equal its crates.io release except for the
#     files listed below. Fails otherwise, so an undocumented local change
#     cannot slip in.
#  2. Warns when crates.io has a newer release than the vendored base:
#     the cue to check whether it carries our fixes and retire the copy.
#
# Usage: vendor/check.sh   (needs curl and network access to crates.io)

set -euo pipefail

cd "$(dirname "$0")"

# name  version  files allowed to differ (space separated)
CRATES=(
  "embassy-net-wiznet 0.3.0 src/device.rs src/chip/w6300.rs"
)

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

status=0
for entry in "${CRATES[@]}"; do
  read -r name version allowed <<<"$entry"

  curl -fsSL "https://static.crates.io/crates/$name/$name-$version.crate" |
    tar -xz -C "$work"
  upstream="$work/$name-$version"

  # Compare the sources cargo builds from; packaging metadata that crates.io
  # adds or rewrites (Cargo.toml.orig, .cargo_vcs_info.json) is not ours.
  changed=$(diff -rq "$upstream/src" "$name/src" | sed -E \
    -e "s|^Files $upstream/([^ ]+) and .* differ$|\1|" \
    -e "s|^Only in $upstream/src(/[^:]*)?: (.*)$|src\1/\2 (removed)|" \
    -e "s|^Only in $name/src(/[^:]*)?: (.*)$|src\1/\2 (added)|" || true)

  unexpected=""
  for file in $changed; do
    case " $allowed " in
      *" $file "*) ;;
      *) unexpected+=" $file" ;;
    esac
  done
  if [ -n "$unexpected" ]; then
    echo "error: vendor/$name differs from $version beyond the documented files:$unexpected" >&2
    echo "       document the change in vendor/README.md and list it in vendor/check.sh" >&2
    status=1
  else
    echo "ok: vendor/$name is $version plus:${allowed:+ $allowed}"
  fi

  # The sparse index lists every published version, one JSON line each.
  prefix=$(printf '%s' "$name" | cut -c1-2)/$(printf '%s' "$name" | cut -c3-4)
  latest=$(curl -fsSL "https://index.crates.io/$prefix/$name" |
    grep -o '"vers":"[^"]*"' | cut -d'"' -f4 |
    grep -v -- '-' | sort -V | tail -n1)
  if [ "$latest" != "$version" ]; then
    echo "::warning::$name $latest is out (vendored base is $version): check whether it carries vendor/README.md's fixes and retire vendor/$name"
  fi
done

exit $status
