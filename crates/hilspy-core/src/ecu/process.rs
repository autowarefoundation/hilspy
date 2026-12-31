//! Embedded code as an ECU: a program built for this computer with
//! `hilspy_sil.h` (in the Python package's `include/`), one step at a time.
//!
//! The program connects to the Unix socket named by `$HILSPY_SIL`; both
//! sides write lines of text. A frame is `BUS KIND HEADER DATA`: the bus by
//! its place among the ECU's, the data in hex. The header depends on the kind:
//!
//! | `KIND HEADER` | |
//! | --- | --- |
//! | `can ID FLAGS` | hex; `-` and of `x` (extended), `f` (FD), `b` (bit rate switch) |
//! | `lin ID FLAGS` | hex; `-` and of `c` (classic checksum), `b` (it is bad; received only) |
//! | `flexray SLOT CYCLE CHANNELS` | decimal; 1: A, 2: B, 3: both |
//! | `bytes` | a datagram or a piece of a stream |
//!
//! | hilspy | program |
//! | --- | --- |
//! | | `HELLO 1` once, the version of all this |
//! | `SET NAME VALUE` for an input that changed | |
//! | `RX` + frame for what the buses delivered | |
//! | `STEP NS`: the time is now that; compute | |
//! | | `TX` + frame, `LOG TEXT` |
//! | | `DONE`: waiting for the next step |
//!
//! The frames travel here and not over the bus by themselves, so a step has
//! exactly the frames that were there when it began, whatever the bus is;
//! the engine puts what the program sends on the bus.

use std::path::Path;

use hilspy_chart::{Causality, Ecu as Config};

use super::fmu::{Entry, Kind, Variable};
use crate::error::{Error, Result};
use crate::message::{CanHeader, FlexRayChannel, LinChecksum, Packet};
use crate::value::{from_json, Value};

/// How long a step may take unless the system file says.
const TIMEOUT: f64 = 5.0;

pub(super) struct Process {
    name: String,
    /// The inputs that are not on a bus: the `start` values.
    pub variables: Vec<Variable>,
    values: Vec<Value>,
    pub log: Vec<Entry>,
    /// What it sent in the step, by bus.
    pub sent: Vec<(usize, Packet)>,
    /// Lines for the next step.
    queued: String,
    #[cfg(unix)]
    program: link::Program,
    #[cfg(unix)]
    link: Option<link::Link>,
}

impl Process {
    pub fn new(name: &str, config: &Config, dir: &Path) -> Result<Self> {
        let mut variables = Vec::new();
        let mut values = Vec::new();
        for (i, (input, start)) in config.start.iter().enumerate() {
            let bad = |what| Error::Config(format!("start: {input:?} {what}"));
            // A line of the protocol, and the C side's buffer.
            if input.is_empty() || input.len() > 255 || input.contains(char::is_whitespace) {
                return Err(bad("is not a name of up to 255 bytes without spaces"));
            }
            let kind = match start {
                serde_json::Value::Bool(_) => Kind::Boolean,
                serde_json::Value::Number(_) => Kind::Float64,
                _ => return Err(bad("is not a number or a boolean")),
            };
            variables.push(Variable {
                name: input.clone(),
                reference: i as u32,
                kind,
                causality: Causality::Input,
                fixed: false,
                items: Vec::new(),
                unit: None,
            });
            values.push(variables[i].convert(&from_json(start.clone()))?);
        }
        #[cfg(not(unix))]
        {
            let _ = dir;
            Err(Error::Config(
                "command: embedded code runs on Linux and macOS only".into(),
            ))
        }
        #[cfg(unix)]
        Ok(Self {
            name: name.to_owned(),
            variables,
            values,
            log: Vec::new(),
            sent: Vec::new(),
            queued: String::new(),
            program: link::Program::new(config, dir)?,
            link: None,
        })
    }

    pub fn set(&mut self, i: usize, value: &Value) -> Result<()> {
        let number = value.as_f64().unwrap_or(0.0);
        self.queued
            .push_str(&format!("SET {} {number}\n", self.variables[i].name));
        self.values[i] = value.clone();
        Ok(())
    }

    pub fn get(&self, i: usize) -> Value {
        self.values[i].clone()
    }

    /// Give it a frame in the next step.
    pub fn receive(&mut self, bus: usize, packet: &Packet) {
        self.queued
            .push_str(&format!("RX {}\n", frame_text(bus, packet)));
    }

    /// Start the program.
    pub fn initialize(&mut self, start: &[(usize, Value)]) -> Result<()> {
        for (i, v) in start {
            self.set(*i, v)?;
        }
        #[cfg(unix)]
        {
            let link = self.program.start().map_err(|e| self.failed(e))?;
            self.link = Some(link);
        }
        Ok(())
    }

    /// Let it compute at `time`, seconds.
    pub fn step(&mut self, time: f64) -> Result<()> {
        let mut lines = std::mem::take(&mut self.queued);
        lines.push_str(&format!("STEP {}\n", (time * 1e9).round() as i64));
        self.sent.clear();
        #[cfg(unix)]
        if let Err(e) = self.exchange(&lines) {
            // It is of no use any more; end it now, not when all is closed.
            self.link = None;
            return Err(self.failed(e));
        }
        Ok(())
    }

    #[cfg(unix)]
    fn exchange(&mut self, lines: &str) -> std::result::Result<(), String> {
        let link = self.link.as_mut().ok_or("it does not run")?;
        link.write(lines);
        let deadline = self.program.deadline();
        loop {
            let line = link.read(deadline)?;
            let (what, rest) = line.split_once(' ').unwrap_or((&line, ""));
            match what {
                "DONE" => return Ok(()),
                "TX" => self
                    .sent
                    .push(parse_frame(rest).ok_or_else(|| format!("it said {line:?}"))?),
                "LOG" => self.log.push(Entry {
                    status: "OK",
                    category: "log".into(),
                    message: rest.to_owned(),
                }),
                _ => return Err(format!("it said {line:?}")),
            }
        }
    }

    fn failed(&self, e: impl std::fmt::Display) -> Error {
        Error::Decode(format!("ECU {}: {e}", self.name))
    }
}

const CHANNELS: [FlexRayChannel; 3] = [FlexRayChannel::A, FlexRayChannel::B, FlexRayChannel::AB];

pub(super) fn frame_text(bus: usize, packet: &Packet) -> String {
    let flag = |on, c| if on { c } else { "" };
    let header = if let Some(h) = packet.can {
        let (x, f, b) = (flag(h.extended, "x"), flag(h.fd, "f"), flag(h.brs, "b"));
        format!("can {:x} -{x}{f}{b}", h.id)
    } else if let Some(h) = packet.lin {
        let c = flag(h.checksum_model == LinChecksum::Classic, "c");
        let b = flag(!h.checksum_ok(&packet.data), "b");
        format!("lin {:x} -{c}{b}", h.id)
    } else if let Some(h) = packet.flexray {
        let channels = CHANNELS.iter().position(|c| *c == h.channel);
        let channels = channels.map_or(0, |i| i + 1);
        format!("flexray {} {} {channels}", h.slot, h.cycle)
    } else {
        "bytes".into()
    };
    let mut text = format!("{bus} {header} ");
    for b in &packet.data {
        text.extend([b >> 4, b & 15].map(|d| char::from_digit(d.into(), 16).unwrap_or('0')));
    }
    text
}

pub(super) fn parse_frame(text: &str) -> Option<(usize, Packet)> {
    let mut words = text.split_whitespace();
    let bus = words.next()?.parse().ok()?;
    let hex = |s| u32::from_str_radix(s, 16).ok();
    let mut packet = match words.next()? {
        "can" => {
            let (id, flags) = (hex(words.next()?)?, words.next()?);
            Packet {
                can: Some(CanHeader {
                    id,
                    extended: flags.contains('x'),
                    fd: flags.contains('f'),
                    brs: flags.contains('b'),
                }),
                ..Packet::default()
            }
        }
        "lin" => {
            let id = hex(words.next()?)?.try_into().ok()?;
            let model = match words.next()?.contains('c') {
                true => LinChecksum::Classic,
                false => LinChecksum::Enhanced,
            };
            let data = parse_data(words.next())?;
            return Some((bus, Packet::lin(id, model, data)));
        }
        "flexray" => {
            let (slot, cycle) = (words.next()?.parse().ok()?, words.next()?.parse().ok()?);
            let channels: usize = words.next()?.parse().ok()?;
            let channel = *CHANNELS.get(channels.checked_sub(1)?)?;
            Packet::flexray(slot, cycle, channel, [])
        }
        "bytes" => Packet::default(),
        _ => return None,
    };
    packet.data = parse_data(words.next())?;
    Some((bus, packet))
}

fn parse_data(hex: Option<&str>) -> Option<Vec<u8>> {
    let hex = hex.unwrap_or("").as_bytes();
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let digit = |b: u8| char::from(b).to_digit(16);
    hex.chunks(2)
        .map(|c| Some((digit(c[0])? << 4 | digit(c[1])?) as u8))
        .collect()
}

#[cfg(unix)]
mod link {
    use std::io::{BufRead, BufReader, ErrorKind, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command};
    use std::time::{Duration, Instant};

    use hilspy_chart::Ecu as Config;

    use crate::error::Result;

    /// How to start the program.
    pub struct Program {
        command: Vec<String>,
        dir: PathBuf,
        timeout: Duration,
    }

    /// The running program.
    pub struct Link {
        child: Child,
        reader: BufReader<UnixStream>,
    }

    impl Program {
        pub fn new(config: &Config, dir: &Path) -> Result<Self> {
            let here = Path::new(".");
            let dir = if dir.as_os_str().is_empty() {
                here
            } else {
                dir
            };
            // Absolute: the program runs in it.
            let dir = dir.canonicalize()?;
            let mut command = config.command.clone();
            if command[0].contains('/') {
                command[0] = dir.join(&command[0]).to_string_lossy().into_owned();
            }
            Ok(Self {
                command,
                dir,
                timeout: Duration::from_secs_f64(config.timeout.unwrap_or(super::TIMEOUT)),
            })
        }

        pub fn deadline(&self) -> Instant {
            Instant::now() + self.timeout
        }

        pub fn start(&self) -> std::result::Result<Link, String> {
            let program = &self.command[0];
            // Only this user can enter the directory.
            let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
            let socket = dir.path().join("sil");
            let listener = UnixListener::bind(&socket).map_err(|e| e.to_string())?;
            listener.set_nonblocking(true).map_err(|e| e.to_string())?;
            let mut child = Command::new(program)
                .args(&self.command[1..])
                .current_dir(&self.dir)
                .env("HILSPY_SIL", &socket)
                .spawn()
                .map_err(|e| format!("cannot run {program}: {e}"))?;
            let deadline = self.deadline();
            let connected = loop {
                match listener.accept() {
                    Ok((stream, _)) => break Ok(stream),
                    Err(e) if e.kind() != ErrorKind::WouldBlock => break Err(e.to_string()),
                    Err(_) => {}
                }
                if let Ok(Some(status)) = child.try_wait() {
                    break Err(format!("{program} ended before it began: {status}"));
                }
                if Instant::now() > deadline {
                    break Err(format!("{program} did not call hils_tick()"));
                }
                std::thread::sleep(Duration::from_millis(1));
            };
            let stream = connected.and_then(|s| {
                // It is inherited from the listener on macOS.
                s.set_nonblocking(false).map_err(|e| e.to_string())?;
                Ok(s)
            });
            let stream = match stream {
                Ok(s) => s,
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e);
                }
            };
            let mut link = Link {
                child,
                reader: BufReader::new(stream),
            };
            match link.read(deadline)?.as_str() {
                "HELLO 1" => Ok(link),
                other => Err(format!(
                    "{program} was built with another version of hilspy_sil.h ({other:?})"
                )),
            }
        }
    }

    impl Link {
        /// A failure shows at the next read, with what became of the program.
        pub fn write(&mut self, lines: &str) {
            let _ = self.reader.get_mut().write_all(lines.as_bytes());
        }

        pub fn read(&mut self, deadline: Instant) -> std::result::Result<String, String> {
            let left = deadline.saturating_duration_since(Instant::now());
            let late = || {
                "it did not end its step in time (does it wait for the time to pass \
                 without hils_tick()?)"
                    .to_owned()
            };
            if left.is_zero() {
                return Err(late());
            }
            let stream = self.reader.get_ref();
            stream
                .set_read_timeout(Some(left))
                .map_err(|e| e.to_string())?;
            let mut line = Vec::new();
            match self.reader.read_until(b'\n', &mut line) {
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    Err(late())
                }
                Ok(_) if line.last() == Some(&b'\n') => {
                    Ok(String::from_utf8_lossy(&line[..line.len() - 1]).into_owned())
                }
                // Closed, or reset by the end of the program.
                _ => Err(match self.wait(Duration::from_secs(1)) {
                    Some(status) => format!("the program ended: {status}"),
                    None => "the program closed the connection".into(),
                }),
            }
        }

        fn wait(&mut self, at_most: Duration) -> Option<std::process::ExitStatus> {
            let deadline = Instant::now() + at_most;
            loop {
                match self.child.try_wait() {
                    Ok(Some(status)) => return Some(status),
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    _ => return None,
                }
            }
        }
    }

    impl Drop for Link {
        /// `hils_tick()` returns 0 and the program ends by itself, or is ended.
        fn drop(&mut self) {
            let _ = self.reader.get_ref().shutdown(std::net::Shutdown::Both);
            if self.wait(Duration::from_secs(1)).is_none() {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
    }
}
