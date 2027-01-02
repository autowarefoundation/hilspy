//! `ecu://system.json`: the ECUs of a system file, running on their buses.
//!
//! Every ECU steps on its own period, on the channel's virtual clock or on
//! the wall clock. The ECUs due at a time take what their buses delivered
//! until then, compute one step, and only then send: so what one sends is
//! seen by the others at their next step, whatever the order in the file,
//! and a run on a virtual clock is repeatable.
//!
//! An FMU's variables named `Message.Signal` (or mapped so) are signals of
//! its buses. Two names per message are special: the input `Message.rx_age`
//! is the time since the message was last received (seconds; `1e9` if never),
//! and the boolean output `Message.tx_enable` says whether it is sent. A
//! message is sent at its cycle time, or when it changes if it has none.
//!
//! The transport's own packets are JSON lines (the `json` codec), received:
//!
//! | Message | Fields (besides `t`, seconds, and `ecu`) |
//! | --- | --- |
//! | `ecu.info` | `model`, `step`, `buses`, `variables`: once at the start |
//! | `ecu.values` | `values`: the variables that changed |
//! | `ecu.message` | `bus`, `direction` (`tx`, `rx`), `message`, `fields` |
//! | `ecu.log` | `status`, `category`, `message`: what the FMU logged (FMI's `logMessage`) |
//! | `ecu.error` | `message`; an ECU whose FMU fails stops, the others go on |
//! | `ecu.overrun` | `late`: on the wall clock, by how much the steps lag |
//! | `ecu.mismatch` | the ECU is not as its reference: `kind` (`value`, `missing`, `extra`), `bus`, `message` and, of a value, `signal`, `expected`, `actual`; once until it is right again |
//! | `ecu.compare` | every second: `frames` compared and `mismatches` among them, so far |
//!
//! and sent: a message named after an ECU sets its inputs and parameters
//! (and those of its reference).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use hilspy_chart::{
    is_chart, Causality, Chart, Ecu as Config, System, NEVER, REFERENCE_SUFFIX, RX_AGE, TX_ENABLE,
};

use super::compare::{decode, decode_known, Comparison, Fields, Tap, Wire};
use super::fmu::{Fmu, Kind, Variable};
use super::model::Model;
use super::network::{codec_of, load_network, options_of};
use super::process::Process;
use super::{build_fmu, config, read};
use crate::channel::Channel;
use crate::clock::{ns_after, to_ns, Clock};
use crate::codec::{self, json, Codec};
use crate::dbc::Database;
use crate::error::{Error, Result};
use crate::message::{now_timestamp, Message, Packet};
use crate::queue::Queue;
use crate::transport::Transport;
use crate::url::Endpoint;
use crate::value::{Options, Value};

/// The period of an ECU when neither the system nor its FMU names one.
const DEFAULT_STEP: f64 = 0.01;
/// Messages an ECU takes from a bus in one step, so that a flooded bus
/// cannot stop the simulation.
const MAX_RECEIVED: usize = 10_000;
/// Nanoseconds between two `ecu.compare`.
const REPORT: i64 = 1_000_000_000;

/// What `send` needs, without waiting for a step to end.
struct Port {
    variables: Vec<Variable>,
    pending: Mutex<Pending>,
    /// The name of its reference's.
    reference: Option<String>,
}

/// Values set by hand, for the ECU's next step.
#[derive(Default)]
struct Pending {
    own: Vec<(usize, Value)>,
    /// The same for its reference, handed on when the ECU takes its own: so
    /// both get them in the same step, whenever they are set.
    reference: Vec<(usize, Value)>,
}

struct Shared {
    trace: Queue,
    ports: HashMap<String, Port>,
    engine: Mutex<Option<Engine>>,
    /// Whether the wall-clock thread is to stop.
    stop: Mutex<bool>,
    wake: Condvar,
}

/// The `ecu://` transport.
pub(crate) struct Ecus {
    shared: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

struct Signal {
    variable: usize,
    name: String,
}

struct Transmit {
    message: String,
    bus: usize,
    signals: Vec<Signal>,
    /// The variable `Message.tx_enable`.
    enable: Option<usize>,
    /// Nanoseconds; `None`: when it changes.
    cycle: Option<i64>,
    next: i64,
    last: Option<Vec<Value>>,
    error: Option<String>,
}

#[derive(Default)]
struct Receive {
    /// Its place in [`Ecu::buses`].
    bus: usize,
    signals: Vec<Signal>,
    /// The variable `Message.rx_age`.
    age: Option<usize>,
    at: Option<i64>,
}

/// What makes messages of the frames of a bus where no channel does it.
struct Decoders {
    /// For what embedded code receives.
    rx: Option<Box<dyn Codec>>,
    /// For what an ECU sends, as the others see it.
    tx: Box<dyn Codec>,
}

struct Ecu {
    name: String,
    /// Its file or command.
    source: String,
    model: Model,
    step: i64,
    next: i64,
    /// Until its FMU fails.
    running: bool,
    /// Its node in the network description.
    node: Option<String>,
    /// Bus names and, from the start, their channels.
    buses: Vec<String>,
    /// Whether the codec of each knows the messages from a description.
    described: Vec<bool>,
    channels: Vec<Channel>,
    decoders: Vec<Decoders>,
    /// By bus, if it is compared or a reference.
    wires: Vec<Arc<Wire>>,
    is_reference: bool,
    /// The frames it sent in this step, if it is compared.
    sent: Vec<(usize, String, Fields)>,
    start: Vec<(usize, Value)>,
    transmit: Vec<Transmit>,
    receive: BTreeMap<String, Receive>,
    shown: Vec<Option<Value>>,
    warnings: Vec<String>,
}

/// What the trace has.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
pub(super) enum Level {
    Nothing,
    /// Without the values of variables and the messages.
    Results,
    All,
}

/// An ECU and its reference.
struct Pair {
    /// Their places in [`Engine::ecus`].
    ecu: usize,
    reference: usize,
    comparison: Comparison,
    report: i64,
}

struct Engine {
    system: System,
    dir: PathBuf,
    /// Their order does not change. References come after all others: they get what those received.
    ecus: Vec<Ecu>,
    pairs: Vec<Pair>,
    /// The time the simulation started at (the FMUs' time 0), and the time
    /// the trace gives it.
    origin: i64,
    origin_time: f64,
    trace: Level,
}

fn str(s: impl Into<String>) -> Value {
    Value::Str(s.into())
}

fn ns(seconds: f64) -> Result<i64> {
    Ok(to_ns(seconds)?.max(1))
}

/// The networks of the buses, by name (`None`: without a description).
type Networks<'a> = BTreeMap<&'a str, Option<Database>>;

/// Build the FMU of every chart the ECUs run, each once and at the same
/// time, into `work`: the files by model.
fn build_charts<'a>(
    system: &'a System,
    dir: &Path,
    work: &Path,
) -> Result<BTreeMap<&'a str, PathBuf>> {
    let references = system.compare.iter().map(|(name, c)| (name, &c.reference));
    let charts: BTreeMap<&str, &str> = system
        .ecus
        .iter()
        .chain(references)
        .filter(|(_, e)| is_chart(&e.model))
        .map(|(name, e)| (e.model.as_str(), name.as_str()))
        .collect();
    let charts: Vec<_> = charts.into_iter().enumerate().collect();
    let build = |(i, (model, ecu)): (usize, (&'a str, &str))| {
        let file = work.join(format!("{i}.fmu"));
        read(&dir.join(model), Chart::parse)
            .and_then(|chart| build_fmu(&chart, &file))
            .map(|()| (model, file))
            .map_err(|e| config(format_args!("ECU {ecu}"), e))
    };
    let at_once = std::thread::available_parallelism().map_or(1, usize::from);
    let mut files = BTreeMap::new();
    for some in charts.chunks(at_once) {
        if let [one] = some {
            // Nor are there threads everywhere (a browser has none).
            let (model, file) = build(*one)?;
            files.insert(model, file);
            continue;
        }
        let built: Vec<Result<_>> = std::thread::scope(|s| {
            let threads: Vec<_> = some.iter().map(|c| s.spawn(|| build(*c))).collect();
            threads
                .into_iter()
                .map(|t| t.join().expect("building does not panic"))
                .collect()
        });
        for b in built {
            let (model, file) = b?;
            files.insert(model, file);
        }
    }
    Ok(files)
}

impl Ecus {
    pub(crate) fn open(endpoint: Endpoint) -> Result<Self> {
        let mut o = endpoint.options;
        let trace = o.take_bool("trace", true)?;
        o.finish("ecu://")?;
        let path = Path::new(&endpoint.address);
        let system = read(path, System::parse)?;
        let dir = path.parent().unwrap_or(Path::new("")).to_owned();
        if !trace && !system.compare.is_empty() {
            return Err(Error::Config(
                "compare: its result is in the trace, which ?trace=false turns off".into(),
            ));
        }
        Self::new(system, dir, if trace { Level::All } else { Level::Nothing })
    }

    /// `dir` is where the files of `system` are.
    pub(super) fn new(system: System, dir: PathBuf, trace: Level) -> Result<Self> {
        let mut networks = BTreeMap::new();
        for (name, bus) in &system.buses {
            let network =
                load_network(bus, &dir).map_err(|e| config(format_args!("bus {name}"), e))?;
            networks.insert(name.as_str(), network);
        }
        let work = tempfile::tempdir()?;
        let built = build_charts(&system, &dir, work.path())?;
        let load = |name: &str, of: &Config, node: &Config| {
            let file = built.get(of.model.as_str());
            let file = file.cloned().unwrap_or_else(|| dir.join(&of.model));
            Ecu::load(name, of, node, &system, &networks, &file, &dir)
                .map_err(|e| config(format_args!("ECU {name}"), e))
        };
        let mut ecus = Vec::new();
        for (name, of) in &system.ecus {
            ecus.push(load(name, of, of)?);
        }
        let mut pairs = Vec::new();
        for (name, compare) in &system.compare {
            let reference = format!("{name}{REFERENCE_SUFFIX}");
            let node = &system.ecus[name];
            let mut other = load(&reference, &compare.reference, node)?;
            let ecu = ecus.iter().position(|e| e.name == *name);
            let ecu = ecu.expect("System::parse checks it");
            ecus[ecu].pair_with(&mut other, &compare.reference);
            ecus.push(other);
            pairs.push(Pair {
                ecu,
                reference: ecus.len() - 1,
                comparison: Comparison::new(compare)?,
                report: 0,
            });
        }
        let ports = ecus
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let pair = pairs.iter().find(|p: &&Pair| p.ecu == i);
                let port = Port {
                    variables: e.model.variables().to_vec(),
                    pending: Mutex::default(),
                    reference: pair.map(|p| ecus[p.reference].name.clone()),
                };
                (e.name.clone(), port)
            })
            .collect();
        Ok(Self {
            shared: Arc::new(Shared {
                trace: Queue::default(),
                ports,
                engine: Mutex::new(Some(Engine {
                    system,
                    dir,
                    ecus,
                    pairs,
                    origin: 0,
                    origin_time: 0.0,
                    trace,
                })),
                stop: Mutex::new(false),
                wake: Condvar::new(),
            }),
            thread: Mutex::new(None),
        })
    }

    /// The bus signals the reference of the only compared ECU takes: the
    /// variable, the bus, the message and the signal ([`RX_AGE`] too).
    pub(super) fn signals_compared(&self) -> Vec<(Variable, String, String, String)> {
        let engine = self.shared.engine.lock().unwrap();
        let Some(ecu) = engine.as_ref().and_then(Engine::reference) else {
            return Vec::new();
        };
        let mut all = Vec::new();
        for (message, r) in &ecu.receive {
            let mut add = |i: usize, signal: &str| {
                let variable = ecu.model.variables()[i].clone();
                let bus = ecu.buses[r.bus].clone();
                all.push((variable, bus, message.clone(), signal.to_owned()));
            };
            r.signals.iter().for_each(|s| add(s.variable, &s.name));
            r.age.into_iter().for_each(|i| add(i, RX_AGE));
        }
        all
    }

    /// The variables of an ECU.
    pub(super) fn variables(&self, ecu: &str) -> Vec<Variable> {
        self.shared.ports[ecu].variables.clone()
    }

    /// Nanoseconds between the steps of the only compared ECU, whether it
    /// still runs, and how many of its frames were compared.
    pub(super) fn compared(&self) -> (i64, bool, i64) {
        let engine = self.shared.engine.lock().unwrap();
        let pair = engine
            .as_ref()
            .and_then(|e| e.pairs.first().map(|p| (e, p)));
        pair.map_or((0, false, 0), |(e, p)| {
            let ecu = &e.ecus[p.ecu];
            (ecu.step, ecu.running, p.comparison.frames)
        })
    }

    /// Look at the FMU of the reference of the only compared ECU.
    pub(super) fn reference<T>(&self, look: impl FnOnce(&Fmu) -> T) -> Option<T> {
        let engine = self.shared.engine.lock().unwrap();
        match &engine.as_ref()?.reference()?.model {
            Model::Fmu(fmu) => Some(look(fmu)),
            Model::Process(_) => None,
        }
    }
}

impl Transport for Ecus {
    /// Connect the ECUs to their buses, initialize them and let them run.
    fn start(&self, clock: Option<&Clock>) -> Result<()> {
        let mut guard = self.shared.engine.lock().unwrap();
        let engine = guard.as_mut().ok_or(Error::Closed)?;
        engine.origin = clock.map_or(0, Clock::now_ns);
        engine.origin_time = clock.map_or_else(now_timestamp, Clock::now);
        engine.connect(clock, &self.shared)?;
        let Some(first) = engine.next() else {
            return Ok(());
        };
        drop(guard);
        let shared = Arc::clone(&self.shared);
        match clock {
            Some(clock) => clock.schedule(first, Box::new(move |c, at| tick(c, shared, at))),
            None => {
                let thread = std::thread::Builder::new()
                    .name("hilspy-ecu".into())
                    .spawn(move || run(&shared, first))?;
                *self.thread.lock().unwrap() = Some(thread);
            }
        }
        Ok(())
    }

    fn send(&self, packet: &Packet) -> Result<()> {
        let (name, fields) = json::parse(&packet.data)?;
        let port = self.shared.ports.get(&name).ok_or_else(|| {
            let ports = &self.shared.ports;
            let mut known: Vec<_> = ports.keys().map(String::as_str).collect();
            known.retain(|n| !ports.values().any(|p| p.reference.as_deref() == Some(n)));
            known.sort_unstable();
            Error::NotFound(format!(
                "no ECU named {name:?} (ECUs: {})",
                known.join(", ")
            ))
        })?;
        let mut set = Vec::new();
        for (field, value) in &fields {
            let i = settable(&port.variables, field)?;
            if port.variables[i].fixed {
                return Err(Error::Encode(format!(
                    "{field} is fixed: set it in the system file"
                )));
            }
            set.push((i, port.variables[i].convert(value)?));
        }
        // The reference gets what it has, too.
        let mut same = Vec::new();
        if let Some(other) = port.reference.as_ref().map(|r| &self.shared.ports[r]) {
            for (field, value) in &fields {
                if let Some(i) = shared_input(&other.variables, field) {
                    same.push((i, other.variables[i].convert(value)?));
                }
            }
        }
        let mut pending = port.pending.lock().unwrap();
        pending.own.extend(set);
        pending.reference.extend(same);
        Ok(())
    }

    fn recv(&self, timeout: Option<Duration>) -> Result<Option<Packet>> {
        self.shared.trace.pop(timeout)
    }

    fn close(&self) {
        *self.shared.stop.lock().unwrap() = true;
        self.shared.wake.notify_all();
        if let Some(thread) = self.thread.lock().unwrap().take() {
            let _ = thread.join();
        }
        // Terminates the FMUs.
        let engine = self.shared.engine.lock().unwrap().take();
        if let Some(engine) = engine {
            for channel in engine.ecus.iter().flat_map(|e| &e.channels) {
                channel.close();
            }
        }
        self.shared.trace.close();
    }
}

impl Drop for Ecus {
    fn drop(&mut self) {
        self.close();
    }
}

fn settable(variables: &[Variable], name: &str) -> Result<usize> {
    let i = variables
        .iter()
        .position(|v| v.name == name)
        .ok_or_else(|| Error::NotFound(format!("no variable named {name:?}")))?;
    match variables[i].causality {
        Causality::Input | Causality::Parameter => Ok(i),
        _ => Err(Error::Encode(format!(
            "{name} is not an input or a parameter"
        ))),
    }
}

/// The variable `name` of a reference if it can be set as the ECU's is.
fn shared_input(variables: &[Variable], name: &str) -> Option<usize> {
    settable(variables, name)
        .ok()
        .filter(|&i| !variables[i].fixed)
}

/// The steps due at `at` on a virtual clock; schedules the next.
fn tick(clock: &Clock, shared: Arc<Shared>, at: i64) {
    let next = match shared.engine.lock().unwrap().as_mut() {
        Some(engine) => {
            engine.run(at, &shared);
            engine.next()
        }
        None => None,
    };
    if let Some(next) = next {
        clock.schedule(next, Box::new(move |c, at| tick(c, shared, at)));
    }
}

/// The steps on the wall clock, from `next` on, until the transport closes.
fn run(shared: &Shared, mut next: i64) {
    let mut zero = Instant::now();
    let mut reported: Option<Instant> = None;
    loop {
        let due = zero + Duration::from_nanos(next.unsigned_abs());
        {
            let mut stop = shared.stop.lock().unwrap();
            loop {
                if *stop {
                    return;
                }
                let left = due.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                stop = shared.wake.wait_timeout(stop, left).unwrap().0;
            }
        }
        let mut guard = shared.engine.lock().unwrap();
        let Some(engine) = guard.as_mut() else { return };
        engine.run(next, shared);
        let Some(following) = engine.next() else {
            return;
        };
        let late = due.elapsed();
        if late > Duration::from_nanos((following - next).unsigned_abs()) {
            if reported.is_none_or(|r| r.elapsed() > Duration::from_secs(1)) {
                reported = Some(Instant::now());
                let fields = vec![("late".into(), Value::Float(late.as_secs_f64()))];
                engine.emit(shared, "ecu.overrun", next, None, fields);
            }
            // Hopelessly late: go on from here instead of racing to catch up.
            if late > Duration::from_secs(1) {
                zero += late;
            }
        }
        next = following;
    }
}

impl Engine {
    fn reference(&self) -> Option<&Ecu> {
        self.pairs.first().map(|p| &self.ecus[p.reference])
    }

    fn next(&self) -> Option<i64> {
        self.ecus.iter().filter(|e| e.running).map(|e| e.next).min()
    }

    fn emit(
        &self,
        shared: &Shared,
        name: &str,
        at: i64,
        ecu: Option<&str>,
        fields: Vec<(String, Value)>,
    ) {
        if self.trace == Level::Nothing {
            return;
        }
        let t = self.origin_time + (at - self.origin) as f64 * 1e-9;
        let mut all = vec![("t".into(), Value::Float(t))];
        all.extend(ecu.map(|e| ("ecu".into(), str(e))));
        all.extend(fields);
        let mut packet = Packet::bytes(json::line(name, &all));
        packet.timestamp = Some(t);
        shared.trace.push(packet);
    }

    fn connect(&mut self, clock: Option<&Clock>, shared: &Shared) -> Result<()> {
        let origin = self.origin;
        let mut ecus = std::mem::take(&mut self.ecus);
        for ecu in &mut ecus {
            ecu.connect(&self.system, &self.dir, clock, origin)
                .map_err(|e| config(format_args!("ECU {}", ecu.name), e))?;
        }
        self.ecus = ecus;
        for pair in &mut self.pairs {
            pair.report = origin + REPORT;
        }
        for ecu in &self.ecus {
            self.emit(shared, "ecu.info", origin, Some(&ecu.name), ecu.info());
        }
        self.each(shared, origin, Which::All, |ecu, out| {
            ecu.warnings.drain(..).for_each(|w| out.error(w));
            ecu.show(out)
        });
        Ok(())
    }

    /// Step the ECUs due at `at`.
    fn run(&mut self, at: i64, shared: &Shared) {
        // First everyone receives, then everyone computes, then sends.
        self.each(shared, at, Which::Due, |ecu, out| {
            let port = &shared.ports[&ecu.name];
            let pending = std::mem::take(&mut *port.pending.lock().unwrap());
            if let Some(reference) = &port.reference {
                // It is after the ECU in the same round.
                let mut theirs = shared.ports[reference].pending.lock().unwrap();
                theirs.own.extend(pending.reference);
            }
            ecu.receive(at, pending.own, out)
        });
        let origin = self.origin;
        self.each(shared, at, Which::Due, |ecu, out| {
            let from = (ecu.next - ecu.step - origin) as f64 * 1e-9;
            ecu.model.step(from, ecu.step as f64 * 1e-9)?;
            ecu.show(out)
        });
        self.each(shared, at, Which::Due, |ecu, out| ecu.send(at, out));
        for ecu in self.ecus.iter_mut().filter(|e| e.next <= at) {
            ecu.next += ecu.step;
        }
        self.compare(at, shared);
    }

    /// Compare what was sent at `at`.
    fn compare(&mut self, at: i64, shared: &Shared) {
        let mut pairs = std::mem::take(&mut self.pairs);
        for pair in &mut pairs {
            for (bus, message, fields) in self.ecus[pair.ecu].sent.drain(..) {
                pair.comparison.actual(at, bus, message, fields);
            }
            for (bus, message, fields) in self.ecus[pair.reference].sent.drain(..) {
                pair.comparison.expected(at, bus, message, fields);
            }
            let ecu = &self.ecus[pair.ecu];
            for m in pair.comparison.judge(at) {
                let bus = &ecu.buses[m.bus];
                let mut fields = vec![
                    ("kind".into(), str(m.kind)),
                    ("bus".into(), str(bus)),
                    ("message".into(), str(m.message)),
                ];
                if let Some((signal, expected, actual)) = m.value {
                    fields.push(("signal".into(), str(signal)));
                    fields.push(("expected".into(), expected));
                    fields.push(("actual".into(), actual));
                }
                self.emit(shared, "ecu.mismatch", m.at, Some(&ecu.name), fields);
            }
            if at >= pair.report {
                while pair.report <= at {
                    pair.report += REPORT;
                }
                let c = &pair.comparison;
                let fields = vec![
                    ("frames".into(), Value::Int(c.frames)),
                    ("mismatches".into(), Value::Int(c.mismatches)),
                ];
                self.emit(shared, "ecu.compare", at, Some(&ecu.name), fields);
            }
        }
        self.pairs = pairs;
    }

    /// Do `work` for the ECUs and trace what it reports at `at`; an ECU
    /// whose FMU fails stops.
    fn each(
        &mut self,
        shared: &Shared,
        at: i64,
        which: Which,
        mut work: impl FnMut(&mut Ecu, &mut Trace) -> Result<()>,
    ) {
        let mut ecus = std::mem::take(&mut self.ecus);
        for ecu in ecus
            .iter_mut()
            .filter(|e| e.running && (which == Which::All || e.next <= at))
        {
            let mut out = Trace {
                level: self.trace,
                entries: Vec::new(),
            };
            let result = work(ecu, &mut out);
            for entry in ecu.model.take_log() {
                out.add("ecu.log", || {
                    vec![
                        ("status".into(), str(entry.status)),
                        ("category".into(), str(entry.category)),
                        ("message".into(), str(entry.message)),
                    ]
                });
            }
            if let Err(e) = result {
                ecu.running = false;
                out.error(format!("{e}; the ECU has stopped"));
            }
            for (name, fields) in out.entries {
                self.emit(shared, name, at, Some(&ecu.name), fields);
            }
        }
        self.ecus = ecus;
    }
}

/// Those to do something with.
#[derive(Clone, Copy, PartialEq)]
enum Which {
    All,
    Due,
}

/// What an ECU reports: names of trace messages and their fields. Off,
/// nothing is made of it.
struct Trace {
    level: Level,
    entries: Vec<(&'static str, Fields)>,
}

impl Trace {
    fn add(&mut self, name: &'static str, fields: impl FnOnce() -> Fields) {
        let needs = match name {
            "ecu.message" | "ecu.values" => Level::All,
            _ => Level::Results,
        };
        if self.level >= needs {
            self.entries.push((name, fields()));
        }
    }

    fn message(&mut self, bus: &str, direction: &str, message: &str, fields: Fields) {
        self.add("ecu.message", || {
            vec![
                ("bus".into(), str(bus)),
                ("direction".into(), str(direction)),
                ("message".into(), str(message)),
                ("fields".into(), Value::Map(fields)),
            ]
        });
    }

    fn error(&mut self, message: String) {
        self.add("ecu.error", || vec![("message".into(), str(message))]);
    }
}

impl Ecu {
    /// `node`: the ECU whose buses and node it has (itself, or the one it is
    /// the reference of).
    fn load(
        name: &str,
        config: &Config,
        node: &Config,
        system: &System,
        networks: &Networks,
        file: &Path,
        dir: &Path,
    ) -> Result<Self> {
        let (source, model) = if config.command.is_empty() {
            let fmu = Fmu::load(file, name, &config.log)?;
            (config.model.clone(), Model::Fmu(fmu))
        } else {
            let process = Process::new(name, config, dir)?;
            (config.command.join(" "), Model::Process(process))
        };
        let variables = model.variables();
        let mut start = Vec::new();
        for (field, value) in &config.start {
            let i = settable(variables, field)?;
            let value = crate::value::from_json(value.clone());
            start.push((i, variables[i].convert(&value)?));
        }
        let buses: Vec<String> = system.buses_of(node).into_iter().map(Into::into).collect();
        let step = ns(config
            .step
            .or(model.suggested_step())
            .unwrap_or(DEFAULT_STEP))?;
        let mut ecu = Self {
            name: name.to_owned(),
            source,
            shown: vec![None; model.variables().len()],
            model,
            step,
            next: 0,
            running: true,
            node: node.node.clone(),
            described: buses
                .iter()
                .map(|b| networks[b.as_str()].is_some())
                .collect(),
            buses,
            channels: Vec::new(),
            decoders: Vec::new(),
            wires: Vec::new(),
            is_reference: false,
            sent: Vec::new(),
            start,
            transmit: Vec::new(),
            receive: BTreeMap::new(),
            warnings: Vec::new(),
        };
        if matches!(ecu.model, Model::Fmu(_)) {
            ecu.map(config, networks)?;
        }
        Ok(ecu)
    }

    /// Make `other` the reference of this ECU; `config` is that of `other`.
    fn pair_with(&mut self, other: &mut Self, config: &Config) {
        for _ in &self.buses {
            let (ours, theirs) = (Wire::default(), Wire::default());
            other.wires.push(Arc::new(Wire {
                received: ours.received.clone(),
                ..theirs
            }));
            self.wires.push(Arc::new(ours));
        }
        other.is_reference = true;
        // It starts from the same inputs, unless it has values of its own.
        for (i, value) in &self.start {
            let name = &self.model.variables()[*i].name;
            let theirs = other.model.variables();
            match settable(theirs, name) {
                Ok(j) if !config.start.contains_key(name) => match theirs[j].convert(value) {
                    Ok(v) => other.start.push((j, v)),
                    Err(e) => self.warnings.push(format!("the reference: {e}")),
                },
                Ok(_) => {}
                Err(_) => self
                    .warnings
                    .push(format!("the reference has no input {name:?}")),
            }
        }
    }

    /// Find the bus signals of the FMU's inputs and outputs.
    fn map(&mut self, config: &Config, networks: &Networks) -> Result<()> {
        for variable in config.signals.keys() {
            if !self.model.variables().iter().any(|v| v.name == *variable) {
                return Err(Error::Config(format!(
                    "signals: the FMU has no variable {variable:?}"
                )));
            }
        }
        for (i, v) in self.model.variables().iter().enumerate() {
            let input = v.causality == Causality::Input;
            if !input && v.causality != Causality::Output {
                continue;
            }
            let explicit = config.signals.get(&v.name);
            let Some((message, signal)) = explicit.unwrap_or(&v.name).rsplit_once('.') else {
                continue;
            };
            if explicit.is_none() && message == "state" {
                // The active state of a chart.
                continue;
            }
            let special = matches!(
                (input, signal, v.kind),
                (true, RX_AGE, _) | (false, TX_ENABLE, Kind::Boolean)
            );
            // The bus that has the message (one without a description may).
            let mut bus = None;
            for (b, name) in self.buses.iter().enumerate() {
                match networks.get(name.as_str()).and_then(Option::as_ref) {
                    Some(db) => match db.message_by_name(message) {
                        Ok(m) if special || m.signal(signal).is_some() => {
                            bus = Some(b);
                            break;
                        }
                        _ => {}
                    },
                    None => bus = bus.or(Some(b)),
                }
            }
            let Some(bus) = bus else {
                let text = format!("{}: no bus has a signal {message}.{signal}", v.name);
                if explicit.is_some() {
                    return Err(Error::Config(text));
                }
                self.warnings.push(text);
                continue;
            };
            let signal = Signal {
                variable: i,
                name: signal.to_owned(),
            };
            if input {
                let r = self.receive.entry(message.to_owned()).or_default();
                r.bus = bus;
                if special {
                    r.age = Some(i);
                } else {
                    r.signals.push(signal);
                }
                continue;
            }
            let cycle = config.cycle.get(message).map(|s| ns(*s)).transpose()?;
            let t = match self
                .transmit
                .iter_mut()
                .find(|t| t.message == message && t.bus == bus)
            {
                Some(t) => t,
                None => {
                    self.transmit.push(Transmit {
                        message: message.to_owned(),
                        bus,
                        signals: Vec::new(),
                        enable: None,
                        cycle,
                        next: 0,
                        last: None,
                        error: None,
                    });
                    self.transmit.last_mut().expect("pushed")
                }
            };
            if special {
                t.enable = Some(i);
            } else {
                t.signals.push(signal);
            }
        }
        Ok(())
    }

    fn connect(
        &mut self,
        system: &System,
        dir: &Path,
        clock: Option<&Clock>,
        origin: i64,
    ) -> Result<()> {
        let is_process = matches!(self.model, Model::Process(_));
        for (i, (name, described)) in self.buses.iter().zip(&self.described).enumerate() {
            let bus = &system.buses[name];
            let codec = codec_of(bus, dir);
            let mut options = options_of(bus);
            let mut seen_by_all = options.clone();
            if *described {
                if let Some(node) = &self.node {
                    options.insert("ecu", str(node));
                }
                // Enumerations go by number; names are for people.
                if !bus.options.contains_key("decode_choices") {
                    options.insert("decode_choices", Value::Bool(false));
                    seen_by_all.insert("decode_choices", Value::Bool(false));
                }
            }
            let open = |options: &Options| codec::open(&codec, options.clone());
            let in_bus = |e| config(format_args!("bus {name}"), e);
            let wire = self.wires.get(i);
            if is_process || wire.is_some() {
                let rx = is_process.then(|| open(&options)).transpose();
                self.decoders.push(Decoders {
                    rx: rx.map_err(in_bus)?,
                    tx: open(&seen_by_all).map_err(in_bus)?,
                });
            }
            let channel = match wire {
                Some(wire) if self.is_reference => open(&options)
                    .map(|codec| Channel::with_clock(wire.clone(), codec, clock.cloned())),
                // It gets every frame there is, as on a real bus.
                _ if is_process => {
                    Channel::open_on(&bus.url, "raw", Options::new(), clock.cloned())
                }
                Some(wire) => {
                    let sent = wire.sent.clone();
                    let tap = |transport| Arc::new(Tap { transport, sent }) as Arc<dyn Transport>;
                    Channel::open_through(&bus.url, &codec, options, clock.cloned(), tap)
                }
                None => Channel::open_on(&bus.url, &codec, options, clock.cloned()),
            }
            .map_err(in_bus)?;
            self.channels.push(channel);
        }
        for t in &mut self.transmit {
            if t.cycle.is_none() {
                let m = Message::new(t.message.clone(), Vec::new());
                t.cycle = self.channels[t.bus]
                    .cycle_time(&m)
                    .map(|d| ns_after(0, d).max(1));
            }
            t.next = origin + self.step;
        }
        let ages: Vec<usize> = self.receive.values().filter_map(|r| r.age).collect();
        let mut start = std::mem::take(&mut self.start);
        start.extend(ages.into_iter().map(|i| (i, Value::Float(NEVER))));
        self.model.initialize(&start)?;
        self.next = origin + self.step;
        Ok(())
    }

    fn info(&self) -> Vec<(String, Value)> {
        let variables = self
            .model
            .variables()
            .iter()
            .map(|v| {
                let items = v
                    .items
                    .iter()
                    .map(|i| {
                        Value::Map(vec![
                            ("name".into(), str(&i.name)),
                            ("value".into(), Value::Int(i.value)),
                        ])
                    })
                    .collect();
                Value::Map(vec![
                    ("name".into(), str(&v.name)),
                    ("type".into(), str(format!("{:?}", v.kind))),
                    ("causality".into(), str(v.causality.name())),
                    ("fixed".into(), Value::Bool(v.fixed)),
                    ("unit".into(), str(v.unit.as_deref().unwrap_or_default())),
                    ("items".into(), Value::List(items)),
                ])
            })
            .collect();
        vec![
            ("model".into(), str(&self.source)),
            ("step".into(), Value::Float(self.step as f64 * 1e-9)),
            (
                "buses".into(),
                Value::List(self.buses.iter().map(str).collect()),
            ),
            ("variables".into(), Value::List(variables)),
        ]
    }

    /// Report the variables that changed.
    fn show(&mut self, out: &mut Trace) -> Result<()> {
        if out.level < Level::All {
            return Ok(());
        }
        let mut changed = Vec::new();
        for (i, v) in self.model.variables().iter().enumerate() {
            let value = self.model.get(i)?;
            if self.shown[i].as_ref() != Some(&value) {
                changed.push((v.name.clone(), v.show(&value)));
                self.shown[i] = Some(value);
            }
        }
        if !changed.is_empty() {
            out.add("ecu.values", || {
                vec![("values".into(), Value::Map(changed))]
            });
        }
        Ok(())
    }

    /// Take what the buses delivered and what was set by hand.
    fn receive(&mut self, at: i64, pending: Vec<(usize, Value)>, out: &mut Trace) -> Result<()> {
        for (i, (channel, bus)) in self.channels.iter().zip(&self.buses).enumerate() {
            for _ in 0..MAX_RECEIVED {
                let m = match channel.recv(Some(Duration::ZERO)) {
                    Ok(Some(m)) => m,
                    Ok(None) | Err(Error::Closed) => break,
                    Err(e @ Error::Io(_)) => {
                        out.error(format!("bus {bus}: {e}"));
                        break;
                    }
                    // One bad frame does not hide the next.
                    Err(e) => {
                        out.error(format!("bus {bus}: {e}"));
                        continue;
                    }
                };
                if let Some(packet) = &m.packet {
                    if let Some(wire) = self.wires.get(i).filter(|_| !self.is_reference) {
                        wire.received.push(packet.clone());
                    }
                    if let Model::Process(process) = &mut self.model {
                        process.receive(i, packet);
                        // Decoded for the trace only.
                        if let Some(rx) = self.decoders[i]
                            .rx
                            .as_mut()
                            .filter(|_| out.level == Level::All)
                        {
                            match decode_known(&mut **rx, packet.clone()) {
                                Ok(all) => all
                                    .into_iter()
                                    .for_each(|(name, f)| out.message(bus, "rx", &name, f)),
                                Err(e) => out.error(format!("bus {bus}: {e}")),
                            }
                        }
                        continue;
                    }
                }
                let Some((name, r)) = m
                    .name
                    .as_ref()
                    .and_then(|n| self.receive.get_mut(n).map(|r| (n, r)))
                else {
                    continue;
                };
                r.at = Some(at);
                for s in &r.signals {
                    let Some(value) = m.field(&s.name) else {
                        continue;
                    };
                    match self.model.variables()[s.variable].convert(value) {
                        Ok(v) => self.model.set(s.variable, &v)?,
                        Err(e) => out.error(format!("{name}: {e}")),
                    }
                }
                out.message(bus, "rx", name, m.fields);
            }
        }
        for r in self.receive.values() {
            if let Some(i) = r.age {
                let age = r.at.map_or(NEVER, |t| (at - t) as f64 * 1e-9);
                self.model.set(i, &Value::Float(age))?;
            }
        }
        for (i, v) in pending {
            self.model.set(i, &v)?;
        }
        Ok(())
    }

    /// Send the messages that are due, or have changed.
    fn send(&mut self, at: i64, out: &mut Trace) -> Result<()> {
        if let Model::Process(process) = &mut self.model {
            for (bus, packet) in std::mem::take(&mut process.sent) {
                self.forward(bus, packet, out);
            }
            return Ok(());
        }
        for t in &mut self.transmit {
            let enabled = match t.enable {
                Some(i) => self.model.get(i)? == Value::Bool(true),
                None => true,
            };
            if !enabled {
                // Sent at once when it is enabled again.
                t.next = at;
                t.last = None;
                continue;
            }
            if t.cycle.is_some() && t.next > at {
                continue;
            }
            let values: Vec<Value> = t
                .signals
                .iter()
                .map(|s| self.model.get(s.variable))
                .collect::<Result<_>>()?;
            match t.cycle {
                // In step with the cycle even when it is no multiple of the
                // ECU's step, but without a burst after a pause.
                Some(cycle) => {
                    t.next += cycle;
                    if t.next <= at {
                        t.next = at + cycle;
                    }
                }
                None if t.last.as_ref() == Some(&values) => continue,
                None => {}
            }
            let fields: Vec<(String, Value)> = t
                .signals
                .iter()
                .map(|s| s.name.clone())
                .zip(values.iter().cloned())
                .collect();
            t.last = Some(values);
            let message = Message::new(t.message.clone(), fields);
            let result = self.channels[t.bus].send(&message);
            if let Some(wire) = self.wires.get(t.bus) {
                while let Ok(Some(packet)) = wire.sent.pop(Some(Duration::ZERO)) {
                    let frames = decode(&mut *self.decoders[t.bus].tx, packet)?;
                    self.sent
                        .extend(frames.into_iter().map(|(name, f)| (t.bus, name, f)));
                }
            }
            match result {
                Ok(()) => {
                    t.error = None;
                    out.message(&self.buses[t.bus], "tx", &t.message, message.fields);
                }
                Err(e) => {
                    let text = format!("sending {}: {e}", t.message);
                    // Once, not every cycle.
                    if t.error.as_ref() != Some(&text) {
                        out.error(text.clone());
                        t.error = Some(text);
                    }
                }
            }
        }
        Ok(())
    }

    /// Put a frame of embedded code on the bus.
    fn forward(&mut self, bus: usize, packet: Packet, out: &mut Trace) {
        let Some(channel) = self.channels.get(bus) else {
            return out.error(format!("it sent a frame on bus {bus}, which it has not"));
        };
        if let Err(e) = channel.send(&Message::raw(packet.clone())) {
            return out.error(format!("sending: {e}"));
        }
        if out.level == Level::Nothing {
            // Nobody asks what it was: a comparison needs the trace.
            return;
        }
        let name = &self.buses[bus];
        match decode(&mut *self.decoders[bus].tx, packet) {
            Ok(frames) => {
                for (message, fields) in frames {
                    if !self.wires.is_empty() {
                        self.sent.push((bus, message.clone(), fields.clone()));
                    }
                    out.message(name, "tx", &message, fields);
                }
            }
            Err(e) => out.error(format!("bus {name}: what it sent: {e}")),
        }
    }
}
