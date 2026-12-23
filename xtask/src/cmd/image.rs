// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! `xtask image` builds the release firmware for a board and writes the files
//! a user flashes: `ssh-stamp-<board>.elf`, plus a `.bin` for `espflash` or a
//! `.uf2` for the RP2350's USB bootloader. The BL616 gets a `.bin` holding a
//! slot's contents, which is also what an OTA update carries, and a
//! `-bootloader.bin` for flash offset 0.

use crate::board::{self, Board, Family};
use crate::cmd::cargo;
use crate::uf2;
use crate::util::shell;
use anyhow::{Context, Result};
use bflb_isp::image;
use clap::Args as ClapArgs;
use std::fs;
use std::path::{Path, PathBuf, absolute};
use xshell::{Shell, cmd};

#[derive(ClapArgs)]
pub struct Args {
    /// Board to build the image for.
    #[arg(long, value_parser = board::name_parser())]
    board: &'static Board,
    /// The directory to write the files to, created if missing.
    #[arg(short = 'o', long, default_value = "release-assets")]
    output: PathBuf,
}

pub fn run(args: &Args) -> Result<()> {
    let board = args.board;
    // Resolved before `shell()` moves to the workspace root.
    let output = absolute(&args.output)?;
    let sh = shell()?;

    // The same build as `cargo xtask <board> build`, bootloader included.
    cargo::run(&[board.name, "build", "--profile", board::PROFILE].map(String::from))?;
    let elf = board.elf_path(board::PROFILE);

    fs::create_dir_all(&output).with_context(|| format!("creating {}", output.display()))?;
    let file = |suffix: &str| output.join(format!("ssh-stamp-{}{suffix}", board.name));

    match board.family {
        Family::Esp => espflash_image(&sh, board, &elf, &file(".bin"))?,
        Family::Rp2350 => write(&file(".uf2"), &uf2::from_elf(&read(&elf)?)?)?,
        Family::Bouffalo { .. } => {
            let bootloader = board
                .bootloader_elf_path(board::PROFILE)
                .context("a Bouffalo board without a bootloader")?;
            write(&file(".bin"), &image::flatten_elf(&read(&elf)?)?)?;
            write(
                &file("-bootloader.bin"),
                &image::pack_elf(&read(&bootloader)?)?,
            )?;
        }
    }
    fs::copy(&elf, file(".elf")).with_context(|| format!("copying {}", elf.display()))?;

    eprintln!(
        "=== wrote {} images to {} ===",
        board.name,
        output.display()
    );
    Ok(())
}

fn read(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).with_context(|| format!("reading {}", path.display()))
}

fn write(path: &Path, data: &[u8]) -> Result<()> {
    fs::write(path, data).with_context(|| format!("writing {}", path.display()))
}

/// Converts `elf` with `espflash save-image`.
fn espflash_image(sh: &Shell, board: &Board, elf: &Path, image: &Path) -> Result<()> {
    let soc = board.soc;
    let partitions = board.partition_args();

    cmd!(
        sh,
        "espflash save-image --chip {soc} {partitions...} {elf} {image}"
    )
    .run()
    .context("espflash save-image failed")
}
