// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! I2C master tunnelling over SSH.
//!
//! The SSH `i2c` subsystem: decodes the client's commands, executes them on
//! any [`embedded_hal_async`] bus and writes the replies back. A port only
//! provides the bus.
//!
//! The device is the bus master, so unlike with CAN there is
//! no unsolicited traffic: one request, one reply, in order.
//!
//! # Wire protocol (ASCII, one command per `\r`/`\n`-terminated line)
//!
//! All numbers are hexadecimal; addresses are 7-bit. At most
//! [`I2C_DATA_MAX`] data bytes per transfer.
//!
//! | Command      | Meaning                                     | Reply |
//! |--------------|---------------------------------------------|-------|
//! | `s`          | scan the bus (`0x08..=0x77`, 1-byte reads)  | found addresses, space-separated (empty line if none) |
//! | `wAADD...`   | write bytes `DD...` to address `AA`         | `OK` |
//! | `rAALL`      | read `LL` bytes from address `AA`           | the bytes, hex |
//! | `xAALLDD...` | write `DD...`, repeated-start read `LL`     | the bytes, hex |
//!
//! Transfers no device acknowledged reply `NACK`, other failures (timeouts
//! included) `ERR`; unparseable lines reply `BADCMD`. Example: `w503A` writes
//! `0x3A` to the device at `0x50`, `x50021A` reads 2 bytes from register
//! `0x1A` of the same device.

use core::fmt::Write as _;
use core::ops::RangeInclusive;

use embedded_hal_async::i2c::{Error, ErrorKind, I2c};
use embedded_io_async::{Read, Write};
use log::debug;

/// Maximum data bytes in a single read or write transfer.
pub const I2C_DATA_MAX: usize = 32;

/// 7-bit addresses probed by a bus scan (the reserved address ranges are
/// skipped, as `i2cdetect` does).
const SCAN_RANGE: RangeInclusive<u8> = 0x08..=0x77;

/// Highest 7-bit address.
const ADDR_MAX: u8 = 0x7F;

/// Longest command line: `x` + 2 addr chars + 2 len chars + the data chars.
const LINE_SZ: usize = 5 + I2C_DATA_MAX * 2;

/// The longest reply is a scan finding every address, at 3 chars each, plus
/// the line terminator.
const REPLY_MAX: usize = (*SCAN_RANGE.end() - *SCAN_RANGE.start() + 1) as usize * 3 + 2;

type Data = heapless::Vec<u8, I2C_DATA_MAX>;
type Reply = heapless::String<REPLY_MAX>;

/// A decoded command line.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Request {
    /// Probe [`SCAN_RANGE`] and report the responding addresses.
    Scan,
    /// Write `data` to `addr`.
    Write { addr: u8, data: Data },
    /// Read `len` bytes from `addr`.
    Read { addr: u8, len: usize },
    /// Write `data` to `addr`, then read `len` bytes with a repeated start.
    WriteRead { addr: u8, data: Data, len: usize },
}

/// A line without a valid command on it.
struct BadCommand;

/// Splits the byte stream into `\r`/`\n`-terminated lines (SSH reads arrive
/// fragmented).
#[derive(Default)]
struct Lines {
    line: heapless::Vec<u8, LINE_SZ>,
    /// The current line does not fit. It decodes to nothing at the next
    /// terminator rather than to a truncated, different command.
    overflow: bool,
}

impl Lines {
    /// Consumes one byte, returning the request once a non-empty line is
    /// complete.
    fn feed(&mut self, byte: u8) -> Option<Result<Request, BadCommand>> {
        if byte != b'\r' && byte != b'\n' {
            self.overflow |= self.line.push(byte).is_err();
            return None;
        }
        let Self { line, overflow } = core::mem::take(self);
        let (&command, args) = line.split_first()?;
        let request = if overflow {
            None
        } else {
            decode(command, args)
        };
        Some(request.ok_or(BadCommand))
    }
}

/// Decodes a command and its hex arguments.
fn decode(command: u8, args: &[u8]) -> Option<Request> {
    let mut bytes = [0u8; LINE_SZ / 2];
    let bytes = bytes.get_mut(..args.len() / 2)?;
    // Also rejects an odd number of digits.
    hex::decode_to_slice(args, bytes).ok()?;

    let read_len = |len: u8| Some(usize::from(len)).filter(|len| (1..=I2C_DATA_MAX).contains(len));
    match (command, &*bytes) {
        (b's', []) => Some(Request::Scan),
        (b'w', &[addr @ ..=ADDR_MAX, ref data @ ..]) if !data.is_empty() => Some(Request::Write {
            addr,
            data: Data::from_slice(data).ok()?,
        }),
        (b'r', &[addr @ ..=ADDR_MAX, len]) => Some(Request::Read {
            addr,
            len: read_len(len)?,
        }),
        (b'x', &[addr @ ..=ADDR_MAX, len, ref data @ ..]) if !data.is_empty() => {
            Some(Request::WriteRead {
                addr,
                data: Data::from_slice(data).ok()?,
                len: read_len(len)?,
            })
        }
        _ => None,
    }
}

/// Executes `request` on the bus, adding what it returns to `reply`.
async fn execute<B: I2c>(
    bus: &mut B,
    request: &Request,
    reply: &mut Reply,
) -> Result<(), B::Error> {
    let mut buf = [0u8; I2C_DATA_MAX];
    let read = match request {
        Request::Scan => {
            for addr in SCAN_RANGE {
                // A 1-byte read: some drivers reject zero-length transfers,
                // and a read is the least intrusive probe for most devices.
                if bus.read(addr, &mut buf[..1]).await.is_ok() {
                    let separator = if reply.is_empty() { "" } else { " " };
                    let _ = write!(reply, "{separator}{addr:02X}");
                }
            }
            return Ok(());
        }
        Request::Write { addr, data } => {
            bus.write(*addr, data).await?;
            let _ = reply.push_str("OK");
            return Ok(());
        }
        Request::Read { addr, len } => {
            bus.read(*addr, &mut buf[..*len]).await?;
            &buf[..*len]
        }
        Request::WriteRead { addr, data, len } => {
            bus.write_read(*addr, data, &mut buf[..*len]).await?;
            &buf[..*len]
        }
    };
    for byte in read {
        let _ = write!(reply, "{byte:02X}");
    }
    Ok(())
}

/// Serves an SSH `i2c` channel on `bus` until the client closes it.
///
/// # Errors
/// Returns an error if the SSH connection fails.
pub async fn i2c_bridge(
    mut chan_read: impl Read<Error = sunset::Error>,
    mut chan_write: impl Write<Error = sunset::Error>,
    bus: &mut impl I2c,
) -> Result<(), sunset::Error> {
    let mut lines = Lines::default();
    let mut chunk = [0u8; 64];
    loop {
        let n = chan_read.read(&mut chunk).await?;
        if n == 0 {
            debug!("I2C channel closed");
            return Ok(());
        }
        for &byte in &chunk[..n] {
            let Some(request) = lines.feed(byte) else {
                continue;
            };
            let mut reply = Reply::new();
            match request {
                Ok(request) => {
                    if let Err(e) = execute(bus, &request, &mut reply).await {
                        debug!("I2C {request:?} failed: {e:?}");
                        let _ = reply.push_str(match e.kind() {
                            ErrorKind::NoAcknowledge(_) => "NACK",
                            _ => "ERR",
                        });
                    }
                }
                Err(BadCommand) => {
                    let _ = reply.push_str("BADCMD");
                }
            }
            let _ = reply.push_str("\r\n");
            chan_write.write_all(reply.as_bytes()).await?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::future::{Future, ready};
    use embedded_hal_async::i2c::{ErrorType, NoAcknowledgeSource, Operation};
    use std::string::String;
    use std::vec::Vec;

    /// A bus whose devices store what is written and read back `0xA0`,
    /// `0xA1`, and so on.
    struct Bus {
        devices: RangeInclusive<u8>,
        written: Vec<u8>,
        error: ErrorKind,
    }

    impl ErrorType for Bus {
        type Error = ErrorKind;
    }

    impl I2c for Bus {
        fn transaction(
            &mut self,
            address: u8,
            operations: &mut [Operation<'_>],
        ) -> impl Future<Output = Result<(), ErrorKind>> {
            if !self.devices.contains(&address) {
                return ready(Err(self.error));
            }
            for operation in operations {
                match operation {
                    Operation::Write(data) => self.written.extend_from_slice(data),
                    Operation::Read(buf) => {
                        for (byte, value) in buf.iter_mut().zip(0xA0..) {
                            *byte = value;
                        }
                    }
                }
            }
            ready(Ok(()))
        }
    }

    /// A client that sends `self.0`, a few bytes at a time, and then EOF.
    struct Client<'a>(&'a [u8]);

    impl embedded_io_async::ErrorType for Client<'_> {
        type Error = sunset::Error;
    }

    impl Read for Client<'_> {
        fn read(&mut self, buf: &mut [u8]) -> impl Future<Output = Result<usize, sunset::Error>> {
            let n = self.0.len().min(buf.len()).min(3);
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            ready(Ok(n))
        }
    }

    /// What the client receives.
    struct Replies<'a>(&'a mut Vec<u8>);

    impl embedded_io_async::ErrorType for Replies<'_> {
        type Error = sunset::Error;
    }

    impl Write for Replies<'_> {
        fn write(&mut self, buf: &[u8]) -> impl Future<Output = Result<usize, sunset::Error>> {
            self.0.extend_from_slice(buf);
            ready(Ok(buf.len()))
        }

        fn flush(&mut self) -> impl Future<Output = Result<(), sunset::Error>> {
            ready(Ok(()))
        }
    }

    fn bus(devices: RangeInclusive<u8>) -> Bus {
        Bus {
            devices,
            written: Vec::new(),
            error: ErrorKind::NoAcknowledge(NoAcknowledgeSource::Address),
        }
    }

    /// Runs a session and returns everything the client received.
    fn session(bus: &mut Bus, input: &str) -> String {
        let mut replies = Vec::new();
        let result = embassy_futures::block_on(i2c_bridge(
            Client(input.as_bytes()),
            Replies(&mut replies),
            bus,
        ));
        assert!(result.is_ok());
        String::from_utf8(replies).unwrap()
    }

    #[test]
    fn executes_the_documented_commands() {
        let mut bus = bus(0x50..=0x51);
        assert_eq!(session(&mut bus, "s\n"), "50 51\r\n");
        assert_eq!(session(&mut bus, "r5002\n"), "A0A1\r\n");
        assert_eq!(bus.written, b"");
        assert_eq!(session(&mut bus, "w503A\n"), "OK\r\n");
        assert_eq!(session(&mut bus, "x50021a\n"), "A0A1\r\n");
        assert_eq!(bus.written, [0x3A, 0x1A]);
    }

    /// `\r\n` ends one line, and commands sent together are all answered,
    /// even when the client closes its side right after them.
    #[test]
    fn answers_every_command_in_order() {
        let mut bus = bus(0x50..=0x50);
        let replies = session(&mut bus, "\r\n\nr5001\r\nzz\r\nw5000\n");
        assert_eq!(replies, "A0\r\nBADCMD\r\nOK\r\n");
    }

    #[test]
    fn reports_failed_transfers() {
        let mut bus = bus(0x50..=0x50);
        assert_eq!(session(&mut bus, "r2001\nw2001\n"), "NACK\r\nNACK\r\n");
        bus.error = ErrorKind::Other;
        assert_eq!(session(&mut bus, "r2001\n"), "ERR\r\n");
    }

    #[test]
    fn rejects_invalid_lines() {
        let too_much_data = std::format!("w50{}", "AB".repeat(I2C_DATA_MAX + 1));
        // Longer than the line buffer: must not run as a truncated command.
        let too_long = std::format!("w50{}", "AB".repeat(I2C_DATA_MAX + 8));
        for line in [
            // Truncated.
            "w",
            "w5",
            "w50",
            "x",
            "x5",
            "x50",
            "x500",
            "x5002",
            "r",
            "r50",
            // 8-bit address, odd digits, not hex.
            "w8000",
            "w50ABC",
            "w50+1",
            "w50é",
            // Lengths outside 1..=I2C_DATA_MAX.
            "r5000",
            "r5021",
            "x500001",
            "x502101",
            // Unknown command, unexpected arguments.
            "zzz",
            "s0",
            "s00",
            "r500200",
            &too_much_data,
            &too_long,
        ] {
            let mut bus = bus(0x00..=0xFF);
            let input = std::format!("{line}\n");
            assert_eq!(session(&mut bus, &input), "BADCMD\r\n", "{line}");
            assert_eq!(bus.written, b"", "{line}");
        }
    }

    #[test]
    fn the_longest_transfer_and_scan_fit() {
        let mut bus = bus(0x00..=0xFF);
        let line = std::format!("x5020{}\n", "AB".repeat(I2C_DATA_MAX));
        assert_eq!(session(&mut bus, &line).len(), I2C_DATA_MAX * 2 + 2);
        assert_eq!(bus.written.len(), I2C_DATA_MAX);

        let scan = session(&mut bus, "s\n");
        assert_eq!(scan.split_whitespace().count(), 112);
        assert!(scan.ends_with(" 77\r\n"));
    }
}
