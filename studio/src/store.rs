//! What the page holds: the project being edited and the run being watched.

use std::collections::BTreeMap;

use hilspy_chart::{
    is_chart, Causality, Chart, Ecu, Network, Problem, Signal as BusSignal, System, Type, Variable,
    REFERENCE_SUFFIX,
};
use leptos::prelude::*;
use serde::Deserialize;
use serde_json::{json, Value};
use wasm_bindgen_futures::spawn_local;

use crate::api;
use crate::geometry;
use crate::trace::{show, Trace};

/// The answer about a bus: its network (none: the codec has no
/// description), or why it cannot be read.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct NetworkAnswer {
    pub network: Option<Network>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Status {
    pub run: u64,
    pub running: bool,
    pub paused: bool,
    pub speed: f64,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Selection {
    #[default]
    Nothing,
    State(usize),
    Transition(usize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Panel {
    Timeline,
    Log,
    Frames,
    Problems,
    Fuzzing,
    Differences,
}

/// An input set at a time.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Inputs {
    pub at: f64,
    pub set: serde_json::Map<String, Value>,
}

/// Inputs with which an ECU is not as its reference (`hilspy.fuzz`).
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Difference {
    pub kind: String,
    #[serde(default)]
    pub message: String,
    pub signal: Option<String>,
    #[serde(default)]
    pub expected: Value,
    #[serde(default)]
    pub actual: Value,
    pub at: f64,
    pub error: Option<String>,
    pub inputs: Vec<Inputs>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Taken {
    pub from: String,
    pub to: String,
    pub guard: String,
    pub taken: bool,
}

/// What a search found, a file of `python -m hilspy.fuzz --output`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Report {
    pub ecu: String,
    pub runs: u64,
    pub frames: u64,
    pub transitions: Vec<Taken>,
    pub differences: Vec<Difference>,
}

/// When and with which inputs a transition happened.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Found {
    pub at: f64,
    pub inputs: Vec<Inputs>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Explored {
    pub from: String,
    pub to: String,
    pub guard: String,
    /// Whether the state it leaves was active at all.
    #[serde(default)]
    pub was_active: bool,
    pub found: Option<Found>,
}

/// What a search in one chart found, a file of `python -m hilspy.fuzz
/// --output`: its transitions, or how its code ends the program.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct ChartReport {
    #[serde(default)]
    pub runs: u64,
    #[serde(default)]
    pub transitions: Vec<Explored>,
    pub error: Option<String>,
    #[serde(default)]
    pub inputs: Vec<Inputs>,
}

/// What a chart does unlike a report.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Failed {
    pub what: String,
}

/// The search in one chart that is on show.
#[derive(Clone, Debug, PartialEq)]
pub struct Exploration {
    pub model: String,
    /// The report as it is, and as the page reads it.
    pub report: Value,
    pub read: ChartReport,
    /// What a run of it again said.
    pub failed: Option<Vec<Failed>>,
}

type Snapshot = (System, BTreeMap<String, Chart>);

#[derive(Clone, Copy)]
pub struct Store {
    /// The version of hilspy the page is of.
    pub hilspy: RwSignal<String>,
    pub path: RwSignal<String>,
    pub system: RwSignal<System>,
    /// By model file name.
    pub charts: RwSignal<BTreeMap<String, Chart>>,
    pub networks: RwSignal<BTreeMap<String, NetworkAnswer>>,
    /// Models that could not be read.
    pub unreadable: RwSignal<BTreeMap<String, String>>,
    pub problems: Memo<BTreeMap<String, Vec<Problem>>>,
    /// What the server's C compiler says about the code of a chart, and the
    /// chart it was asked about.
    code: RwSignal<BTreeMap<String, (Chart, Vec<Problem>)>>,
    /// The ECU shown; none: all of them.
    pub ecu: RwSignal<Option<String>>,
    pub selection: RwSignal<Selection>,
    pub dirty: RwSignal<bool>,
    undo: StoredValue<Vec<(String, Snapshot)>>,
    redo: StoredValue<Vec<Snapshot>>,
    pub history: RwSignal<(usize, usize)>,

    pub status: RwSignal<Status>,
    trace: StoredValue<Trace>,
    loaded: StoredValue<Option<Trace>>,
    /// Changes whenever the trace does.
    pub version: RwSignal<u64>,
    /// The moment looked at; none: now.
    pub cursor: RwSignal<Option<f64>>,
    /// The name of the log file shown instead of a run.
    pub log_file: RwSignal<Option<String>>,

    /// What a search found, as it is and as the page reads it.
    pub report: RwSignal<Option<(Value, Report)>>,
    pub exploration: RwSignal<Option<Exploration>>,
    /// The difference of it that is on show.
    pub difference: RwSignal<Option<usize>>,
    /// What the server is doing, while it does.
    pub busy: RwSignal<Option<&'static str>>,
    /// How much of the compiler is here, while it is fetched.
    pub loading: RwSignal<Option<f64>>,
    pub panel: RwSignal<Panel>,
    pub signals_tab: RwSignal<bool>,
    pub notice: RwSignal<Option<String>>,
}

pub fn store() -> Store {
    expect_context()
}

impl Store {
    pub fn new() -> Self {
        let charts = RwSignal::new(BTreeMap::<String, Chart>::new());
        let code = RwSignal::new(BTreeMap::<String, (Chart, Vec<Problem>)>::new());
        Self {
            hilspy: RwSignal::default(),
            path: RwSignal::default(),
            system: RwSignal::default(),
            charts,
            networks: RwSignal::default(),
            unreadable: RwSignal::default(),
            problems: Memo::new(move |_| {
                charts.with(|c| {
                    code.with(|code| {
                        c.iter()
                            .map(|(k, c)| {
                                let mut found = c.check();
                                if let Some((_, p)) = code.get(k).filter(|(of, _)| of == c) {
                                    found.extend(p.iter().cloned());
                                }
                                (k.clone(), found)
                            })
                            .filter(|(_, p)| !p.is_empty())
                            .collect()
                    })
                })
            }),
            code,
            ecu: RwSignal::default(),
            selection: RwSignal::default(),
            dirty: RwSignal::default(),
            undo: StoredValue::default(),
            redo: StoredValue::default(),
            history: RwSignal::default(),
            status: RwSignal::default(),
            trace: StoredValue::new(Trace::default()),
            loaded: StoredValue::new(None),
            version: RwSignal::default(),
            cursor: RwSignal::default(),
            log_file: RwSignal::default(),
            report: RwSignal::default(),
            exploration: RwSignal::default(),
            difference: RwSignal::default(),
            busy: RwSignal::default(),
            loading: RwSignal::default(),
            panel: RwSignal::new(Panel::Timeline),
            signals_tab: RwSignal::default(),
            notice: RwSignal::default(),
        }
    }

    /// The moment the page shows.
    pub fn now(&self) -> f64 {
        self.cursor
            .get()
            .unwrap_or_else(|| self.with_trace(|t| t.end))
    }

    /// Read what is on show: the log file, or the run.
    pub fn with_trace<T>(&self, read: impl FnOnce(&Trace) -> T) -> T {
        self.version.track();
        self.loaded.with_value(|l| match l {
            Some(l) => read(l),
            None => self.trace.with_value(read),
        })
    }

    pub fn model_of(&self, ecu: &str) -> Option<String> {
        self.system
            .with(|s| ecu_of(s, ecu).map(|e| e.model.clone()))
    }

    pub fn model(&self) -> Option<String> {
        self.model_of(&self.ecu.get()?)
    }

    /// Read the chart of an ECU.
    pub fn with_chart_of<T>(&self, ecu: &str, read: impl FnOnce(&Chart) -> T) -> Option<T> {
        let model = self.model_of(ecu)?;
        self.charts.with(|c| c.get(&model).map(read))
    }

    pub fn has_chart(&self, ecu: &str) -> bool {
        self.with_chart_of(ecu, |_| ()).is_some()
    }

    /// Read the chart shown.
    pub fn with_chart<T>(&self, read: impl FnOnce(&Chart) -> T) -> Option<T> {
        self.with_chart_of(&self.ecu.get()?, read)
    }

    /// The chart shown.
    pub fn chart(&self) -> Option<Chart> {
        self.with_chart(Clone::clone)
    }

    pub fn ecu_names(&self) -> Memo<Vec<String>> {
        let system = self.system;
        Memo::new(move |_| {
            system.with(|s| {
                let references = s.compare.keys().map(|n| format!("{n}{REFERENCE_SUFFIX}"));
                let mut all: Vec<_> = s.ecus.keys().cloned().chain(references).collect();
                all.sort();
                all
            })
        })
    }

    /// Whether the chart shown is a file of its own, not a part of an FMU.
    pub fn editable(&self) -> bool {
        self.model().is_some_and(|m| is_chart(&m))
    }

    pub fn select_ecu(&self, name: Option<String>) {
        if self.ecu.get_untracked() != name {
            self.selection.set(Selection::Nothing);
            self.ecu.set(name);
        }
    }

    /// Remember what is there before a change. Changes with the same `key`
    /// (typing into one field) are undone together.
    pub fn remember(&self, key: &str) {
        let typing = self
            .undo
            .with_value(|u| !key.is_empty() && u.last().is_some_and(|(k, _)| k == key));
        if !typing {
            let now = self.snapshot();
            self.undo.update_value(|u| {
                u.push((key.to_owned(), now));
                if u.len() > 200 {
                    u.remove(0);
                }
            });
        }
        self.redo.set_value(Vec::new());
        self.changed();
    }

    fn snapshot(&self) -> Snapshot {
        (self.system.get_untracked(), self.charts.get_untracked())
    }

    fn changed(&self) {
        self.dirty.set(true);
        self.history.set((
            self.undo.with_value(Vec::len),
            self.redo.with_value(Vec::len),
        ));
    }

    /// Change the chart shown.
    pub fn edit(&self, key: &str, change: impl FnOnce(&mut Chart)) {
        let Some(model) = untrack(|| self.model()).filter(|m| is_chart(m)) else {
            return;
        };
        self.remember(&if key.is_empty() {
            String::new()
        } else {
            format!("{model} {key}")
        });
        self.change(change);
    }

    /// Change the chart shown as a part of the last undo step.
    pub fn change(&self, change: impl FnOnce(&mut Chart)) {
        if let Some(model) = untrack(|| self.model()) {
            self.charts.update(|c| {
                if let Some(c) = c.get_mut(&model) {
                    change(c);
                }
            });
        }
    }

    pub fn edit_system(&self, key: &str, change: impl FnOnce(&mut System)) {
        self.remember(key);
        self.system.update(change);
    }

    pub fn undo(&self) {
        let now = self.snapshot();
        if let Some((_, old)) = self.undo.try_update_value(Vec::pop).flatten() {
            self.redo.update_value(|r| r.push(now));
            self.restore(old);
        }
    }

    pub fn redo(&self) {
        let now = self.snapshot();
        if let Some(next) = self.redo.try_update_value(Vec::pop).flatten() {
            self.undo.update_value(|u| u.push((String::new(), now)));
            self.restore(next);
        }
    }

    fn restore(&self, (system, charts): Snapshot) {
        self.selection.set(Selection::Nothing);
        if let Some(e) = self.ecu.get_untracked() {
            if ecu_of(&system, &e).is_none() {
                self.ecu.set(None);
            }
        }
        self.system.set(system);
        self.charts.set(charts);
        self.changed();
    }

    pub fn fail(&self, message: impl ToString) {
        self.notice.set(Some(message.to_string()));
    }

    pub async fn load(self) {
        #[derive(Deserialize)]
        struct Project {
            version: String,
            path: String,
            system: Value,
            charts: BTreeMap<String, Value>,
            networks: BTreeMap<String, NetworkAnswer>,
            errors: BTreeMap<String, String>,
        }
        let p: Project = match api::get("/api/project").await {
            Ok(p) => p,
            Err(e) => return self.fail(e),
        };
        self.hilspy.set(p.version);
        self.path.set(p.path);
        match System::parse(&p.system.to_string()) {
            Ok(s) => self.system.set(s),
            Err(e) => self.fail(e),
        }
        let mut unreadable = p.errors;
        let mut charts = BTreeMap::new();
        for (model, chart) in p.charts {
            match Chart::parse(&chart.to_string()) {
                Ok(c) => {
                    charts.insert(model, c);
                }
                Err(e) => {
                    unreadable.insert(model, e);
                }
            }
        }
        self.charts.set(charts);
        self.networks.set(p.networks);
        self.unreadable.set(unreadable);
    }

    /// Load what has taken the place of the project.
    pub async fn load_other(self) {
        if self.status.with_untracked(|s| s.running) {
            self.command("/api/stop", json!({})).await;
        }
        self.select_ecu(None);
        self.undo.set_value(Vec::new());
        self.redo.set_value(Vec::new());
        self.history.set((0, 0));
        self.report.set(None);
        self.exploration.set(None);
        self.close_log();
        self.load().await;
        self.dirty.set(false);
    }

    /// Ask the server what a changed bus holds.
    pub async fn look_up(self, name: String) {
        let bus = self.system.with_untracked(|s| s.buses.get(&name).cloned());
        let Some(bus) = bus else { return };
        let answer = api::ask("/api/network", &json!({ "bus": bus })).await;
        // Typed on meanwhile: a later answer comes.
        let current = self
            .system
            .with_untracked(|s| s.buses.get(&name) == Some(&bus));
        if let (Ok(answer), true) = (answer, current) {
            self.networks.update(|n| {
                n.insert(name, answer);
            });
        }
    }

    pub async fn save(self) -> bool {
        let system = self.system.get_untracked();
        let charts: BTreeMap<_, _> = self
            .charts
            .get_untracked()
            .into_iter()
            .filter(|(m, _)| is_chart(m) && uses(&system, m))
            .collect();
        match api::post("/api/save", &json!({"system": system, "charts": charts})).await {
            Ok(()) => {
                self.dirty.set(false);
                true
            }
            Err(e) => {
                self.fail(e);
                false
            }
        }
    }

    /// Have the code of the charts compiled that changed since the last time.
    pub async fn check(self) {
        let known = self.code.get_untracked();
        let charts = self.charts.get_untracked();
        for (model, chart) in charts {
            let checked = known.get(&model).is_some_and(|(of, _)| *of == chart);
            // An FMU is built already; a chart with other problems has no C.
            if checked || !is_chart(&model) || !chart.check().is_empty() {
                continue;
            }
            let found = api::ask("/api/check", &json!({"chart": chart})).await;
            let found: Vec<Problem> = found.unwrap_or_else(|message| {
                vec![Problem {
                    kind: "chart",
                    index: 0,
                    field: "code",
                    message,
                }]
            });
            self.code.update(|c| {
                c.insert(model, (chart, found));
            });
        }
    }

    /// Save and run, unless a chart has something wrong with it.
    pub async fn run(self) {
        self.check().await;
        let system = self.system.get_untracked();
        let bad = self
            .problems
            .get_untracked()
            .into_keys()
            .find(|m| uses(&system, m));
        if let Some(m) = bad {
            self.panel.set(Panel::Problems);
            return self.fail(format!("{m} has problems: see below"));
        }
        if self.dirty.get_untracked() && !self.save().await {
            return;
        }
        let speed = match self.status.get_untracked().speed {
            s if s > 0.0 => s,
            _ => 1.0,
        };
        self.command("/api/start", json!({ "speed": speed })).await;
    }

    pub async fn command(self, path: &str, body: Value) {
        if let Err(e) = api::post(path, &body).await {
            self.fail(e);
        }
    }

    /// Take in a part of the event stream.
    pub fn receive(&self, text: &str) {
        #[derive(Deserialize)]
        struct Part {
            status: Status,
            events: Vec<Value>,
        }
        let Ok(part) = serde_json::from_str::<Part>(text) else {
            return;
        };
        let old = self.status.get_untracked();
        if part.status.run != old.run && part.status.run > 0 {
            self.trace.set_value(Trace::default());
            self.close_log();
        }
        if let (Some(e), true) = (&part.status.error, old.error != part.status.error) {
            self.fail(e);
        }
        self.status.set(part.status);
        if !part.events.is_empty() {
            self.trace.update_value(|t| {
                for e in part.events {
                    t.add(e);
                }
            });
            // A log on show stays as it is.
            if self.loaded.with_value(Option::is_none) {
                self.version.update(|v| *v += 1);
            }
        }
    }

    /// The event stream begins (again), with all that is kept of the run.
    pub fn connected(&self) {
        self.trace.set_value(Trace::default());
        self.version.update(|v| *v += 1);
    }

    /// Go back from a log file, or from a moment of the run, to now.
    pub fn close_log(&self) {
        self.loaded.set_value(None);
        self.log_file.set(None);
        self.difference.set(None);
        self.cursor.set(None);
        self.version.update(|v| *v += 1);
    }

    /// Show a log file instead of the run.
    pub fn open_log(&self, name: String, text: &str) {
        let mut trace = Trace::default();
        let bad = text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .filter(|l| !serde_json::from_str(l).is_ok_and(|v| trace.add(v)))
            .count();
        if trace.is_empty() {
            return self.fail(format!("{name} is not a log of virtual ECUs"));
        }
        if bad > 0 {
            self.fail(format!("{name}: {bad} line(s) are not of virtual ECUs"));
        }
        let end = trace.end;
        self.loaded.set_value(Some(trace));
        self.difference.set(None);
        self.log_file.set(Some(name));
        self.cursor.set(Some(end));
        self.version.update(|v| *v += 1);
    }

    /// Read a file of `python -m hilspy.fuzz --output`.
    pub fn open_report(self, name: &str, text: &str) {
        let report = serde_json::from_str(text).map_err(|e| e.to_string());
        match report {
            Ok(r) => self.take_report(r),
            Err(e) => self.fail(format!("{name}: {e}")),
        }
    }

    fn take_report(self, report: Value) {
        let read: Report = match serde_json::from_value(report.clone()) {
            Ok(r) => r,
            Err(_) => {
                return self.fail("this is no report of a system file (python -m hilspy.fuzz)")
            }
        };
        let compared = |s: &System| s.compare.contains_key(&read.ecu);
        if !self.system.with_untracked(compared) {
            return self.fail(format!("this system does not compare an ECU {}", read.ecu));
        }
        let any = !read.differences.is_empty();
        self.close_log();
        self.report.set(Some((report, read)));
        self.panel.set(Panel::Differences);
        if any {
            spawn_local(self.show_difference(0));
        }
    }

    /// Ask the server for what takes its time; one thing at a time.
    pub async fn ask_long<T: serde::de::DeserializeOwned>(
        self,
        doing: &'static str,
        path: &str,
        body: &Value,
    ) -> Result<T, String> {
        if let Some(busy) = self.busy.get_untracked() {
            return Err(format!("wait for what goes on: {busy}"));
        }
        self.busy.set(Some(doing));
        let answer = api::ask(path, body).await;
        self.busy.set(None);
        answer
    }

    /// Save what has changed; what is asked next is about the files.
    pub async fn saved(self) -> Result<(), String> {
        if self.dirty.get_untracked() && !self.save().await {
            return Err("the project cannot be saved".into());
        }
        Ok(())
    }

    /// Look for inputs with which `ecu` is not as its reference; the report.
    pub async fn search(self, ecu: String, seconds: f64, seed: u64) -> Result<Value, String> {
        self.saved().await?;
        let body = json!({"ecu": ecu, "seconds": seconds, "seed": seed});
        let report: Value = self.ask_long("Searching…", "/api/fuzz", &body).await?;
        self.take_report(report.clone());
        Ok(report)
    }

    fn chart_named(&self, model: &str) -> Result<Chart, String> {
        let chart = self.charts.with_untracked(|c| c.get(model).cloned());
        chart.ok_or_else(|| format!("there is no chart {model}"))
    }

    /// Look for inputs that make each transition of a chart happen.
    pub async fn explore(self, model: String, search: Value) -> Result<Value, String> {
        let chart = self.chart_named(&model)?;
        let body = json!({"chart": chart, "search": search});
        let report: Value = self.ask_long("Searching…", "/api/explore", &body).await?;
        self.show_exploration(model, report.clone())?;
        Ok(report)
    }

    /// Run the inputs of a report of `explore` again.
    pub async fn replay_chart(self, model: String, report: Value) -> Result<Value, String> {
        let chart = self.chart_named(&model)?;
        let body = json!({"chart": chart, "report": report});
        let doing = "Running it again…";
        let answer: Value = self.ask_long(doing, "/api/replay_chart", &body).await?;
        self.show_exploration(model, report)?;
        // Or inputs, if the program did not survive them.
        let failed = match answer["error"].as_str() {
            Some(e) => vec![Failed { what: e.to_owned() }],
            None => serde_json::from_value(answer["failed"].clone()).unwrap_or_default(),
        };
        self.exploration.update(|e| {
            if let Some(e) = e {
                e.failed = Some(failed);
            }
        });
        Ok(answer)
    }

    /// Show a report of one chart.
    pub fn show_exploration(&self, model: String, report: Value) -> Result<(), String> {
        let read = serde_json::from_value::<ChartReport>(report.clone()).ok();
        let read = read.filter(|r| r.error.is_some() || report["transitions"].is_array());
        let read = read.ok_or("this is no report of a chart (python -m hilspy.fuzz)")?;
        self.exploration.set(Some(Exploration {
            model,
            report,
            read,
            failed: None,
        }));
        self.panel.set(Panel::Fuzzing);
        Ok(())
    }

    /// Run the inputs of a difference again and show it at its moment.
    pub async fn show_difference(self, index: usize) {
        #[derive(Deserialize)]
        struct Answer {
            trace: String,
            failed: Vec<Value>,
        }
        let Some((report, read)) = self.report.get_untracked() else {
            return;
        };
        if self.busy.get_untracked().is_some() || self.saved().await.is_err() {
            return;
        }
        let body = json!({"ecu": read.ecu, "difference": report["differences"][index]});
        let doing = "Running it again…";
        let answer: Answer = match self.ask_long(doing, "/api/replay", &body).await {
            Ok(a) => a,
            Err(e) => return self.fail(e),
        };
        self.open_log(format!("difference {}", index + 1), &answer.trace);
        self.difference.set(Some(index));
        self.cursor.set(Some(read.differences[index].at));
        self.select_ecu(Some(format!("{}{REFERENCE_SUFFIX}", read.ecu)));
        if answer.failed.is_empty() {
            self.fail("There is no difference with these inputs any more");
        }
    }

    /// The name that a value table has for a number, and the unit.
    pub fn named(
        &self,
        message: &str,
        signal: &str,
        v: &Value,
    ) -> Option<(Option<String>, String)> {
        self.networks.with(|n| {
            let networks = n.values().filter_map(|n| n.network.as_ref());
            let s = networks
                .flat_map(|n| &n.messages)
                .find(|m| m.name == message)?
                .signals
                .iter()
                .find(|s| s.name == signal)?;
            let value = v.as_i64();
            let choice = s.choices.iter().find(|c| Some(c.value) == value);
            Some((choice.map(|c| c.name.clone()), s.unit.clone()))
        })
    }

    /// The value of a signal (`Message.Signal`) with its name, if it has one.
    pub fn show_signal(&self, signal: &str, v: &Value) -> String {
        let named = signal
            .split_once('.')
            .and_then(|(m, s)| self.named(m, s, v)?.0);
        match named {
            Some(name) => format!("{name} ({})", show(signal, v)),
            None => show(signal, v),
        }
    }

    /// Networks the ECU is connected to.
    pub fn networks_of(&self, ecu: &str) -> Vec<Network> {
        let buses: Vec<String> = self.system.with(|s| {
            s.ecus
                .get(own_name(ecu))
                .map(|e| s.buses_of(e).into_iter().map(Into::into).collect())
                .unwrap_or_default()
        });
        self.networks.with(|n| {
            buses
                .iter()
                .filter_map(|b| n.get(b)?.network.clone())
                .collect()
        })
    }

    /// Go to the state or transition a problem or log entry is about.
    pub fn go_to_transition(&self, ecu: &str, message: &str) {
        self.select_ecu(Some(ecu.to_owned()));
        let (Some(event), Some(chart)) =
            (hilspy_chart::parse_event(message), untrack(|| self.chart()))
        else {
            return;
        };
        // The chart may have changed since.
        if chart
            .transitions
            .get(event.transition)
            .is_some_and(|t| t.from == event.from && t.to == event.to)
        {
            self.selection.set(Selection::Transition(event.transition));
        }
    }
}

/// The ECU whose place in the network one has: a reference has its ECU's.
pub fn own_name(name: &str) -> &str {
    name.strip_suffix(REFERENCE_SUFFIX).unwrap_or(name)
}

/// An ECU, or the reference of one by its name in the trace.
pub fn ecu_of<'a>(system: &'a System, name: &str) -> Option<&'a Ecu> {
    let reference = || {
        let of = name.strip_suffix(REFERENCE_SUFFIX)?;
        Some(&system.compare.get(of)?.reference)
    };
    system.ecus.get(name).or_else(reference)
}

/// Whether a model is one of the system's.
fn uses(system: &System, model: &str) -> bool {
    let references = system.compare.values().map(|c| &c.reference);
    system
        .ecus
        .values()
        .chain(references)
        .any(|e| e.model == model)
}

/// The variable of a chart for a signal of a bus.
pub fn variable_of(message: &str, s: &BusSignal, causality: Causality) -> Variable {
    Variable {
        name: format!("{message}.{}", s.name),
        causality,
        ty: if !s.choices.is_empty() {
            Type::Enumeration
        } else if s.bits == 1 {
            Type::Boolean
        } else if s.integer {
            Type::Int32
        } else {
            Type::Float64
        },
        items: s.choices.clone(),
        unit: s.unit.clone(),
        description: s.comment.clone(),
        ..Variable::default()
    }
}

/// A name nobody has: `base`, `base2`, ...
pub fn fresh(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_owned();
    }
    (2..)
        .map(|n| format!("{base}{n}"))
        .find(|n| !taken(n))
        .unwrap_or_default()
}

/// Rename state `i` everywhere in the chart.
pub fn rename_state(chart: &mut Chart, i: usize, name: &str) {
    let old = std::mem::replace(&mut chart.states[i].id, name.to_owned());
    if old.is_empty() || chart.states.iter().any(|s| s.id == old) {
        // Another state has the old name: references may mean that one.
        return;
    }
    let fix = |r: &mut Option<String>| {
        if r.as_deref() == Some(old.as_str()) {
            *r = Some(name.to_owned());
        }
    };
    fix(&mut chart.initial);
    let calls = (format!("active({old})"), format!("active({name})"));
    let code = |c: &mut String| *c = c.replace(&calls.0, &calls.1);
    for s in &mut chart.states {
        fix(&mut s.parent);
        fix(&mut s.initial);
        code(&mut s.entry);
        code(&mut s.during);
        code(&mut s.exit);
    }
    for t in &mut chart.transitions {
        for end in [&mut t.from, &mut t.to] {
            if *end == old {
                name.clone_into(end);
            }
        }
        code(&mut t.guard);
        code(&mut t.action);
    }
}

/// Remove state `i` with everything inside it and every transition of it.
pub fn remove_state(chart: &mut Chart, i: usize) {
    let gone: Vec<String> = (0..chart.states.len())
        .filter(|&s| geometry::within(chart, s, i))
        .map(|s| chart.states[s].id.clone())
        .collect();
    chart.states.retain(|s| !gone.contains(&s.id));
    chart
        .transitions
        .retain(|t| !gone.contains(&t.from) && !gone.contains(&t.to));
    fix_initials(chart);
}

/// Move state `i` into `parent`.
pub fn reparent(chart: &mut Chart, i: usize, parent: Option<String>) {
    if chart.states[i].parent != parent {
        chart.states[i].parent = parent;
        fix_initials(chart);
    }
}

/// Every state with children (and the chart) has an initial one, unless it
/// is parallel.
pub fn fix_initials(chart: &mut Chart) {
    let children: Vec<(Option<String>, String)> = chart
        .states
        .iter()
        .map(|s| (s.parent.clone(), s.id.clone()))
        .collect();
    let fixed = |of: Option<&str>, parallel: bool, initial: &Option<String>| {
        if parallel {
            return None;
        }
        let mut mine = children.iter().filter(|(p, _)| p.as_deref() == of);
        let keep = initial
            .as_ref()
            .filter(|i| mine.clone().any(|(_, c)| c == *i));
        keep.cloned()
            .or_else(|| mine.next().map(|(_, c)| c.clone()))
    };
    chart.initial = fixed(None, chart.parallel, &chart.initial);
    for s in &mut chart.states {
        s.initial = fixed(Some(&s.id), s.parallel, &s.initial);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chart() -> Chart {
        Chart::parse(
            &json!({"name": "C", "step": 1, "initial": "A",
                "states": [{"id": "A", "initial": "B"}, {"id": "B", "parent": "A"},
                           {"id": "C", "entry": ""}, {"id": "D", "parent": "A"}],
                "transitions": [{"from": "B", "to": "C", "guard": "active(B)"},
                                {"from": "C", "to": "C"}]})
            .to_string(),
        )
        .unwrap()
    }

    #[test]
    fn renaming_keeps_the_chart_sound() {
        let mut c = chart();
        assert_eq!(c.check(), []);
        rename_state(&mut c, 1, "Bee");
        rename_state(&mut c, 0, "Aye");
        assert_eq!(c.check(), []);
        assert_eq!(c.transitions[0].guard, "active(Bee)");
        assert_eq!(c.initial.as_deref(), Some("Aye"));
    }

    #[test]
    fn removing_and_moving_keep_initial_states() {
        let mut c = chart();
        remove_state(&mut c, 1);
        assert_eq!(c.check(), []);
        assert_eq!(c.states[0].initial.as_deref(), Some("D"));
        assert_eq!(c.transitions.len(), 1);
        reparent(&mut c, 2, None);
        assert_eq!((c.states[0].initial.as_deref(), c.check().len()), (None, 0));
        remove_state(&mut c, 0);
        assert_eq!(c.initial.as_deref(), Some("C"));
    }
}
