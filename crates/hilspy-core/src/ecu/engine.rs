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
//!
//! and sent: a message named after an ECU sets its inputs and parameters.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use hilspy_chart::{is_chart, Causality, Chart, Ecu as Config, System, NEVER, RX_AGE, TX_ENABLE};

use super::fmu::{Fmu, Kind, Variable};
use super::network::{codec_of, load_network, options_of};
use super::{build_fmu, config, read};
use crate::channel::Channel;
use crate::clock::{ns_after, to_ns, Clock};
use crate::codec::json;
use crate::dbc::Database;
use crate::error::{Error, Result};
use crate::message::{now_timestamp, Message, Packet};
use crate::queue::Queue;
use crate::transport::Transport;
use crate::url::Endpoint;
use crate::value::Value;

/// The period of an ECU when neither the system nor its FMU names one.
const DEFAULT_STEP: f64 = 0.01;
/// Messages an ECU takes from a bus in one step, so that a flooded bus
/// cannot stop the simulation.
const MAX_RECEIVED: usize = 10_000;

/// What `send` needs, without waiting for a step to end.
struct Port {
    variables: Vec<Variable>,
    pending: Mutex<Vec<(usize, Value)>>,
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
    signals: Vec<Signal>,
    /// The variable `Message.rx_age`.
    age: Option<usize>,
    at: Option<i64>,
}

struct Ecu {
    name: String,
    model: String,
    fmu: Fmu,
    step: i64,
    next: i64,
    /// Until its FMU fails.
    running: bool,
    /// Bus names and, from the start, their channels.
    buses: Vec<String>,
    /// Whether the codec of each knows the messages from a description.
    described: Vec<bool>,
    channels: Vec<Channel>,
    start: Vec<(usize, Value)>,
    transmit: Vec<Transmit>,
    receive: BTreeMap<String, Receive>,
    shown: Vec<Option<Value>>,
    warnings: Vec<String>,
}

struct Engine {
    system: System,
    dir: PathBuf,
    ecus: Vec<Ecu>,
    /// The time the simulation started at (the FMUs' time 0), and the time
    /// the trace gives it.
    origin: i64,
    origin_time: f64,
    trace: bool,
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
    let charts: BTreeMap<&str, &str> = system
        .ecus
        .iter()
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
        let mut networks = BTreeMap::new();
        for (name, bus) in &system.buses {
            let network =
                load_network(bus, &dir).map_err(|e| config(format_args!("bus {name}"), e))?;
            networks.insert(name.as_str(), network);
        }
        let work = tempfile::tempdir()?;
        let built = build_charts(&system, &dir, work.path())?;
        let mut ecus = Vec::new();
        for (name, of) in &system.ecus {
            let file = built.get(of.model.as_str());
            let file = file.cloned().unwrap_or_else(|| dir.join(&of.model));
            let ecu = Ecu::load(name, of, &system, &networks, &file)
                .map_err(|e| config(format_args!("ECU {name}"), e))?;
            ecus.push(ecu);
        }
        let ports = ecus
            .iter()
            .map(|e| {
                let port = Port {
                    variables: e.fmu.variables.clone(),
                    pending: Mutex::default(),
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
            let mut known: Vec<_> = self.shared.ports.keys().map(String::as_str).collect();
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
        port.pending.lock().unwrap().extend(set);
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
        if !self.trace {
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
            let pending = shared
                .ports
                .get(&ecu.name)
                .map(|p| std::mem::take(&mut *p.pending.lock().unwrap()));
            ecu.receive(at, pending.unwrap_or_default(), out)
        });
        let origin = self.origin;
        self.each(shared, at, Which::Due, |ecu, out| {
            let from = (ecu.next - ecu.step - origin) as f64 * 1e-9;
            ecu.fmu.step(from, ecu.step as f64 * 1e-9)?;
            ecu.show(out)
        });
        self.each(shared, at, Which::Due, |ecu, out| ecu.send(at, out));
        for ecu in self.ecus.iter_mut().filter(|e| e.next <= at) {
            ecu.next += ecu.step;
        }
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
                on: self.trace,
                entries: Vec::new(),
            };
            let result = work(ecu, &mut out);
            for entry in ecu.fmu.take_log() {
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

type Fields = Vec<(String, Value)>;

/// What an ECU reports: names of trace messages and their fields. Off,
/// nothing is made of it.
struct Trace {
    on: bool,
    entries: Vec<(&'static str, Fields)>,
}

impl Trace {
    fn add(&mut self, name: &'static str, fields: impl FnOnce() -> Fields) {
        if self.on {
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
    fn load(
        name: &str,
        config: &Config,
        system: &System,
        networks: &Networks,
        file: &Path,
    ) -> Result<Self> {
        let fmu = Fmu::load(file, name, &config.log)?;
        let mut start = Vec::new();
        for (field, value) in &config.start {
            let i = settable(&fmu.variables, field)?;
            let value = crate::value::from_json(value.clone());
            start.push((i, fmu.variables[i].convert(&value)?));
        }
        let buses: Vec<String> = system
            .buses_of(config)
            .into_iter()
            .map(Into::into)
            .collect();
        let step = ns(config.step.or(fmu.step).unwrap_or(DEFAULT_STEP))?;
        let mut ecu = Self {
            name: name.to_owned(),
            model: config.model.clone(),
            shown: vec![None; fmu.variables.len()],
            fmu,
            step,
            next: 0,
            running: true,
            described: buses
                .iter()
                .map(|b| networks[b.as_str()].is_some())
                .collect(),
            buses,
            channels: Vec::new(),
            start,
            transmit: Vec::new(),
            receive: BTreeMap::new(),
            warnings: Vec::new(),
        };
        ecu.map(config, networks)?;
        Ok(ecu)
    }

    /// Find the bus signals of the FMU's inputs and outputs.
    fn map(&mut self, config: &Config, networks: &Networks) -> Result<()> {
        for variable in config.signals.keys() {
            if !self.fmu.variables.iter().any(|v| v.name == *variable) {
                return Err(Error::Config(format!(
                    "signals: the FMU has no variable {variable:?}"
                )));
            }
        }
        for (i, v) in self.fmu.variables.iter().enumerate() {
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
        let node = system.ecus.get(&self.name).and_then(|c| c.node.clone());
        for (name, described) in self.buses.iter().zip(&self.described) {
            let bus = &system.buses[name];
            let codec = codec_of(bus, dir);
            let mut options = options_of(bus);
            if *described {
                if let Some(node) = &node {
                    options.insert("ecu", str(node));
                }
                // Enumerations go by number; names are for people.
                if !bus.options.contains_key("decode_choices") {
                    options.insert("decode_choices", Value::Bool(false));
                }
            }
            let channel = Channel::open_on(&bus.url, &codec, options, clock.cloned())
                .map_err(|e| config(format_args!("bus {name}"), e))?;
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
        self.fmu.initialize(&start)?;
        self.next = origin + self.step;
        Ok(())
    }

    fn info(&self) -> Vec<(String, Value)> {
        let variables = self
            .fmu
            .variables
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
            ("model".into(), str(&self.model)),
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
        if !out.on {
            return Ok(());
        }
        let mut changed = Vec::new();
        for (i, v) in self.fmu.variables.iter().enumerate() {
            let value = self.fmu.get(i)?;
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
        for (channel, bus) in self.channels.iter().zip(&self.buses) {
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
                    match self.fmu.variables[s.variable].convert(value) {
                        Ok(v) => self.fmu.set(s.variable, &v)?,
                        Err(e) => out.error(format!("{name}: {e}")),
                    }
                }
                out.message(bus, "rx", name, m.fields);
            }
        }
        for r in self.receive.values() {
            if let Some(i) = r.age {
                let age = r.at.map_or(NEVER, |t| (at - t) as f64 * 1e-9);
                self.fmu.set(i, &Value::Float(age))?;
            }
        }
        for (i, v) in pending {
            self.fmu.set(i, &v)?;
        }
        Ok(())
    }

    /// Send the messages that are due, or have changed.
    fn send(&mut self, at: i64, out: &mut Trace) -> Result<()> {
        for t in &mut self.transmit {
            let enabled = match t.enable {
                Some(i) => self.fmu.get(i)? == Value::Bool(true),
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
                .map(|s| self.fmu.get(s.variable))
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
            match self.channels[t.bus].send(&message) {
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
}
