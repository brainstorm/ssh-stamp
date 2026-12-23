// SPDX-FileCopyrightText: 2026 Marko Malenic <mmalenic1@gmail.com>
// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The build level information on boards for ssh-stamp.

use crate::results::CrateSize;
use crate::util::workspace_root;
use anyhow::{Context, Result};
use clap::builder::{PossibleValuesParser, TypedValueParser};
use ssh_stamp::config::UartPins;
use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::path::PathBuf;
use xshell::{Shell, cmd};

/// The toolchain that builds a target.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Toolchain {
    /// The toolchain that `rust-toolchain.toml` uses.
    Workspace,
    /// The Xtensa toolchain that espup installs.
    Esp,
}

impl Toolchain {
    /// The cargo argument that selects the toolchain, if it needs one.
    pub fn cargo_arg(self) -> Option<&'static str> {
        match self {
            Toolchain::Workspace => None,
            Toolchain::Esp => Some("+esp"),
        }
    }
}

impl fmt::Display for Toolchain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.cargo_arg().unwrap_or("rust-toolchain.toml"))
    }
}

/// The chip family a board's firmware is built and flashed for.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Family {
    /// Espressif chips: built in the root workspace, flashed with espflash.
    Esp,
    /// Bouffalo chips: built in their own workspace, whose HAL's `riscv-rt`
    /// clashes with `esp-riscv-rt`, and flashed through the boot ROM's ISP.
    /// The firmware runs from an A/B slot behind ssh-stamp's own bootloader.
    Bouffalo {
        /// The flash range ssh-stamp keeps its config in.
        config: (u32, u32),
        /// The flash range of the bootloader's update records.
        otadata: (u32, u32),
        /// Where the slot a USB flash writes starts.
        slot: u32,
    },
    /// The Raspberry Pi RP2350: built in the root workspace, flashed over a
    /// debug probe or by dropping a UF2 onto its USB bootloader's drive.
    Rp2350,
}

impl Family {
    /// The cargo workspace, relative to the root one.
    pub fn workspace(self) -> &'static str {
        match self {
            Family::Esp | Family::Rp2350 => ".",
            Family::Bouffalo { .. } => "boards/ssh-stamp-bl",
        }
    }

    /// The firmware package, which is also its binary.
    pub fn package(self) -> &'static str {
        match self {
            Family::Esp => "ssh-stamp-esp32",
            Family::Bouffalo { .. } => "ssh-stamp-bl616",
            Family::Rp2350 => "ssh-stamp-rp2350",
        }
    }

    /// The directory of the board definition TOMLs, relative to the root
    /// workspace.
    pub fn boards_dir(self) -> &'static str {
        match self {
            Family::Esp => "boards/ssh-stamp-esp/ssh-stamp-esp32-boards/boards",
            Family::Bouffalo { .. } => "boards/ssh-stamp-bl/ssh-stamp-bl616-boards/boards",
            Family::Rp2350 => "ssh-stamp-rp2350-boards/boards",
        }
    }

    /// The package with the on-hardware tests, for families that have them.
    pub fn hil_package(self) -> Option<&'static str> {
        match self {
            Family::Esp => Some("ssh-stamp-esp32-hil"),
            Family::Bouffalo { .. } | Family::Rp2350 => None,
        }
    }

    /// The bootloader package, also its binary, and the feature that builds
    /// it, for families that ship their own.
    pub fn bootloader(self) -> Option<(&'static str, &'static str)> {
        match self {
            Family::Esp | Family::Rp2350 => None,
            Family::Bouffalo { .. } => Some(("ssh-stamp-bl616-boot", "bootloader")),
        }
    }

    /// The directory cargo runs in for this family.
    pub fn workspace_dir(self) -> PathBuf {
        workspace_root().join(self.workspace())
    }
}

/// A board the firmware can be built and flashed for.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Board {
    /// The board name.
    pub name: &'static str,
    /// The chip family, which picks the workspace and flasher.
    pub family: Family,
    /// The feature that selects the board's pins.
    pub feature: &'static str,
    /// The `SoC` for this board.
    pub soc: &'static str,
    /// The rust target.
    pub target: &'static str,
    /// The toolchain that builds this target.
    pub toolchain: Toolchain,
    /// For xtensa, adds `-Z build-std=core,alloc`.
    pub build_std: bool,
    /// The inclusive start and exclusive end address windows for the internal RAM.
    pub ram: &'static [(u64, u64)],
    /// The partition table to build for.
    pub partitions: Option<&'static str>,
    /// The maximum flash in KiB before a failure.
    pub max_flash_kib: Option<u64>,
    /// The maximum RAM in KiB before a failure.
    pub max_ram_kib: Option<u64>,
}

/// A bare chip with no board definition yet: the firmware binary would hit
/// the "No board feature selected" guard, so only the library is built.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Chip {
    /// The chip name, which is also the cargo feature that selects it.
    pub name: &'static str,
    /// The chip family, which picks the workspace.
    pub family: Family,
    /// The rust target.
    pub target: &'static str,
    /// The toolchain that builds this target.
    pub toolchain: Toolchain,
    /// For xtensa, adds `-Z build-std=core,alloc`.
    pub build_std: bool,
}

/// The partition table to flash the firmware with.
const PARTITIONS: &str = "boards/ssh-stamp-esp/ssh-stamp-esp32/partitions.csv";

/// The cargo profile to build the firmware with.
pub const PROFILE: &str = "release";

/// The RAM regions that the esp32c5 declares. These values should be updated if esp-hal ever
/// updates the regions.
///
/// Sourced from: <https://github.com/esp-rs/esp-hal/blob/esp-hal-v1.1.1/esp-hal/ld/esp32c5/memory.x>
const ESP32C5_RAM: &[(u64, u64)] = &[(0x4080_0000, 0x4085_E5A0), (0x5000_0000, 0x5000_4000)];

/// The RAM regions that the esp32c6 declares. These values should be updated if esp-hal ever
/// updates the regions.
///
/// Sourced from: <https://github.com/esp-rs/esp-hal/blob/esp-hal-v1.1.1/esp-hal/ld/esp32c6/memory.x>
const ESP32C6_RAM: &[(u64, u64)] = &[(0x4080_0000, 0x4087_E610), (0x5000_0000, 0x5000_4000)];

/// The RAM regions that the esp32c61 declares. These values should be updated if esp-hal ever
/// updates the regions.
///
/// Sourced from: <https://github.com/esp-rs/esp-hal/blob/esp-hal-v1.1.1/esp-hal/ld/esp32c61/memory.x>
const ESP32C61_RAM: &[(u64, u64)] = &[(0x4080_0000, 0x4084_EA70)];

/// The RAM regions that the esp32s2 declares. These values should be updated if esp-hal ever
/// updates the regions.
///
/// Sourced from: <https://github.com/esp-rs/esp-hal/blob/esp-hal-v1.1.1/esp-hal/ld/esp32s2/memory.x>
const ESP32S2_RAM: &[(u64, u64)] = &[
    (0x3FF9_E000, 0x3FFA_0000),
    (0x3FFB_0000, 0x4000_0000),
    (0x4002_0000, 0x4004_E000),
    (0x4007_0000, 0x4007_2000),
    (0x5000_0000, 0x5000_2000),
];

/// The RAM regions that the esp32s3 declares. These values should be updated if esp-hal ever
/// updates the regions.
///
/// Sourced from: <https://github.com/esp-rs/esp-hal/blob/esp-hal-v1.1.1/esp-hal/ld/esp32s3/memory.x>
const ESP32S3_RAM: &[(u64, u64)] = &[
    (0x3FC8_8000, 0x3FCE_D710),
    (0x4037_0000, 0x403C_2000),
    (0x5000_0000, 0x5000_2000),
    (0x600F_E000, 0x6010_0000),
];

/// The RAM regions of the RP2350: the striped banks, then the two direct ones.
/// Must match `ssh-stamp-rp2350/memory.x`.
const RP2350_RAM: &[(u64, u64)] = &[(0x2000_0000, 0x2008_0000), (0x2008_0000, 0x2008_2000)];
/// The BL616's OCRAM and WRAM.
///
/// Sourced from bl-hal's memory map and the BL616 reference manual.
const BL616_RAM: &[(u64, u64)] = &[(0x62FC_0000, 0x6301_0000), (0x6301_0000, 0x6303_8000)];

/// Every board supported by the xtask.
pub const BOARDS: &[Board] = &[
    Board {
        name: "esp32c5-devkitc",
        family: Family::Esp,
        feature: "board-esp32c5-devkitc",
        soc: "esp32c5",
        target: "riscv32imac-unknown-none-elf",
        toolchain: Toolchain::Workspace,
        build_std: false,
        ram: ESP32C5_RAM,
        partitions: Some(PARTITIONS),
        max_flash_kib: None,
        max_ram_kib: None,
    },
    Board {
        name: "esp32c6-devkitc",
        family: Family::Esp,
        feature: "board-esp32c6-devkitc",
        soc: "esp32c6",
        target: "riscv32imac-unknown-none-elf",
        toolchain: Toolchain::Workspace,
        build_std: false,
        ram: ESP32C6_RAM,
        partitions: Some(PARTITIONS),
        max_flash_kib: Some(1152),
        max_ram_kib: Some(240),
    },
    Board {
        name: "esp32c61-devkitc",
        family: Family::Esp,
        feature: "board-esp32c61-devkitc",
        soc: "esp32c61",
        target: "riscv32imac-unknown-none-elf",
        toolchain: Toolchain::Workspace,
        build_std: false,
        ram: ESP32C61_RAM,
        partitions: Some(PARTITIONS),
        max_flash_kib: None,
        max_ram_kib: None,
    },
    Board {
        name: "esp32-s2-saola",
        family: Family::Esp,
        feature: "board-esp32-s2-saola",
        soc: "esp32s2",
        target: "xtensa-esp32s2-none-elf",
        toolchain: Toolchain::Esp,
        build_std: true,
        ram: ESP32S2_RAM,
        partitions: Some(PARTITIONS),
        max_flash_kib: None,
        max_ram_kib: None,
    },
    Board {
        name: "waveshare-esp32-s3-touch-lcd-43",
        family: Family::Esp,
        feature: "board-waveshare-esp32-s3-touch-lcd-43",
        soc: "esp32s3",
        target: "xtensa-esp32s3-none-elf",
        toolchain: Toolchain::Esp,
        build_std: true,
        ram: ESP32S3_RAM,
        partitions: Some(PARTITIONS),
        max_flash_kib: None,
        max_ram_kib: None,
    },
    Board {
        name: "w6300-evb-pico2",
        family: Family::Rp2350,
        feature: "board-w6300-evb-pico2",
        soc: "rp2350",
        target: "thumbv8m.main-none-eabihf",
        toolchain: Toolchain::Workspace,
        build_std: false,
        ram: RP2350_RAM,
        partitions: None,
        max_flash_kib: None,
        max_ram_kib: None,
    },
    Board {
        name: "sipeed-m0s-dock",
        // See the BL616 `flash.rs` and `ssh-stamp-bl616-boot`.
        family: Family::Bouffalo {
            config: (0x3F_F000, 0x40_0000),
            otadata: (0xE000, 0x1_0000),
            slot: 0x1_0000,
        },
        feature: "board-sipeed-m0s-dock",
        soc: "bl616",
        target: "riscv32imac-unknown-none-elf",
        toolchain: Toolchain::Workspace,
        build_std: false,
        ram: BL616_RAM,
        partitions: None,
        max_flash_kib: None,
        max_ram_kib: None,
    },
];

/// Every chip supported by the xtask. Chips targeted by a board are
/// still listed so the library remains buildable for custom boards or
/// future entries.
pub const CHIPS: &[Chip] = &[
    Chip {
        name: "esp32",
        family: Family::Esp,
        target: "xtensa-esp32-none-elf",
        toolchain: Toolchain::Esp,
        build_std: true,
    },
    Chip {
        name: "esp32c2",
        family: Family::Esp,
        target: "riscv32imc-unknown-none-elf",
        toolchain: Toolchain::Workspace,
        build_std: false,
    },
    Chip {
        name: "esp32c3",
        family: Family::Esp,
        target: "riscv32imc-unknown-none-elf",
        toolchain: Toolchain::Workspace,
        build_std: false,
    },
    Chip {
        name: "esp32c5",
        family: Family::Esp,
        target: "riscv32imac-unknown-none-elf",
        toolchain: Toolchain::Workspace,
        build_std: false,
    },
    Chip {
        name: "esp32c6",
        family: Family::Esp,
        target: "riscv32imac-unknown-none-elf",
        toolchain: Toolchain::Workspace,
        build_std: false,
    },
    Chip {
        name: "esp32c61",
        family: Family::Esp,
        target: "riscv32imac-unknown-none-elf",
        toolchain: Toolchain::Workspace,
        build_std: false,
    },
    Chip {
        name: "esp32s2",
        family: Family::Esp,
        target: "xtensa-esp32s2-none-elf",
        toolchain: Toolchain::Esp,
        build_std: true,
    },
    Chip {
        name: "esp32s3",
        family: Family::Esp,
        target: "xtensa-esp32s3-none-elf",
        toolchain: Toolchain::Esp,
        build_std: true,
    },
    Chip {
        name: "rp2350",
        family: Family::Rp2350,
        target: "thumbv8m.main-none-eabihf",
        toolchain: Toolchain::Workspace,
        build_std: false,
    },
];

/// A struct representing the `cargo bloat` result.
#[derive(serde::Deserialize)]
pub struct Bloat {
    crates: Vec<CrateSize>,
}

impl Bloat {
    /// Parses a `cargo bloat --crates --message-format json` command.
    pub fn parse_bloat(json: &str) -> Result<Self> {
        serde_json::from_str(json).context("cargo bloat JSON")
    }

    /// Get the inner crate sizes.
    pub fn into_inner(self) -> Vec<CrateSize> {
        self.crates
    }
}

/// The parts of `cargo metadata` that name the workspace members.
#[derive(serde::Deserialize)]
struct Metadata {
    packages: Vec<Package>,
}

#[derive(serde::Deserialize)]
struct Package {
    name: String,
}

/// The workspace members in `cargo metadata --no-deps` output that also appear
/// in `cargo tree --prefix none` output, whose lines start with a crate name.
fn linked_members(metadata: &str, tree: &str) -> Result<Vec<String>> {
    let metadata: Metadata = serde_json::from_str(metadata).context("cargo metadata JSON")?;
    let linked: HashSet<_> = tree
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .collect();

    Ok(metadata
        .packages
        .into_iter()
        .map(|package| package.name)
        .filter(|name| linked.contains(name.as_str()))
        .collect())
}

/// Looks up a board by name.
pub fn find(name: &str) -> Option<&'static Board> {
    BOARDS.iter().find(|b| b.name == name)
}

/// A clap value parser that resolves `--board` to the entry.
pub fn name_parser() -> impl TypedValueParser<Value = &'static Board> {
    PossibleValuesParser::new(BOARDS.iter().map(|b| b.name))
        .map(|name: String| find(&name).expect("only accepting args from here"))
}

/// What a target name resolves to: a board builds the firmware binary, a
/// bare chip builds the library only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Board(&'static Board),
    Chip(&'static Chip),
}

impl Target {
    /// Looks up a board or chip by name, boards first.
    pub fn find(name: &str) -> Option<Self> {
        find(name)
            .map(Target::Board)
            .or_else(|| CHIPS.iter().find(|c| c.name == name).map(Target::Chip))
    }

    /// The target name.
    pub fn name(&self) -> &'static str {
        match self {
            Target::Board(board) => board.name,
            Target::Chip(chip) => chip.name,
        }
    }

    /// The toolchain that builds this target.
    pub fn toolchain(&self) -> Toolchain {
        match self {
            Target::Board(board) => board.toolchain,
            Target::Chip(chip) => chip.toolchain,
        }
    }

    /// The chip family the target belongs to.
    pub fn family(&self) -> Family {
        match self {
            Target::Board(board) => board.family,
            Target::Chip(chip) => chip.family,
        }
    }

    /// The directory where cargo puts the artifacts.
    pub fn target_dir(&self) -> PathBuf {
        match self {
            Target::Board(board) => board.target_dir(),
            Target::Chip(chip) => chip.target_dir(),
        }
    }

    /// The cargo arguments that select the targe triple, package,
    /// artifact kind and base feature.
    pub fn selection_args(&self) -> Vec<String> {
        let mut arguments = vec![
            "--target".into(),
            self.triple().into(),
            "-p".into(),
            self.family().package().into(),
        ];

        if let Target::Chip(_) = self {
            arguments.push("--lib".into());
        }

        arguments.extend(self.feature_args());
        arguments
    }

    /// The cargo arguments that select the base feature, plus `build-std`
    /// where the target needs it.
    fn feature_args(&self) -> Vec<String> {
        let mut arguments = vec![
            "--no-default-features".into(),
            "--features".into(),
            self.feature().into(),
        ];

        if self.build_std() {
            arguments.push("-Z".into());
            arguments.push("build-std=core,alloc".into());
        }

        arguments
    }

    /// The cargo arguments that document the firmware and every workspace
    /// crate linked into it.
    ///
    /// The crates come from the dependency graph, so host tools and the
    /// crates of other platforms are left out without having to be listed.
    pub fn doc_selection_args(&self, sh: &Shell) -> Result<Vec<String>> {
        let toolchain = self.toolchain().cargo_arg();
        let triple = self.triple();
        let features = self.feature_args();
        let package = self.family().package();
        let format = "{p}";

        let metadata = cmd!(
            sh,
            "cargo {toolchain...} metadata --no-deps --format-version 1"
        )
        .quiet()
        .read()
        .context("cargo metadata failed")?;
        let tree = cmd!(
            sh,
            "cargo {toolchain...} tree --target {triple} -p {package} {features...} -e normal --prefix none --format {format}"
        )
        .quiet()
        .read()
        .context("cargo tree failed")?;

        let mut arguments = vec!["--target".into(), triple.into(), "--lib".into()];
        for package in linked_members(&metadata, &tree)? {
            arguments.push("-p".into());
            arguments.push(package);
        }
        arguments.extend(self.feature_args());
        Ok(arguments)
    }

    /// The rust target triple.
    fn triple(&self) -> &'static str {
        match self {
            Target::Board(board) => board.target,
            Target::Chip(chip) => chip.target,
        }
    }

    /// The feature selecting the target.
    fn feature(&self) -> &'static str {
        match self {
            Target::Board(board) => board.feature,
            Target::Chip(chip) => chip.name,
        }
    }

    /// Adds `-Z build-std=core,alloc`.
    fn build_std(&self) -> bool {
        match self {
            Target::Board(board) => board.build_std,
            Target::Chip(chip) => chip.build_std,
        }
    }

    /// The `SoC` the target runs on.
    pub fn soc(&self) -> &'static str {
        match self {
            Target::Board(board) => board.soc,
            Target::Chip(chip) => chip.name,
        }
    }

    /// The cargo arguments that select the HIL test crate for this target.
    ///
    /// `None` if the family has no such tests.
    pub fn hil_selection_args(&self) -> Option<Vec<String>> {
        let package = self.family().hil_package()?;
        let mut arguments = vec![
            "--target".into(),
            self.triple().into(),
            "-p".into(),
            package.into(),
            "--release".into(),
            "--no-default-features".into(),
            "--features".into(),
            self.feature().into(),
        ];

        if self.build_std() {
            arguments.push("-Z".into());
            arguments.push("build-std=core,alloc".into());
            // This is required because otherwise cargo would error due to a
            // clash with the workspace release profile setting `panic = "abort"`.
            arguments.push("-Z".into());
            arguments.push("panic-abort-tests".into());
        }

        Some(arguments)
    }

    /// The environment variable that overrides the cargo runner.
    pub fn runner_env(&self) -> String {
        format!(
            "CARGO_TARGET_{}_RUNNER",
            self.triple().to_uppercase().replace('-', "_")
        )
    }

    /// The probe-rs run that flashes and runs each HIL test.
    pub fn hil_runner(&self) -> String {
        format!("probe-rs run --preverify --chip {}", self.soc())
    }
}

impl Chip {
    /// The directory for artifacts.
    pub fn target_dir(&self) -> PathBuf {
        workspace_root()
            .join("target")
            .join("chips")
            .join(self.name)
    }
}

/// Resolves a `--board` / `--all` selection.
pub fn select(boards: &[&'static Board], all: bool) -> Vec<&'static Board> {
    if all {
        return BOARDS.iter().collect();
    }
    boards.to_vec()
}

impl Board {
    /// The features for a build formatted as a `String`.
    pub fn features(&self, extra: &[&str]) -> String {
        let mut features = vec![self.feature];

        for extra_feature in extra {
            if !features.contains(extra_feature) {
                features.push(extra_feature);
            }
        }

        features.join(",")
    }

    /// The target subdirectory cargo writes artifacts to.
    fn profile_dir(profile: &str) -> &str {
        if profile == "dev" { "debug" } else { profile }
    }

    /// The directory where cargo puts the artifacts, in the root workspace's
    /// target directory whichever workspace builds the board.
    pub fn target_dir(&self) -> PathBuf {
        workspace_root()
            .join("target")
            .join("boards")
            .join(self.name)
    }

    /// The path to the firmware ELF for a profile.
    pub fn elf_path(&self, profile: &str) -> PathBuf {
        self.binary_path(profile, self.family.package())
    }

    /// The path to the bootloader ELF for a profile, if the board has one.
    pub fn bootloader_elf_path(&self, profile: &str) -> Option<PathBuf> {
        let (package, _) = self.family.bootloader()?;
        Some(self.binary_path(profile, package))
    }

    fn binary_path(&self, profile: &str, binary: &str) -> PathBuf {
        self.target_dir()
            .join(self.target)
            .join(Self::profile_dir(profile))
            .join(binary)
    }

    /// The cargo arguments used by `build` and `bloat`.
    fn cargo_selection(&self, profile: &str, features: &str) -> Vec<String> {
        let mut arguments = vec![
            "--profile".into(),
            profile.into(),
            "--target".into(),
            self.target.into(),
            "--target-dir".into(),
            self.target_dir().display().to_string(),
            "-p".into(),
            self.family.package().into(),
            "--bin".into(),
            self.family.package().into(),
            "--no-default-features".into(),
            "--features".into(),
            features.into(),
        ];

        if self.build_std {
            arguments.push("-Z".into());
            arguments.push("build-std=core,alloc".into());
        }

        arguments
    }

    /// Builds the firmware for the board.
    pub fn build(
        &self,
        sh: &Shell,
        profile: &str,
        features: &str,
        env: &[(String, String)],
    ) -> Result<()> {
        let toolchain = self.toolchain.cargo_arg();
        let selection = self.cargo_selection(profile, features);
        let _dir = sh.push_dir(self.family.workspace_dir());

        eprintln!(
            "=== building {} (profile: {profile}, features: {features}) ===",
            self.name
        );

        let mut command = cmd!(sh, "cargo {toolchain...} build {selection...}");
        for (key, value) in env {
            command = command.env(key, value);
        }

        command
            .run()
            .with_context(|| format!("cargo build for {} failed", self.name))?;

        Ok(())
    }

    /// Run `cargo bloat --crates` for the board.
    pub fn bloat(
        &self,
        sh: &Shell,
        profile: &str,
        features: &str,
        top: u32,
    ) -> Option<Vec<CrateSize>> {
        let toolchain = self.toolchain.cargo_arg();
        let selection = self.cargo_selection(profile, features);
        let top = top.to_string();
        let _dir = sh.push_dir(self.family.workspace_dir());

        let output = cmd!(
            sh,
            "cargo {toolchain...} bloat {selection...} --crates --message-format json -n {top}"
        )
        .read();

        match output {
            Ok(json) => match Bloat::parse_bloat(&json) {
                Ok(crates) => Some(crates.into_inner()),
                Err(e) => {
                    eprintln!(
                        "warning: could not parse `cargo bloat` for {}: {e}",
                        self.name
                    );
                    None
                }
            },
            Err(e) => {
                eprintln!("warning: `cargo bloat` failed for {}: {e}", self.name);
                None
            }
        }
    }

    /// The `espflash` arguments that select the partition table, if any.
    pub fn partition_args(&self) -> Vec<String> {
        self.partitions
            .map_or_default(|table| vec!["--partition-table".into(), table.into()])
    }

    /// The UART pins from the board's TOML definition.
    pub fn uart_pins(&self) -> Result<UartPins> {
        Ok(BoardToml::from_workspace(self)?.uarts_pins())
    }
}

/// The parts of a board definition TOML.
#[derive(serde::Deserialize)]
pub struct BoardToml {
    pins: BoardPins,
}

impl BoardToml {
    /// Parse the board toml from a string.
    pub fn parse_from_str(toml: &str) -> Result<BoardToml> {
        toml::from_str(toml).with_context(|| "could not parse".to_string())
    }

    /// Create the board configuration from the workspace definition.
    pub fn from_workspace(board: &Board) -> Result<BoardToml> {
        let path = workspace_root()
            .join(board.family.boards_dir())
            .join(format!("{}.toml", board.name));
        let definition = fs::read_to_string(&path)
            .with_context(|| format!("could not read {}", path.display()))?;

        Self::parse_from_str(&definition)
    }

    /// Get the UART pins for this board toml.
    pub fn uarts_pins(&self) -> UartPins {
        UartPins {
            rx: self.pins.uart_rx,
            tx: self.pins.uart_tx,
        }
    }
}

/// The pin section of a board definition TOML.
#[derive(serde::Deserialize)]
pub struct BoardPins {
    uart_rx: u8,
    uart_tx: u8,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_crates_json() {
        let json = serde_json::json!({
            "file-size": 123,
            "text-section-size": 90,
            "crates": [
                { "name": "ml_kem", "size": 40 },
                { "name": "std", "size": 20 },
            ],
        });
        let crates = Bloat::parse_bloat(&json.to_string()).unwrap().into_inner();
        assert_eq!(crates.len(), 2);
        assert_eq!(crates[0].name, "ml_kem");
        assert_eq!(crates[0].size_bytes, 40);
    }

    #[test]
    fn elf_path_profile_dir() {
        let board = find("esp32c6-devkitc").unwrap();
        assert!(board.elf_path("release").ends_with(
            "target/boards/esp32c6-devkitc/riscv32imac-unknown-none-elf/release/ssh-stamp-esp32"
        ));
        assert_ne!(
            board.elf_path("release"),
            find("esp32c5-devkitc").unwrap().elf_path("release")
        );
        assert!(board.elf_path("dev").to_string_lossy().contains("debug"));
    }

    #[test]
    fn ram_windows_are_sorted() {
        for board in BOARDS {
            for &(low, high) in board.ram {
                assert!(low < high);
            }
            for pair in board.ram.windows(2) {
                assert!(pair[0].1 <= pair[1].0);
            }
        }
    }

    #[test]
    fn features_build_set() {
        let board = find("esp32c6-devkitc").unwrap();
        assert_eq!(board.features(&[]), "board-esp32c6-devkitc");
        assert_eq!(
            board.features(&["mem-probe"]),
            "board-esp32c6-devkitc,mem-probe"
        );
        assert_eq!(
            board.features(&["board-esp32c6-devkitc"]),
            "board-esp32c6-devkitc"
        );
    }

    #[test]
    fn uart_pins_from_the_board_toml() {
        let board = find("esp32c6-devkitc").unwrap();
        assert_eq!(board.uart_pins().unwrap(), UartPins { rx: 10, tx: 11 });

        for board in BOARDS {
            assert!(board.uart_pins().is_ok(), "{}", board.name);
        }
    }

    #[test]
    fn families_select_their_own_packages() {
        let rp2350 = Target::find("w6300-evb-pico2").unwrap();
        assert!(
            rp2350
                .selection_args()
                .iter()
                .any(|arg| arg == "ssh-stamp-rp2350")
        );
        assert!(rp2350.hil_selection_args().is_none());

        let esp32 = Target::find("esp32c6").unwrap();
        assert!(
            esp32
                .hil_selection_args()
                .unwrap()
                .iter()
                .any(|arg| arg == "ssh-stamp-esp32-hil")
        );
    }

    #[test]
    fn selection_args() {
        let board = Target::find("esp32c6-devkitc").unwrap();
        assert_eq!(
            board.selection_args(),
            [
                "--target",
                "riscv32imac-unknown-none-elf",
                "-p",
                "ssh-stamp-esp32",
                "--no-default-features",
                "--features",
                "board-esp32c6-devkitc",
            ]
        );

        let chip = Target::find("esp32s3").unwrap();
        let args = chip.selection_args();
        assert!(args.iter().any(|arg| arg == "--lib"));
        assert!(args.ends_with(&["-Z".into(), "build-std=core,alloc".into()]));
        assert_eq!(Target::find("esp32c3"), Some(Target::Chip(&CHIPS[2])));
    }

    #[test]
    fn linked_members_skip_unlinked_and_external_crates() {
        let metadata = serde_json::json!({
            "packages": [
                { "name": "xtask" },
                { "name": "ssh-stamp" },
                { "name": "ssh-stamp-hal" },
            ],
        });
        let tree = "ssh-stamp v1.0.4 (/src)\nheapless v0.9.1\n\
                    ssh-stamp-hal v1.0.4 (/src/hal)\nssh-stamp-hal v1.0.4 (/src/hal) (*)";
        assert_eq!(
            linked_members(&metadata.to_string(), tree).unwrap(),
            ["ssh-stamp", "ssh-stamp-hal"]
        );
    }

    /// Without its table an ESP32 board has no `app_config` partition, and the
    /// firmware refuses to boot.
    #[test]
    fn esp_boards_flash_their_partition_table() {
        let config = fs::read_to_string(workspace_root().join(".cargo/config.toml")).unwrap();
        let config: toml::Table = toml::from_str(&config).unwrap();

        for board in BOARDS.iter().filter(|b| b.family == Family::Esp) {
            let table = board.partitions.expect(board.name);
            let runner = config["target"][board.target]["runner"].as_str().unwrap();
            assert!(
                runner.contains(&format!("--partition-table {table}")),
                "{}: {runner}",
                board.name
            );
        }
    }

    #[test]
    fn bouffalo_boards_build_in_their_workspace() {
        let board = find("sipeed-m0s-dock").unwrap();
        assert!(
            board
                .family
                .workspace_dir()
                .ends_with("boards/ssh-stamp-bl")
        );
        assert!(board.elf_path("release").ends_with(
            "target/boards/sipeed-m0s-dock/riscv32imac-unknown-none-elf/release/ssh-stamp-bl616"
        ));
        let args = Target::Board(board).selection_args();
        assert_eq!(args[3], "ssh-stamp-bl616");
        assert!(board.target_dir().is_absolute());
    }

    #[test]
    fn select_all() {
        let all = select(&[], true).into_iter().cloned().collect::<Vec<_>>();
        assert_eq!(all, BOARDS.to_vec());
    }
}
