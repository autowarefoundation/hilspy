//! The core of hilspy for a page without a server (`web/`): the worker of
//! the page (`engine.js`) asks it in JSON, what `hilspy._hilspy` has for
//! `hilspy.studio` and `hilspy.fuzz` and a run on a virtual clock.
//!
//! The files of the project are in `/project`, as WASI has them.

use std::cell::RefCell;
use std::path::Path;
use std::time::Duration;

use hilspy_chart::Chart;
use hilspy_core::ecu;
use hilspy_core::{Channel, Clock, Error, Message, Options, Packet, Result};
use serde::Deserialize;
use serde_json::{json, value::RawValue, Value};

/// The inputs of the run that goes on, for when the program does not survive
/// it; where `hilspy.fuzz` has them, too.
const CURRENT: &str = "/tmp/current";

#[derive(Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
enum Request {
    Check {
        chart: Value,
    },
    /// The files of an FMU but for its libraries.
    Sources {
        chart: Value,
    },
    Network {
        bus: Value,
    },
    ExploreChart {
        chart: Value,
        search: Value,
    },
    ReplayChart {
        chart: Value,
        report: Value,
    },
    ExploreSystem {
        system: String,
        ecu: Option<String>,
        search: Value,
    },
    ReplaySystem {
        system: String,
        ecu: Option<String>,
        report: Value,
    },
    /// Run a system from its start to `until` with inputs set on the way.
    Simulate {
        system: String,
        inputs: Vec<Input>,
        until: f64,
    },
    Start {
        system: String,
    },
    Advance {
        seconds: f64,
    },
    Set {
        ecu: String,
        values: Value,
    },
    Stop,
}

/// Values for the inputs of an ECU at a time.
#[derive(Deserialize)]
struct Input {
    at: f64,
    ecu: String,
    set: Value,
}

struct Run {
    clock: Clock,
    channel: Channel,
}

thread_local! {
    static RUN: RefCell<Option<Run>> = const { RefCell::new(None) };
}

fn raw(json: String) -> Result<Box<RawValue>> {
    RawValue::from_string(json).map_err(|e| Error::Config(e.to_string()))
}

fn chart(chart: &Value) -> Result<Chart> {
    ecu::parse_chart(&chart.to_string())
}

fn with_run<T>(what: impl FnOnce(&Run) -> Result<T>) -> Result<T> {
    RUN.with_borrow(|run| match run {
        Some(run) => what(run),
        None => Err(Error::Config("nothing is running".into())),
    })
}

impl Run {
    fn start(system: &str) -> Result<Self> {
        let clock = Clock::new(0.0)?;
        let url = format!("ecu://{system}");
        let channel = Channel::open_on(&url, "raw", Options::new(), Some(clock.clone()))?;
        Ok(Self { clock, channel })
    }

    fn set(&self, ecu: &str, values: &Value) -> Result<()> {
        let line = json!({"name": ecu, "fields": values}).to_string();
        let packet = Packet::bytes(line.into_bytes());
        self.channel.send(&Message::raw(packet))
    }
}

/// The trace since the last time, JSON lines as they are.
fn events(run: &Run) -> Result<Box<RawValue>> {
    let mut lines = Vec::new();
    while let Some(m) = run.channel.recv(Some(Duration::ZERO))? {
        if let Some(packet) = m.packet {
            let line = String::from_utf8_lossy(&packet.data);
            lines.push(line.trim_end().to_owned());
        }
    }
    raw(format!("[{}]", lines.join(",")))
}

fn answer(request: Request) -> Result<Box<RawValue>> {
    let current = Path::new(CURRENT);
    match request {
        Request::Check { chart: c } => raw(ecu::check_chart(&chart(&c)?)?),
        Request::Sources { chart: c } => {
            let c = chart(&c)?;
            let files = c.sources().map_err(|problems| {
                let all: Vec<_> = problems.iter().map(|p| p.describe(&c)).collect();
                Error::Config(format!("chart {}: {}", c.name, all.join("; ")))
            })?;
            let files = files
                .into_iter()
                .map(|f| (f.path.to_owned(), f.text.into()));
            raw(Value::Object(files.collect()).to_string())
        }
        Request::Network { bus } => {
            let bus = ecu::parse_bus(&bus.to_string())?;
            raw(ecu::describe_network(&bus, Path::new("/project"))?)
        }
        Request::ExploreChart { chart: c, search } => {
            let search = ecu::Search::parse(&search.to_string())?;
            raw(ecu::explore(&chart(&c)?, &search, current)?)
        }
        Request::ReplayChart { chart: c, report } => {
            raw(ecu::replay(&chart(&c)?, &report.to_string(), current)?)
        }
        Request::ExploreSystem {
            system,
            ecu,
            search,
        } => {
            let search = ecu::Search::parse(&search.to_string())?;
            let system = Path::new(&system);
            raw(ecu::contrast(system, ecu.as_deref(), &search, current)?)
        }
        Request::ReplaySystem {
            system,
            ecu,
            report,
        } => {
            let trace = Path::new("/tmp/trace.jsonl");
            let report = report.to_string();
            let result = ecu::replay_contrast(
                Path::new(&system),
                ecu.as_deref(),
                &report,
                current,
                Some(trace),
            )?;
            let result: Value = serde_json::from_str(&result).unwrap_or_default();
            let trace = std::fs::read_to_string(trace)?;
            raw(json!({"trace": trace, "failed": result["failed"]}).to_string())
        }
        Request::Simulate {
            system,
            inputs,
            until,
        } => {
            let run = Run::start(&system)?;
            for input in &inputs {
                run.clock.advance_to(input.at)?;
                run.set(&input.ecu, &input.set)?;
            }
            run.clock.advance_to(until)?;
            events(&run)
        }
        Request::Start { system } => {
            // The old one leaves its buses first.
            RUN.take();
            let run = Run::start(&system)?;
            let first = events(&run)?;
            RUN.set(Some(run));
            Ok(first)
        }
        Request::Advance { seconds } => with_run(|run| {
            run.clock.advance(seconds)?;
            events(run)
        }),
        Request::Set { ecu, values } => with_run(|run| {
            run.set(&ecu, &values)?;
            raw("null".into())
        }),
        Request::Stop => {
            RUN.take();
            raw("null".into())
        }
    }
}

/// Room for a request of `size` bytes.
#[no_mangle]
pub extern "C" fn hilspy_room(size: usize) -> *mut u8 {
    Box::leak(vec![0; size].into_boxed_slice()).as_mut_ptr()
}

/// Answer the request in the room `request`, which is given back: a JSON
/// object with `ok` or `error`, in a room for [`hilspy_done`]; its size goes
/// to `answer_size`.
///
/// # Safety
/// `request` is of [`hilspy_room`] with `size`, and not used any more.
#[no_mangle]
pub unsafe extern "C" fn hilspy_ask(
    request: *mut u8,
    size: usize,
    answer_size: &mut usize,
) -> *mut u8 {
    // SAFETY: as the caller says.
    let request = unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(request, size)) };
    let request = serde_json::from_slice(&request).map_err(|e| Error::Config(e.to_string()));
    let text = match request.and_then(answer) {
        Ok(value) => format!("{{\"ok\":{value}}}"),
        Err(e) => json!({"error": e.to_string()}).to_string(),
    };
    let text = text.into_bytes().into_boxed_slice();
    *answer_size = text.len();
    Box::leak(text).as_mut_ptr()
}

/// Give back an answer.
///
/// # Safety
/// It is one of [`hilspy_ask`] with its size, and not used any more.
#[no_mangle]
pub unsafe extern "C" fn hilspy_done(answer: *mut u8, size: usize) {
    // SAFETY: as the caller says.
    drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(answer, size)) });
}

/// Once, before anything else.
#[no_mangle]
pub extern "C" fn hilspy_begin() {
    // WASI names no directory for them.
    let _ = tempfile::env::override_temp_dir(Path::new("/tmp"));
}
