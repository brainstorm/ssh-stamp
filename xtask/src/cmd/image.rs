// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! `xtask image` builds the release firmware for a board and writes the files
//! a user flashes: `ssh-stamp-<board>.elf`, plus a `.bin` for `espflash` or a
//! `.uf2` for the RP2350's USB bootloader.

use crate::board::{self, Board, ImageFormat};
use crate::uf2;
use crate::util::shell;
use anyhow::{Context, Result};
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

    board.build(&sh, board::PROFILE, &board.features(&[]), &[])?;
    let elf = sh.current_dir().join(board.elf_path(board::PROFILE));

    fs::create_dir_all(&output).with_context(|| format!("creating {}", output.display()))?;
    let file = |extension: &str| output.join(format!("ssh-stamp-{}.{extension}", board.name));

    let image = match board.platform.image {
        ImageFormat::EspIdf => {
            let image = file("bin");
            espflash_image(&sh, board, &elf, &image)?;
            image
        }
        ImageFormat::Uf2 => {
            let image = file("uf2");
            let data = fs::read(&elf).with_context(|| format!("reading {}", elf.display()))?;
            fs::write(&image, uf2::from_elf(&data)?)
                .with_context(|| format!("writing {}", image.display()))?;
            image
        }
    };
    fs::copy(&elf, file("elf")).with_context(|| format!("copying {}", elf.display()))?;

    eprintln!("=== wrote {} ===", image.display());
    Ok(())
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
