//! An ECU beside its reference, as in a system file's `compare`: where one
//! does something else than the other.
//!
//! The two run in a system of their own, on buses that only this search has.
//! In place of the other ECUs it sends the messages the reference takes, at
//! their cycle times, with the values the fuzzer chooses.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use hilspy_chart::{
    is_chart, Causality, Chart, Logging, System, NEVER, REFERENCE_SUFFIX, RX_AGE, TX_ENABLE,
};
use libafl_bolts::HasLen;
use serde::Deserialize;
use serde_json::json;

use super::watch::{index, note_cover, Watch};
use super::{
    clean, look_for, shorten, steps_of, Change, Current, Event, Found, Input, Inputs, Search, Seen,
    Set, Subject, MAP,
};
use crate::channel::Channel;
use crate::clock::{to_ns, Clock};
use crate::codec::json;
use crate::dbc::Database;
use crate::ecu::build::{build_covered, build_fmu, COVER};
use crate::ecu::engine::{Ecus, Level};
use crate::ecu::fmu::{Cover, Fmu, Kind, Variable};
use crate::ecu::network::{codec_of, load_network, options_of};
use crate::ecu::{config, read};
use crate::error::{Error, Result};
use crate::message::{Message, Packet};
use crate::transport::Transport;
use crate::value::{to_json, Value};

/// Steps after the last change, in which it may still show.
const AFTER: u32 = 20;
/// The part of the time that the reference is alone, at most.
const ALONE: f64 = 0.2;

/// Something the ECU does and its reference does not, or the other way round.
/// It is the same one whatever the values are.
#[derive(Clone, PartialEq)]
struct Difference {
    kind: String,
    bus: String,
    message: String,
    signal: Option<String>,
}

/// What an input of the search is.
enum Role {
    /// An input of the ECU, set by hand; the reference's variable.
    Own(usize),
    /// A signal of a message, by their places in [`Pair::senders`] and
    /// [`Sender::start`].
    Signal(usize, usize),
    /// Whether a message is sent.
    Sent(usize),
}

/// A message that comes from the other ECUs.
struct Sender {
    bus: String,
    message: String,
    /// The values it has at the start, by signal, and the variables of the
    /// reference for them and for the message's age.
    start: Vec<(String, Value)>,
    variables: Vec<usize>,
    age: Option<usize>,
    /// Nanoseconds; `None`: it is sent when it changes.
    cycle: Option<i64>,
}

impl Sender {
    fn turn(&self) -> Turn {
        Turn {
            cycle: self.cycle,
            enabled: true,
            next: Some(0),
        }
    }
}

/// When a message is sent.
struct Turn {
    cycle: Option<i64>,
    enabled: bool,
    next: Option<i64>,
}

impl Turn {
    fn enable(&mut self, enabled: bool) {
        if enabled && !self.enabled {
            // At once, as an ECU does.
            self.next = Some(0);
        }
        self.enabled = enabled;
    }

    /// A signal has changed.
    fn changed(&mut self) {
        if self.cycle.is_none() {
            self.next = Some(0);
        }
    }

    /// Whether to send it now, and it is sent.
    fn is_due(&mut self, now: i64) -> bool {
        let due = self.enabled && self.next.is_some_and(|t| t <= now);
        if due {
            self.next = self.cycle.map(|c| now + c);
        }
        due
    }
}

/// Runs an ECU with its reference; their differences are the goals.
struct Pair {
    name: String,
    system: System,
    dir: PathBuf,
    /// The files of the models.
    _work: tempfile::TempDir,
    inputs: Inputs,
    roles: Vec<Role>,
    senders: Vec<Sender>,
    watch: Watch,
    current: Current,
    /// Where to write what the two do.
    trace: Option<File>,
    runs: u64,
    frames: i64,
    thorough: bool,
    differences: Vec<Difference>,
    /// How each showed in the run before: the time, and its text or values.
    shown: Vec<serde_json::Value>,
}

impl Pair {
    fn new(
        path: &Path,
        ecu: Option<&str>,
        search: &Search,
        current: &Path,
    ) -> Result<(Self, Chart)> {
        let mut system = read(path, System::parse)?;
        let dir = path.parent().unwrap_or(Path::new("")).to_owned();
        let known: Vec<&str> = system.compare.keys().map(String::as_str).collect();
        let name = match (ecu, known.as_slice()) {
            (Some(name), _) if known.contains(&name) => name,
            (None, [name]) => *name,
            (Some(name), _) => {
                return Err(config("compare", format!("it does not name ECU {name}")));
            }
            (None, []) => return Err(config("compare", "the system compares no ECU")),
            (None, _) => {
                let all = known.join(", ");
                return Err(config("compare", format!("which ECU? It has {all}")));
            }
        }
        .to_owned();

        // Only the two are left, on buses of their own.
        system.ecus.retain(|n, _| *n == name);
        system.compare.retain(|n, _| *n == name);
        let ecu = system.ecus.get_mut(&name).expect("System::parse checks it");
        let compare = system.compare.get_mut(&name).expect("it is one of them");
        let reference = &mut compare.reference;
        if !is_chart(&reference.model) {
            return Err(config(
                "compare",
                format!("the reference of {name} is not a chart, which the search needs"),
            ));
        }
        let work = tempfile::tempdir()?;
        let chart = read(&dir.join(&reference.model), Chart::parse)?;
        let file = work.path().join("reference.fmu");
        build_covered(&chart, &file)?;
        reference.model = file.to_string_lossy().into_owned();
        reference.log = Logging::default();
        if is_chart(&ecu.model) {
            let file = work.path().join("ecu.fmu");
            build_fmu(&read(&dir.join(&ecu.model), Chart::parse)?, &file)?;
            ecu.model = file.to_string_lossy().into_owned();
        }
        static USED: AtomicUsize = AtomicUsize::new(0);
        let place = USED.fetch_add(1, Ordering::Relaxed);
        let mut networks = BTreeMap::new();
        for (i, (name, bus)) in system.buses.iter_mut().enumerate() {
            networks.insert(name.clone(), load_network(bus, &dir)?);
            bus.url = format!("mem://hilspy-fuzz-{place}-{i}");
        }

        let ecus = Ecus::new(system.clone(), dir.clone(), Level::Nothing)?;
        let step = ecus.compared().0 as f64 * 1e-9;
        let watch = ecus.reference(|fmu| Watch::new(&chart, fmu));
        let watch = watch.expect("the reference is an FMU")?;
        let numbers = chart.numbers();
        let range = |name: &str| search.ranges.get(name).copied();
        let mut all = Vec::new();
        let mut roles = Vec::new();
        let mut senders: Vec<Sender> = Vec::new();
        let mut on_bus = Vec::new();
        let cycle = |bus: &str, message: &str| {
            let message = networks[bus].as_ref()?.message_by_name(message).ok()?;
            Some((message.cycle_time?.as_nanos() as i64).max(1))
        };
        for (mut variable, bus, message, signal) in ecus.signals_compared() {
            on_bus.push(variable.name.clone());
            let known = senders
                .iter()
                .position(|s| s.bus == bus && s.message == message);
            let sender = known.unwrap_or(senders.len());
            if known.is_none() {
                let mut sent = variable.clone();
                sent.name = format!("{message}.{TX_ENABLE}");
                sent.kind = Kind::Boolean;
                sent.items.clear();
                all.push(Input::new(sent, &numbers, None, None)?);
                roles.push(Role::Sent(sender));
                senders.push(Sender {
                    bus: bus.clone(),
                    message: message.clone(),
                    start: Vec::new(),
                    variables: Vec::new(),
                    age: None,
                    cycle: cycle(&bus, &message),
                });
            }
            let place = ecus.reference(|fmu| index(fmu, &variable.name));
            let place = place.expect("the reference is an FMU")?;
            if signal == RX_AGE {
                senders[sender].age = Some(place);
                continue;
            }
            variable.name = format!("{message}.{signal}");
            let (limits, grid) = limits(networks[&bus].as_ref(), &message, &signal);
            let input = Input::new(
                variable.clone(),
                &numbers,
                range(&variable.name).or(limits),
                grid,
            )?;
            let sender_of = &mut senders[sender];
            roles.push(Role::Signal(sender, sender_of.start.len()));
            sender_of.start.push((signal, input.convert(0.0)));
            sender_of.variables.push(place);
            all.push(input);
        }
        let settable = ecus.variables(&name);
        let theirs = ecus.variables(&format!("{name}{REFERENCE_SUFFIX}"));
        for (i, v) in theirs.into_iter().enumerate() {
            let is_own = |own: &Variable| own.name == v.name && own.causality == Causality::Input;
            if v.causality == Causality::Input
                && !on_bus.contains(&v.name)
                && settable.iter().any(is_own)
            {
                let range = range(&v.name);
                all.push(Input::new(v, &numbers, range, None)?);
                roles.push(Role::Own(i));
            }
        }
        drop(ecus);
        if all.is_empty() {
            return Err(config(&name, "it has no input that its reference has, too"));
        }
        let mut inputs = Inputs::new(all, &chart, search, step)?;
        // A value is seen when the message with it is sent.
        for s in &senders {
            let steps = s.cycle.map_or(1.0, |c| (c as f64 * 1e-9 / step).ceil());
            inputs.once = inputs.once.max(steps.min(127.0) as u8);
        }
        let pair = Self {
            name,
            dir,
            _work: work,
            inputs,
            roles,
            senders,
            watch,
            current: Current(File::create(current)?),
            trace: None,
            runs: 0,
            frames: 0,
            thorough: search.thorough,
            differences: Vec::new(),
            shown: Vec::new(),
            system,
        };
        Ok((pair, chart))
    }

    /// The other ECUs' ends of the buses.
    fn open(&self, clock: &Clock) -> Result<Vec<Line>> {
        let mut channels: BTreeMap<&str, Channel> = BTreeMap::new();
        let mut lines = Vec::new();
        for s in &self.senders {
            let channel = match channels.get(s.bus.as_str()) {
                Some(c) => c.clone(),
                None => {
                    let bus = &self.system.buses[&s.bus];
                    let codec = codec_of(bus, &self.dir);
                    let mut options = options_of(bus);
                    if load_network(bus, &self.dir)?.is_some() {
                        // Signals the reference does not have get their
                        // start values.
                        options.insert("strict", Value::Bool(false));
                    }
                    let c = Channel::open_on(&bus.url, &codec, options, Some(clock.clone()))?;
                    channels.insert(&s.bus, c.clone());
                    c
                }
            };
            lines.push(Line {
                channel,
                message: Message::new(s.message.clone(), s.start.clone()),
                turn: s.turn(),
            });
        }
        Ok(lines)
    }

    /// The number of a difference the trace tells of.
    fn goal(&mut self, difference: Difference) -> usize {
        let known = self.differences.iter().position(|d| *d == difference);
        known.unwrap_or_else(|| {
            self.differences.push(difference);
            self.shown.push(serde_json::Value::Null);
            self.differences.len() - 1
        })
    }
}

/// A message on its bus.
struct Line {
    channel: Channel,
    message: Message,
    turn: Turn,
}

/// The lowest and highest value of a signal, and the steps between them.
type Limits = (Option<(f64, f64)>, Option<(f64, f64)>);

fn limits(network: Option<&Database>, message: &str, signal: &str) -> Limits {
    let message = network.and_then(|n| n.message_by_name(message).ok());
    let Some(s) = message.and_then(|m| m.signal(signal)) else {
        return (None, None);
    };
    if s.coding.is_some() || !s.kind.is_integer() {
        return (s.minimum.zip(s.maximum), None);
    }
    let (low, high) = s.raw_range();
    let (a, b) = (low * s.factor + s.offset, high * s.factor + s.offset);
    let low = s.minimum.map_or(a.min(b), |m| m.max(a.min(b)));
    let high = s.maximum.map_or(a.max(b), |m| m.min(a.max(b)));
    let grid = (s.factor != 0.0).then(|| (s.factor.abs(), s.offset));
    (Some((low, high)), grid)
}

impl Subject for Pair {
    /// A run is slow: with more, the time ends before each had its turn.
    const TRIES: NonZeroUsize = NonZeroUsize::new(16).unwrap();

    fn inputs(&self) -> &Inputs {
        &self.inputs
    }

    fn run(
        &mut self,
        changes: &[Change],
        until: Option<usize>,
        seen: &mut Seen,
    ) -> Result<Vec<Event>> {
        self.runs += 1;
        self.current.write(&self.inputs, changes, self.runs)?;
        let clock = Clock::new(0.0)?;
        let level = match self.trace {
            Some(_) => Level::All,
            None => Level::Results,
        };
        let ecus = Ecus::new(self.system.clone(), self.dir.clone(), level)?;
        let mut cover = ecus.reference(|fmu| fmu.cover()).flatten();
        // Before the ECUs: what is sent at 0 is there in their first step.
        let mut lines = self.open(&clock)?;
        ecus.start(Some(&clock))?;
        let step = ecus.compared().0;
        let reference = format!("{}{REFERENCE_SUFFIX}", self.name);

        let mut events = Vec::new();
        let mut last = self.watch.begin();
        let mut done = 0;
        let after = Change {
            set: None,
            steps: AFTER,
        };
        'run: for (n, change) in changes.iter().chain([&after]).enumerate() {
            if let Some((i, value)) = &change.set {
                match &self.roles[*i] {
                    Role::Own(_) => {
                        let name = &self.inputs.all[*i].variable.name;
                        let set = [(name.clone(), value.clone())];
                        ecus.send(&Packet::bytes(json::line(&self.name, &set)))?;
                    }
                    Role::Sent(s) => lines[*s].turn.enable(*value == Value::Bool(true)),
                    Role::Signal(s, signal) => {
                        let line = &mut lines[*s];
                        line.message.fields[*signal].1 = value.clone();
                        line.turn.changed();
                    }
                }
            }
            for _ in 0..change.steps {
                let now = i64::from(done) * step;
                for line in &mut lines {
                    if line.turn.is_due(now) {
                        line.channel.send(&line.message)?;
                    }
                }
                done += 1;
                clock.advance_to((now + step) as f64 * 1e-9)?;
                let mut why = None;
                while let Some(packet) = ecus.recv(Some(Duration::ZERO))? {
                    if let Some(trace) = &mut self.trace {
                        trace.write_all(&packet.data)?;
                    }
                    let (name, fields) = json::parse(&packet.data)?;
                    let field = |name: &str| fields.iter().find(|(n, _)| n == name).map(|f| &f.1);
                    let text = |name: &str| match field(name) {
                        Some(Value::Str(s)) => Some(s.clone()),
                        _ => None,
                    };
                    let is_reference = text("ecu").as_ref() == Some(&reference);
                    match name.as_str() {
                        "ecu.log" if is_reference => {
                            let message = text("message").unwrap_or_default();
                            self.watch.transition(&message, &mut last, seen);
                        }
                        "ecu.error" => why = Some((is_reference, text("message"))),
                        "ecu.mismatch" => {
                            let goal = self.goal(Difference {
                                kind: text("kind").unwrap_or_default(),
                                bus: text("bus").unwrap_or_default(),
                                message: text("message").unwrap_or_default(),
                                signal: text("signal"),
                            });
                            let number = |n: &str| field(n).map(to_json);
                            let at = field("t").and_then(Value::as_f64).map(clean);
                            self.shown[goal] = json!({
                                "at": at,
                                "expected": number("expected"),
                                "actual": number("actual"),
                            });
                            events.push(Event {
                                goal,
                                steps: done,
                                change: n.min(changes.len().saturating_sub(1)),
                            });
                        }
                        _ => {}
                    }
                }
                if !ecus.compared().1 {
                    // It crashed or hangs. What it does not send then is no
                    // other difference.
                    let text = why.and_then(|(_, text)| text).unwrap_or_default();
                    events.retain(|e| e.steps < done);
                    let goal = self.goal(Difference {
                        kind: "error".into(),
                        bus: String::new(),
                        message: String::new(),
                        signal: None,
                    });
                    self.shown[goal] = json!({"at": self.inputs.seconds(done), "error": text});
                    events.push(Event {
                        goal,
                        steps: done,
                        change: n.min(changes.len().saturating_sub(1)),
                    });
                    break 'run;
                }
                if let Some((true, text)) = why {
                    let text = text.unwrap_or_default();
                    return Err(Error::Decode(format!("the reference: {text}")));
                }
                if until.is_some_and(|k| events.iter().any(|e| e.goal == k)) {
                    break 'run;
                }
                let look = |fmu: &_| self.watch.look(fmu, &mut last, seen);
                ecus.reference(look).transpose()?;
            }
        }
        self.frames += ecus.compared().2;
        // The one asked for is the last.
        if let Some(k) = until {
            events.sort_by_key(|e| e.goal == k);
        }
        note_cover(&mut cover, seen);
        for line in &lines {
            line.channel.close();
        }
        Ok(events)
    }

    fn is_complete(&self, found: &Found) -> bool {
        // Another difference is often a consequence of the first.
        !self.thorough && !found.is_empty()
    }
}

/// The reference without the ECU, a hundred times as fast: with the inputs
/// that lead it everywhere, the comparison begins. The messages are as in
/// [`Pair::run`], but do not go over a bus.
struct Alone<'a> {
    pair: &'a mut Pair,
    fmu: Fmu,
    cover: Option<Cover>,
}

impl Subject for Alone<'_> {
    const SETTLES: bool = true;

    fn inputs(&self) -> &Inputs {
        &self.pair.inputs
    }

    fn run(&mut self, changes: &[Change], _: Option<usize>, seen: &mut Seen) -> Result<Vec<Event>> {
        let Self { pair, fmu, cover } = self;
        pair.runs += 1;
        pair.current.write(&pair.inputs, changes, pair.runs)?;
        fmu.reset()?;
        let ages = pair.senders.iter().filter_map(|s| s.age);
        let start: Vec<_> = ages.map(|i| (i, Value::Float(NEVER))).collect();
        fmu.initialize(&start)?;
        fmu.take_log();
        let mut messages: Vec<_> = pair
            .senders
            .iter()
            .map(|s| (s.turn(), s.start.clone(), None))
            .collect();
        let mut last = pair.watch.begin();
        let step = pair.inputs.step;
        let mut now = 0;
        for change in changes {
            if let Some((i, value)) = &change.set {
                match pair.roles[*i] {
                    Role::Own(variable) => fmu.set(variable, value)?,
                    Role::Sent(s) => messages[s].0.enable(*value == Value::Bool(true)),
                    Role::Signal(s, signal) => {
                        messages[s].1[signal].1 = value.clone();
                        messages[s].0.changed();
                    }
                }
            }
            for _ in 0..change.steps {
                let time = now as f64 * 1e-9;
                for (s, (turn, values, came)) in pair.senders.iter().zip(&mut messages) {
                    if turn.is_due(now) {
                        *came = Some(time);
                        for (variable, (_, value)) in s.variables.iter().zip(values) {
                            fmu.set(*variable, value)?;
                        }
                    }
                    if let Some(i) = s.age {
                        fmu.set(i, &Value::Float(came.map_or(NEVER, |t| clean(time - t))))?;
                    }
                }
                fmu.step(time, step)?;
                now += to_ns(step)?;
                for entry in fmu.take_log() {
                    pair.watch.transition(&entry.message, &mut last, seen);
                }
                pair.watch.look(fmu, &mut last, seen)?;
            }
        }
        note_cover(cover, seen);
        Ok(Vec::new())
    }

    fn is_complete(&self, _: &Found) -> bool {
        false
    }
}

/// Look for inputs with which the ECU `ecu` of the system file `path` (`None`:
/// the only one) does not do what its reference in `compare` does, a chart: a
/// JSON object with the `runs` made, the `frames` compared, the `transitions`
/// of the reference (`from`, `to`, `guard`) and whether each was `taken`, and
/// the `differences`. One has the fields of `ecu.mismatch`, or the `kind`
/// `error` and an `error` if the ECU failed, the time `at` which it began and
/// the `inputs` that show it when the two run `until` then: the shortest that
/// were found. `current` is as in [`explore`](super::explore).
pub fn contrast(path: &Path, ecu: Option<&str>, search: &Search, current: &Path) -> Result<String> {
    let (mut pair, chart) = Pair::new(path, ecu, search, current)?;
    // First where the reference can go, then whether the ECU goes there too.
    let fmu = Fmu::load(
        Path::new(&pair.system.compare[&pair.name].reference.model),
        &chart.name,
        &Logging::default(),
    )?;
    let alone = Search {
        seconds: search.seconds * ALONE,
        runs: search.runs.map(|n| n.saturating_mul(5)),
        ..search.clone()
    };
    let mut reference = Alone {
        cover: fmu.cover(),
        fmu,
        pair: &mut pair,
    };
    let begin = Instant::now();
    let (_, mut first) = look_for(&mut reference, &alone, Vec::new())?;
    // Only those are kept that do something new: of many alike the shortest.
    first.sort_by_key(HasLen::len);
    pair.watch.taken.fill(false);
    pair.runs = 0;
    let rest = Search {
        seconds: (search.seconds - begin.elapsed().as_secs_f64()).max(0.0),
        ..search.clone()
    };
    let (found, _) = look_for(&mut pair, &rest, first)?;
    let (runs, frames) = (pair.runs, pair.frames);
    let taken = pair.watch.taken.clone();
    let mut differences = Vec::new();
    let end = Instant::now().checked_add(Duration::from_secs_f64(search.seconds.min(1e9)));
    for (k, changes) in found {
        let changes = shorten(&mut pair, k, changes, end)?;
        let events = pair.run(&changes, Some(k), &mut Seen(&mut vec![0; MAP + COVER]))?;
        let Some(steps) = events.iter().find(|e| e.goal == k).map(|e| e.steps) else {
            return Err(Error::Decode(format!(
                "ECU {}: the same inputs do not always show the same: does it use a time or \
                 random numbers that are not the simulation's?",
                pair.name
            )));
        };
        let d = &pair.differences[k];
        let mut shown = pair.shown[k].clone();
        shown["kind"] = d.kind.clone().into();
        if d.kind != "error" {
            shown["bus"] = d.bus.clone().into();
            shown["message"] = d.message.clone().into();
            shown["signal"] = d.signal.clone().into();
        }
        shown["inputs"] = pair.inputs.show(&changes);
        shown["until"] = pair.inputs.seconds(steps.max(steps_of(&changes))).into();
        differences.push(shown);
    }
    let transitions =
        chart.transitions.iter().zip(taken).map(
            |(t, taken)| json!({"from": t.from, "to": t.to, "guard": t.guard, "taken": taken}),
        );
    Ok(json!({
        "ecu": pair.name,
        "runs": runs,
        "frames": frames,
        "transitions": transitions.collect::<Vec<_>>(),
        "differences": differences,
    })
    .to_string())
}

#[derive(Debug, Deserialize)]
struct Report {
    ecu: Option<String>,
    #[serde(default)]
    differences: Vec<Recorded>,
}

#[derive(Debug, Deserialize)]
struct Recorded {
    inputs: Vec<Set>,
    until: f64,
}

/// Run the ECU and its reference again with the inputs of a `report` (JSON)
/// of [`contrast`]: as [`replay`](super::replay), a JSON object with the
/// number of runs `replayed` and what `failed`. No run may have a difference,
/// whichever it had. What the two do is written to the file `trace`, as the
/// JSON lines of `ecu://`; each run begins at 0 again.
pub fn replay_contrast(
    path: &Path,
    ecu: Option<&str>,
    report: &str,
    current: &Path,
    trace: Option<&Path>,
) -> Result<String> {
    let report: Report = serde_json::from_str(report).map_err(|e| config("the report", e))?;
    if report.differences.is_empty() {
        return Err(config("the report", "it has no inputs to replay"));
    }
    let ecu = ecu.or(report.ecu.as_deref());
    let (mut pair, _) = Pair::new(path, ecu, &Search::default(), current)?;
    pair.trace = trace.map(File::create).transpose()?;
    let mut failed = Vec::new();
    for d in &report.differences {
        let changes = pair.inputs.read(&d.inputs, d.until)?;
        let events = pair.run(&changes, None, &mut Seen(&mut vec![0; MAP + COVER]))?;
        if let Some(first) = events.iter().min_by_key(|e| e.steps) {
            let d = &pair.differences[first.goal];
            let mut shown = pair.shown[first.goal].clone();
            shown["kind"] = d.kind.clone().into();
            shown["message"] = d.message.clone().into();
            shown["signal"] = d.signal.clone().into();
            shown["inputs"] = pair.inputs.show(&changes);
            failed.push(shown);
        }
    }
    Ok(json!({"replayed": report.differences.len(), "failed": failed}).to_string())
}
