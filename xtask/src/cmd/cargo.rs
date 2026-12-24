// SPDX-FileCopyrightText: 2026 Marko Malenic <mmalenic1@gmail.com>
// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! This is the forwarding cargo command wrapper. Any cargo command can be forwarded
//! from the xtask in order to target a specific board or chip:
//! `cargo xtask <target> <cargo command> [args...]`.
//!
//! `test` has a specific behaviour, it selects the `ssh-stamp-esp32-hil` crate
//! and runs the embedded tests on hardware using probe-rs.
//!
//! Bouffalo boards build in their own workspace, with ssh-stamp's bootloader
//! next to the firmware. Their `run` builds both, then flashes them through
//! the boot ROM's ISP and prints the USB log, as there is no cargo runner for
//! it; `BFLB_PORT` picks the ISP port if there are several.
//!
//! Baochip boards build in their own workspace, and `run` hands the
//! firmware to `baoflash`, then prints the USB log.

use crate::board::{Family, Target};
use crate::util::shell;
use crate::{bao, bflb};
use anyhow::{Context, Result, bail};
use std::path::PathBuf;
use xshell::cmd;

/// Runs `argv` as `[target, cargo command, args...]`.
pub fn run(argv: &[String]) -> Result<()> {
    let name = argv.first().context("missing a target name")?;
    let Some(target) = Target::find(name) else {
        bail!("`{name}` is not a known xtask command, see `cargo xtask --help`");
    };

    let Some(action) = argv.get(1) else {
        bail!("expected a cargo command after `{name}`");
    };
    if action == "run" && matches!(target, Target::Chip(_)) {
        bail!("`{name}` is a library only chip, `run` needs a board, see `cargo xtask list`");
    }

    let bouffalo = matches!(target.family(), Family::Bouffalo { .. });
    let baochip = matches!(target.family(), Family::Baochip { .. });
    if (bouffalo || baochip) && action == "test" {
        bail!("`{name}` has no hardware-in-the-loop tests yet");
    }
    // Bouffalo boards have no cargo runner: build, then flash from here.
    let flash = bouffalo && action == "run";
    let action = if flash { "build" } else { action.as_str() };

    let sh = shell()?;
    let _dir = sh.push_dir(target.family().workspace_dir());
    let toolchain = target.toolchain().cargo_arg();

    let hil = action == "test";
    let selection = if hil {
        target.hil_selection_args()
    } else {
        target.selection_args()
    };
    let trailing = &argv[2..];

    eprintln!("=== {action} {} ===", target.name());

    let mut command = cmd!(
        sh,
        "cargo {toolchain...} {action} {selection...} {trailing...}"
    )
    .env("CARGO_TARGET_DIR", target.target_dir());

    if hil {
        command = command.env(target.runner_env(), target.hil_runner());
    }

    let bao_run = baochip && action == "run";
    if bao_run {
        command = command.env(target.runner_env(), bao::runner()?);
    }

    command
        .run()
        .with_context(|| format!("cargo {action} for {} failed", target.name()))?;

    // The firmware only boots behind the bootloader, so it goes along.
    if let (Some((package, feature)), Target::Board(board)) = (target.family().bootloader(), target)
        && matches!(action, "build" | "check" | "clippy")
    {
        let triple = board.target;
        let forwarded = bootloader_args(trailing);
        eprintln!("=== {action} {package} ===");
        cmd!(
            sh,
            "cargo {toolchain...} {action} --target {triple} -p {package} --features {feature} {forwarded...}"
        )
        .env("CARGO_TARGET_DIR", target.target_dir())
        .run()
        .with_context(|| format!("cargo {action} for {package} failed"))?;
    }

    if let (true, Target::Board(board)) = (flash, target)
        && let Family::Bouffalo { otadata, slot, .. } = board.family
    {
        let profile = profile(trailing);
        let bootloader = board
            .bootloader_elf_path(profile)
            .context("a Bouffalo board without a bootloader")?;
        let port = std::env::var_os("BFLB_PORT").map(PathBuf::from);
        bflb::flash_board(
            &board.elf_path(profile),
            &bootloader,
            otadata,
            slot,
            port.as_deref(),
        )?;
        bflb::monitor()?;
    }
    if bao_run {
        bflb::monitor()?;
    }
    Ok(())
}

/// The part of the firmware's command line that applies to the bootloader:
/// the profile, and whatever follows `--` (`-D warnings` for clippy). Its
/// features and package selections are the firmware's own.
fn bootloader_args(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--release" | "-r" => out.push(arg.clone()),
            "--profile" => {
                out.push(arg.clone());
                out.extend(args.next().cloned());
            }
            "--" => {
                out.push(arg.clone());
                out.extend(args.by_ref().cloned());
            }
            _ if arg.starts_with("--profile=") => out.push(arg.clone()),
            _ => {}
        }
    }
    out
}

/// The cargo profile a command line builds with.
fn profile(args: &[String]) -> &str {
    let mut profile = "dev";
    let mut args = args.iter().take_while(|arg| *arg != "--");
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--release" | "-r" => profile = "release",
            "--profile" => profile = args.next().map_or(profile, String::as_str),
            _ => {
                if let Some(name) = arg.strip_prefix("--profile=") {
                    profile = name;
                }
            }
        }
    }
    profile
}

#[cfg(test)]
mod tests {
    use super::{bootloader_args, profile};

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn profile_follows_the_command_line() {
        assert_eq!(profile(&args("")), "dev");
        assert_eq!(profile(&args("--release --features ipv6")), "release");
        assert_eq!(profile(&args("--profile bench")), "bench");
        assert_eq!(profile(&args("--profile=bench")), "bench");
        assert_eq!(profile(&args("-- --release")), "dev");
    }

    #[test]
    fn bootloader_gets_the_profile_and_lint_flags_only() {
        assert_eq!(
            bootloader_args(&args("--release --features sftp-ota,ipv6 -- -D warnings")),
            args("--release -- -D warnings")
        );
        assert_eq!(
            bootloader_args(&args("--profile bench -p x")),
            args("--profile bench")
        );
    }
}
