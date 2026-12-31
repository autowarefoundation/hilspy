//! What the page holds: the project being edited and the run being watched.

use std::collections::BTreeMap;

use hilspy_chart::{
    is_chart, Causality, Chart, Network, Problem, Signal as BusSignal, System, Type, Variable,
};
use leptos::prelude::*;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api;
use crate::geometry;
use crate::trace::Trace;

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
}

type Snapshot = (System, BTreeMap<String, Chart>);

#[derive(Clone, Copy)]
pub struct Store {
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
            .with(|s| s.ecus.get(ecu).map(|e| e.model.clone()))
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
        Memo::new(move |_| system.with(|s| s.ecus.keys().cloned().collect()))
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
            if !system.ecus.contains_key(&e) {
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

    pub async fn save(self) -> bool {
        let system = self.system.get_untracked();
        let charts: BTreeMap<_, _> = self
            .charts
            .get_untracked()
            .into_iter()
            .filter(|(m, _)| is_chart(m) && system.ecus.values().any(|e| e.model == *m))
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
            .find(|m| system.ecus.values().any(|e| e.model == *m));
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
        self.log_file.set(Some(name));
        self.cursor.set(Some(end));
        self.version.update(|v| *v += 1);
    }

    /// Networks the ECU is connected to.
    pub fn networks_of(&self, ecu: &str) -> Vec<Network> {
        let buses: Vec<String> = self.system.with(|s| {
            s.ecus
                .get(ecu)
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
