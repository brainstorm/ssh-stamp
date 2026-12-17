// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The BL616 boot ROM's ISP protocol.
//!
//! Holding BOOT while the chip comes out of reset starts the boot ROM's ISP
//! mode, which shows up as a USB serial port (`349b:6160`, "Bouffalo CDC
//! DEMO"). The BL616 ROM programs flash itself, so no loader is uploaded
//! first.
//!
//! A command is `[id, checksum, len_lo, len_hi, data...]`, the checksum being
//! the low byte of the sum of the length and data bytes. The ROM answers `OK`,
//! `PD` while a long operation is still running, or `FL` and a 16-bit error
//! code. Commands that return data follow `OK` with a 16-bit length and the
//! data.
//!
//! The command set and sequencing follow Bouffalo's `bflb-iot-tool`
//! (MIT-licensed), which documents the protocol.

use std::io::{self, Read, Write};
use std::thread::sleep;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

/// Commands the boot ROM accepts.
mod cmd {
    pub const GET_BOOT_INFO: u8 = 0x10;
    pub const RESET: u8 = 0x21;
    pub const SET_TIMEOUT: u8 = 0x23;
    pub const FLASH_ERASE: u8 = 0x30;
    pub const FLASH_WRITE: u8 = 0x31;
    pub const FLASH_READ_JEDEC_ID: u8 = 0x36;
    pub const FLASH_WRITE_CHECK: u8 = 0x3A;
    pub const FLASH_SET_PARA: u8 = 0x3B;
    pub const FLASH_READ_SHA: u8 = 0x3D;
    pub const MEMORY_WRITE: u8 = 0x50;
}

/// Payload bytes per write command, as the vendor tool sends them.
const WRITE_CHUNK: u32 = 2048;
/// How long the ROM may take to answer an ordinary command.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(2);
/// Upper bound for one erase, chip erase included.
const ERASE_TIMEOUT: Duration = Duration::from_secs(120);
/// Idle time after which the ROM leaves ISP mode, raised from its default.
const ISP_TIMEOUT_MS: u32 = 10_000;
/// The ROM variable holding the ISP timeout on A0 silicon, which has no
/// command for it: the timeout in the upper half, flags in the lower.
const A0_TIMEOUT_REG: u32 = 0x6102_DF04;
const A0_TIMEOUT_FLAGS: u32 = 0x1200;

/// The flash interface setting for [`cmd::FLASH_SET_PARA`]: the pin map in
/// the low byte, then clock divider 0x41, single-line I/O and clock delay 1,
/// as the vendor tool configures the BL616.
const FLASH_SETTING: u32 = (1 << 24) | (1 << 16) | (0x41 << 8);

/// The vendor tool's default flash parameters for programming (quad I/O),
/// sent with the manufacturer ID patched in.
#[rustfmt::skip]
const FLASH_PARA: [u8; 84] = [
    0x04, 0x01, 0x00, 0x00, 0x66, 0x99, 0xFF, 0x03, 0x9F, 0x00, 0xB7, 0xE9, 0x04, 0xC8,
    0x00, 0x01, 0xC7, 0x20, 0x52, 0xD8, 0x06, 0x02, 0x32, 0x00, 0x0B, 0x01, 0x0B, 0x01,
    0x3B, 0x01, 0xBB, 0x00, 0x6B, 0x01, 0xEB, 0x02, 0xEB, 0x02, 0x02, 0x50, 0x00, 0x01,
    0x00, 0x01, 0x01, 0x00, 0x02, 0x01, 0x02, 0x01, 0xAB, 0x01, 0x05, 0x35, 0x00, 0x00,
    0x01, 0x01, 0x00, 0x00, 0x38, 0xFF, 0xA0, 0xFF, 0x77, 0x03, 0x02, 0x40, 0x77, 0x03,
    0x02, 0xF0, 0x2C, 0x01, 0xB0, 0x04, 0xB0, 0x04, 0x05, 0x00, 0xE8, 0x80, 0x14, 0x00,
];
const FLASH_PARA_MID: usize = 13;

/// What can go wrong talking to the boot ROM.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The serial port failed.
    #[error("serial port: {0}")]
    Io(#[from] io::Error),
    /// Nothing answered the handshake.
    #[error(
        "no answer from the boot ROM: is the board in ISP mode (hold BOOT while plugging it in)?"
    )]
    Handshake,
    /// The ROM rejected a command.
    #[error("the boot ROM rejected command {command:#04x} with error {code:#06x}")]
    Rejected { command: u8, code: u16 },
    /// The ROM answered something that is not part of the protocol.
    #[error("unexpected answer to command {command:#04x}: {answer:02x?}")]
    Protocol { command: u8, answer: Vec<u8> },
    /// A long operation did not finish in time.
    #[error("command {0:#04x} did not finish in time")]
    Timeout(u8),
    /// The bytes read back do not hash to what was written.
    #[error("verification failed at {addr:#x}: flash does not match the image")]
    Verify { addr: u32 },
    /// The image does not fit the flash.
    #[error("{len} bytes at {addr:#x} do not fit in {capacity} bytes of flash")]
    TooLarge {
        addr: u32,
        len: usize,
        capacity: u32,
    },
}

/// A byte stream to the boot ROM.
pub trait Port: Read + Write {
    /// Set how long a read waits for the first byte.
    ///
    /// # Errors
    ///
    /// When the port cannot change it.
    fn set_timeout(&mut self, timeout: Duration) -> io::Result<()>;
    /// Drop whatever has been received and not read yet.
    ///
    /// # Errors
    ///
    /// When the port cannot do it.
    fn discard_input(&mut self) -> io::Result<()>;
}

impl Port for serial2::SerialPort {
    fn set_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        self.set_read_timeout(timeout)
    }

    fn discard_input(&mut self) -> io::Result<()> {
        self.discard_input_buffer()
    }
}

/// The ROM's reply to a command.
#[derive(Debug, PartialEq, Eq)]
enum Ack {
    Ok,
    Pending,
}

/// What the boot ROM reports about the chip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootInfo {
    /// The boot ROM version; 1 on A0 silicon.
    pub rom_version: u8,
    /// The flash pin map strapped in efuse.
    pub flash_pins: u8,
    /// The chip's MAC address from efuse.
    pub mac: [u8; 6],
}

impl BootInfo {
    fn parse(raw: &[u8]) -> Option<Self> {
        if raw.len() < 18 {
            return None;
        }
        let sw_usage = u32::from_le_bytes(raw[8..12].try_into().ok()?);
        let mut mac: [u8; 6] = raw[12..18].try_into().ok()?;
        mac.reverse();
        Some(Self {
            rom_version: raw[0],
            #[allow(clippy::cast_possible_truncation)]
            flash_pins: ((sw_usage >> 14) & 0x3F) as u8,
            mac,
        })
    }
}

/// A connection to the boot ROM with the flash set up for programming.
pub struct Isp<P: Port> {
    port: P,
    info: BootInfo,
    jedec_id: u32,
}

impl<P: Port> Isp<P> {
    /// Handshake with the boot ROM, read the chip's boot info and set the
    /// flash up for programming.
    ///
    /// # Errors
    ///
    /// [`Error::Handshake`] when nothing in ISP mode answers, or any
    /// command error.
    pub fn connect(mut port: P) -> Result<Self, Error> {
        handshake(&mut port)?;
        let raw = query(&mut port, cmd::GET_BOOT_INFO, &[])?;
        let info = BootInfo::parse(&raw).ok_or(Error::Protocol {
            command: cmd::GET_BOOT_INFO,
            answer: raw,
        })?;
        // Raise the ROM's idle timeout so a slow host does not drop it out of
        // ISP mode between commands.
        if info.rom_version == 1 {
            let value = (ISP_TIMEOUT_MS << 16) | A0_TIMEOUT_FLAGS;
            let mut data = A0_TIMEOUT_REG.to_le_bytes().to_vec();
            data.extend_from_slice(&value.to_le_bytes());
            command(&mut port, cmd::MEMORY_WRITE, &data, COMMAND_TIMEOUT)?;
        } else {
            command(
                &mut port,
                cmd::SET_TIMEOUT,
                &ISP_TIMEOUT_MS.to_le_bytes(),
                COMMAND_TIMEOUT,
            )?;
        }
        let setting = FLASH_SETTING | u32::from(info.flash_pins);
        command(
            &mut port,
            cmd::FLASH_SET_PARA,
            &setting.to_le_bytes(),
            COMMAND_TIMEOUT,
        )?;
        let id = query(&mut port, cmd::FLASH_READ_JEDEC_ID, &[])?;
        let Some(id) = id.get(..3) else {
            return Err(Error::Protocol {
                command: cmd::FLASH_READ_JEDEC_ID,
                answer: id,
            });
        };
        let jedec_id = u32::from(id[0]) << 16 | u32::from(id[1]) << 8 | u32::from(id[2]);
        let mut para = FLASH_PARA;
        para[FLASH_PARA_MID] = id[0];
        let mut data = setting.to_le_bytes().to_vec();
        data.extend_from_slice(&para);
        command(&mut port, cmd::FLASH_SET_PARA, &data, COMMAND_TIMEOUT)?;
        Ok(Self {
            port,
            info,
            jedec_id,
        })
    }

    /// The chip's boot info.
    pub fn info(&self) -> &BootInfo {
        &self.info
    }

    /// The flash's JEDEC ID: manufacturer, memory type, capacity.
    pub fn jedec_id(&self) -> u32 {
        self.jedec_id
    }

    /// The flash size the JEDEC ID declares.
    pub fn capacity(&self) -> u32 {
        1 << (self.jedec_id & 0xFF).min(31)
    }

    /// Erase `start..end`, rounded out to whole sectors by the ROM.
    ///
    /// # Errors
    ///
    /// Any command error.
    pub fn erase(&mut self, start: u32, end: u32) -> Result<(), Error> {
        if end <= start {
            return Ok(());
        }
        let mut data = start.to_le_bytes().to_vec();
        data.extend_from_slice(&(end - 1).to_le_bytes());
        command(&mut self.port, cmd::FLASH_ERASE, &data, ERASE_TIMEOUT)
    }

    /// Erase what `image` covers at `addr`, write it, and check that flash
    /// hashes to it. `progress` gets the bytes written so far.
    ///
    /// # Errors
    ///
    /// [`Error::TooLarge`], [`Error::Verify`] or any command error.
    pub fn flash(
        &mut self,
        addr: u32,
        image: &[u8],
        mut progress: impl FnMut(usize),
    ) -> Result<(), Error> {
        let too_large = Error::TooLarge {
            addr,
            len: image.len(),
            capacity: self.capacity(),
        };
        let len = u32::try_from(image.len()).map_err(|_| Error::TooLarge {
            addr,
            len: image.len(),
            capacity: self.capacity(),
        })?;
        let end = addr.checked_add(len).ok_or(too_large)?;
        if end > self.capacity() {
            return Err(Error::TooLarge {
                addr,
                len: image.len(),
                capacity: self.capacity(),
            });
        }
        self.erase(addr, end)?;
        for offset in (0..len).step_by(WRITE_CHUNK as usize) {
            let chunk_end = (offset + WRITE_CHUNK).min(len);
            let mut data = (addr + offset).to_le_bytes().to_vec();
            data.extend_from_slice(&image[offset as usize..chunk_end as usize]);
            command(&mut self.port, cmd::FLASH_WRITE, &data, COMMAND_TIMEOUT)?;
            progress(chunk_end as usize);
        }
        command(&mut self.port, cmd::FLASH_WRITE_CHECK, &[], COMMAND_TIMEOUT)?;
        if self.sha256(addr, len)? != <[u8; 32]>::from(Sha256::digest(image)) {
            return Err(Error::Verify { addr });
        }
        Ok(())
    }

    /// The SHA-256 of `len` bytes of flash at `addr`, computed by the ROM.
    ///
    /// # Errors
    ///
    /// Any command error.
    pub fn sha256(&mut self, addr: u32, len: u32) -> Result<[u8; 32], Error> {
        let mut data = addr.to_le_bytes().to_vec();
        data.extend_from_slice(&len.to_le_bytes());
        let hash = query(&mut self.port, cmd::FLASH_READ_SHA, &data)?;
        hash.get(..32)
            .and_then(|h| h.try_into().ok())
            .ok_or(Error::Protocol {
                command: cmd::FLASH_READ_SHA,
                answer: hash,
            })
    }

    /// Reset the chip, which then boots from flash unless BOOT is held.
    ///
    /// # Errors
    ///
    /// When the command cannot be sent. The ROM may reset before it answers,
    /// so a missing answer is not an error.
    pub fn reset(mut self) -> Result<(), Error> {
        send(&mut self.port, cmd::RESET, &[])?;
        let _ = read_ack(&mut self.port, cmd::RESET);
        Ok(())
    }
}

/// Sync the ROM's receiver with a burst of `0x55` and wait for `OK`.
fn handshake(port: &mut impl Port) -> Result<(), Error> {
    for _ in 0..3 {
        port.set_timeout(Duration::from_millis(100))?;
        port.discard_input()?;
        // 6 ms of sync bytes at the vendor tool's 2 Mbaud.
        port.write_all(&[0x55; 1200])?;
        port.flush()?;
        let mut answer = Vec::new();
        let mut buf = [0u8; 64];
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            match port.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => answer.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::TimedOut => break,
                Err(e) => return Err(e.into()),
            }
            if answer.windows(2).any(|w| w == b"OK") {
                // The ROM may echo more `OK`s for the rest of the burst.
                sleep(Duration::from_millis(30));
                port.discard_input()?;
                port.set_timeout(COMMAND_TIMEOUT)?;
                return Ok(());
            }
        }
    }
    Err(Error::Handshake)
}

/// Frame and send one command.
fn send(port: &mut impl Port, id: u8, data: &[u8]) -> Result<(), Error> {
    port.write_all(&frame(id, data))?;
    port.flush()?;
    Ok(())
}

/// The bytes of one command.
fn frame(id: u8, data: &[u8]) -> Vec<u8> {
    let len = u16::try_from(data.len()).expect("commands carry under 64 KiB");
    let [lo, hi] = len.to_le_bytes();
    let sum = data
        .iter()
        .fold(u32::from(lo) + u32::from(hi), |acc, &b| acc + u32::from(b));
    let mut out = Vec::with_capacity(4 + data.len());
    out.extend_from_slice(&[id, sum.to_le_bytes()[0], lo, hi]);
    out.extend_from_slice(data);
    out
}

/// Read the ROM's two-byte answer.
fn read_ack(port: &mut impl Port, command: u8) -> Result<Ack, Error> {
    let mut answer = [0u8; 2];
    port.read_exact(&mut answer)?;
    match &answer {
        b"OK" => Ok(Ack::Ok),
        b"PD" => Ok(Ack::Pending),
        b"FL" => {
            let mut code = [0u8; 2];
            port.read_exact(&mut code)?;
            Err(Error::Rejected {
                command,
                code: u16::from_le_bytes(code),
            })
        }
        _ => Err(Error::Protocol {
            command,
            answer: answer.to_vec(),
        }),
    }
}

/// Send a command that returns no data and wait up to `timeout` for it to
/// finish.
fn command(port: &mut impl Port, id: u8, data: &[u8], timeout: Duration) -> Result<(), Error> {
    send(port, id, data)?;
    let deadline = Instant::now() + timeout;
    loop {
        match read_ack(port, id) {
            Ok(Ack::Ok) => return Ok(()),
            Ok(Ack::Pending) => {}
            Err(Error::Io(e)) if e.kind() == io::ErrorKind::TimedOut => {}
            Err(e) => return Err(e),
        }
        if Instant::now() > deadline {
            return Err(Error::Timeout(id));
        }
    }
}

/// Send a command and read the data it returns.
fn query(port: &mut impl Port, id: u8, data: &[u8]) -> Result<Vec<u8>, Error> {
    send(port, id, data)?;
    if read_ack(port, id)? != Ack::Ok {
        return Err(Error::Protocol {
            command: id,
            answer: b"PD".to_vec(),
        });
    }
    let mut len = [0u8; 2];
    port.read_exact(&mut len)?;
    let mut out = vec![0u8; u16::from_le_bytes(len).into()];
    port.read_exact(&mut out)?;
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::cast_possible_truncation)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// A port that records what is written and answers each flushed
    /// command with the next canned reply, as the ROM would.
    #[derive(Default)]
    struct Script {
        replies: VecDeque<Vec<u8>>,
        rx: VecDeque<u8>,
        tx: Vec<u8>,
    }

    impl Script {
        fn answer(&mut self, bytes: &[u8]) {
            self.replies.push_back(bytes.to_vec());
        }
    }

    impl Read for Script {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.rx.is_empty() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let n = buf.len().min(self.rx.len());
            for b in &mut buf[..n] {
                *b = self.rx.pop_front().unwrap();
            }
            Ok(n)
        }
    }

    impl Write for Script {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.tx.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            if let Some(reply) = self.replies.pop_front() {
                self.rx.extend(reply);
            }
            Ok(())
        }
    }

    impl Port for Script {
        fn set_timeout(&mut self, _: Duration) -> io::Result<()> {
            Ok(())
        }
        fn discard_input(&mut self) -> io::Result<()> {
            self.rx.clear();
            Ok(())
        }
    }

    /// The boot info an M0S Dock (BL616 A0) reported.
    const BOOT_INFO: [u8; 24] = [
        0x01, 0x00, 0x16, 0x06, 0x00, 0x00, 0x01, 0x00, 0x27, 0x92, 0x80, 0x01, 0xf9, 0xb0, 0x35,
        0xcf, 0x0e, 0xb4, 0x16, 0x00, 0x0f, 0x75, 0x80, 0x10,
    ];

    fn with_len(data: &[u8]) -> Vec<u8> {
        let mut out = b"OK".to_vec();
        out.extend_from_slice(&u16::try_from(data.len()).unwrap().to_le_bytes());
        out.extend_from_slice(data);
        out
    }

    #[test]
    fn frames_carry_length_and_checksum() {
        assert_eq!(frame(0x10, &[]), [0x10, 0, 0, 0]);
        assert_eq!(
            frame(0x30, &[0x00, 0x10, 0, 0, 0xFF, 0x1F, 0, 0]),
            [
                0x30,
                (8 + 0x10 + 0xFF + 0x1F) as u8,
                8,
                0,
                0x00,
                0x10,
                0,
                0,
                0xFF,
                0x1F,
                0,
                0
            ]
        );
    }

    #[test]
    fn boot_info_yields_pins_and_mac() {
        let info = BootInfo::parse(&BOOT_INFO).unwrap();
        assert_eq!(info.rom_version, 1);
        assert_eq!(info.flash_pins, 0x02);
        assert_eq!(info.mac, [0xb4, 0x0e, 0xcf, 0x35, 0xb0, 0xf9]);
    }

    fn connected() -> Isp<Script> {
        let mut port = Script::default();
        port.answer(b"OKOKOK"); // handshake
        port.answer(&with_len(&BOOT_INFO));
        port.answer(b"OK"); // A0 timeout write
        port.answer(b"OK"); // flash setting
        port.answer(&with_len(&[0xc8, 0x60, 0x16, 0x00])); // JEDEC ID
        port.answer(b"OK"); // flash parameters
        Isp::connect(port).unwrap()
    }

    #[test]
    fn connect_configures_flash_from_boot_info() {
        let isp = connected();
        assert_eq!(isp.jedec_id(), 0xc8_6016);
        assert_eq!(isp.capacity(), 4 * 1024 * 1024);
        let tx = &isp.port.tx[1200..];
        // Boot info, then the A0 timeout poke at 0x6102DF04.
        assert_eq!(&tx[..4], [0x10, 0, 0, 0]);
        assert_eq!(
            &tx[4..16],
            frame(0x50, &[0x04, 0xDF, 0x02, 0x61, 0x00, 0x12, 0x10, 0x27])
        );
        // The flash setting carries the pin map from the boot info.
        assert_eq!(&tx[16..24], frame(0x3B, &0x0101_4102u32.to_le_bytes()));
        // The parameters carry the manufacturer ID from the JEDEC ID.
        let para = &tx[28..];
        assert_eq!(para[0], 0x3B);
        assert_eq!(para[4 + 4 + FLASH_PARA_MID], 0xc8);
    }

    #[test]
    fn erase_waits_through_pending_answers() {
        let mut isp = connected();
        isp.port.tx.clear();
        isp.port.answer(b"PDPDOK");
        isp.erase(0x3F_F000, 0x40_0000).unwrap();
        assert_eq!(
            isp.port.tx,
            frame(0x30, &[0x00, 0xF0, 0x3F, 0x00, 0xFF, 0xFF, 0x3F, 0x00])
        );
    }

    #[test]
    fn rejections_carry_the_error_code() {
        let mut isp = connected();
        isp.port.answer(b"FL\x3c\x00");
        assert!(matches!(
            isp.erase(0, 4096),
            Err(Error::Rejected {
                command: 0x30,
                code: 0x3c
            })
        ));
    }

    #[test]
    fn flash_writes_in_chunks_and_verifies() {
        let mut isp = connected();
        isp.port.tx.clear();
        let chunk = WRITE_CHUNK as usize;
        let image = vec![0x5A; chunk + 10];
        for _ in 0..4 {
            isp.port.answer(b"OK"); // erase, two writes, write check
        }
        isp.port.answer(&with_len(&Sha256::digest(&image)));
        let mut seen = Vec::new();
        isp.flash(0x1000, &image, |n| seen.push(n)).unwrap();
        assert_eq!(seen, [chunk, chunk + 10]);
        // After the erase frame and the first write frame, past the header.
        let second = 12 + (4 + 4 + chunk) + 4;
        assert_eq!(
            &isp.port.tx[second..second + 4],
            (0x1000 + WRITE_CHUNK).to_le_bytes()
        );
    }

    #[test]
    fn flash_reports_a_hash_mismatch() {
        let mut isp = connected();
        for _ in 0..3 {
            isp.port.answer(b"OK");
        }
        isp.port.answer(&with_len(&[0u8; 32]));
        assert!(matches!(
            isp.flash(0, &[1, 2, 3], |_| {}),
            Err(Error::Verify { addr: 0 })
        ));
    }

    #[test]
    fn flash_refuses_images_past_the_end() {
        let mut isp = connected();
        assert!(matches!(
            isp.flash(0x3F_FF00, &[0; 0x200], |_| {}),
            Err(Error::TooLarge { .. })
        ));
    }
}
