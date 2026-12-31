//! A chart alone: how each of its transitions happens.

use std::fs::File;
use std::path::Path;

use hilspy_chart::{Causality, Chart, Logging};
use serde::Deserialize;
use serde_json::json;

use super::watch::{index, note_cover, Watch};
use super::{
    look_for, shorten, Change, Current, Event, Found, Input, Inputs, Search, Seen, Set, Subject,
    MAP,
};
use crate::ecu::build::{build_covered, COVER};
use crate::ecu::config;
use crate::ecu::fmu::{Cover, Fmu};
use crate::error::Result;

/// Runs the chart; its transitions are the goals.
struct Runner {
    fmu: Fmu,
    cover: Option<Cover>,
    inputs: Inputs,
    /// Their places in the FMU.
    places: Vec<usize>,
    watch: Watch,
    current: Current,
    runs: u64,
    thorough: bool,
}

impl Runner {
    fn new(chart: &Chart, search: &Search, current: &Path) -> Result<Self> {
        let work = tempfile::tempdir()?;
        let file = work.path().join("chart.fmu");
        build_covered(chart, &file)?;
        let fmu = Fmu::load(&file, &chart.name, &Logging::All(true))?;
        let numbers = chart.numbers();
        let mut inputs = Vec::new();
        let mut places = Vec::new();
        for v in &chart.variables {
            if v.causality == Causality::Input {
                let i = index(&fmu, &v.name)?;
                let range = search.ranges.get(&v.name).copied();
                inputs.push(Input::new(fmu.variables[i].clone(), &numbers, range, None)?);
                places.push(i);
            }
        }
        Ok(Self {
            inputs: Inputs::new(inputs, chart, search, chart.step)?,
            places,
            watch: Watch::new(chart, &fmu)?,
            current: Current(File::create(current)?),
            runs: 0,
            thorough: search.thorough,
            cover: fmu.cover(),
            fmu,
        })
    }
}

impl Subject for Runner {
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
        self.fmu.reset()?;
        self.fmu.initialize(&[])?;
        self.fmu.take_log();
        let mut events = Vec::new();
        let mut last = self.watch.begin();
        let mut done = 0;
        self.watch.look(&self.fmu, &mut last, seen)?;
        'run: for (n, change) in changes.iter().enumerate() {
            if let Some((i, value)) = &change.set {
                self.fmu.set(self.places[*i], value)?;
            }
            for _ in 0..change.steps {
                let step = self.inputs.step;
                self.fmu.step(f64::from(done) * step, step)?;
                done += 1;
                for entry in self.fmu.take_log() {
                    let k = self.watch.transition(&entry.message, &mut last, seen);
                    if let Some(k) = k {
                        events.push(Event {
                            goal: k,
                            steps: done,
                            change: n,
                        });
                        if until == Some(k) {
                            break 'run;
                        }
                    }
                }
                self.watch.look(&self.fmu, &mut last, seen)?;
            }
        }
        note_cover(&mut self.cover, seen);
        Ok(events)
    }

    fn is_complete(&self, found: &Found) -> bool {
        !self.thorough && found.len() == self.watch.taken.len()
    }
}

/// Look for inputs that make each transition of `chart` happen: a JSON
/// object with the `runs` made and, for each of the `transitions`, its
/// `from`, `to` and `guard`, whether its source `was_active`, and `found`:
/// `at` which time it happened (seconds) with which `inputs`, the shortest
/// way there that was found, or `null`.
///
/// The chart runs in this process: its code can end it, or never return. So
/// before each run its inputs are written to the file `current`.
pub fn explore(chart: &Chart, search: &Search, current: &Path) -> Result<String> {
    let mut runner = Runner::new(chart, search, current)?;
    let (mut all, _) = look_for(&mut runner, search, Vec::new())?;
    let runs = runner.runs;
    let mut transitions = Vec::new();
    for (k, t) in chart.transitions.iter().enumerate() {
        let mut found = serde_json::Value::Null;
        if let Some(changes) = all.remove(&k) {
            let changes = shorten(&mut runner, k, changes, None)?;
            let events = runner.run(&changes, Some(k), &mut Seen(&mut vec![0; MAP + COVER]))?;
            let at = events.last().map_or(0, |e| e.steps);
            found = json!({
                "at": runner.inputs.seconds(at),
                "inputs": runner.inputs.show(&changes),
            });
        }
        let from = chart.states.iter().position(|s| s.id == t.from);
        transitions.push(json!({
            "from": t.from,
            "to": t.to,
            "guard": t.guard,
            "was_active": from.is_some_and(|s| runner.watch.active[s]),
            "found": found,
        }));
    }
    Ok(json!({"runs": runs, "transitions": transitions}).to_string())
}

/// What [`replay`] reads of a report: of [`explore`], or of a run that the
/// program did not survive.
#[derive(Debug, Deserialize)]
struct Report {
    inputs: Option<Vec<Set>>,
    until: Option<f64>,
    #[serde(default)]
    transitions: Vec<Recorded>,
}

#[derive(Debug, Deserialize)]
struct Recorded {
    from: String,
    to: String,
    found: Option<Way>,
    /// Written by hand: these inputs must not lead to it.
    #[serde(default)]
    never: bool,
}

#[derive(Debug, Deserialize)]
struct Way {
    at: f64,
    inputs: Vec<Set>,
}

/// Run `chart` again with the inputs of a `report` (JSON) of [`explore`]: a
/// JSON object with the number of runs `replayed` and what `failed`, each
/// with `what` is wrong and the `inputs`. Each transition found must happen
/// at the same time again, or not at all if `never` is set at it; inputs that
/// crashed the chart (`inputs`, `until`) must not. For that, `current` is as
/// in [`explore`].
pub fn replay(chart: &Chart, report: &str, current: &Path) -> Result<String> {
    let report: Report = serde_json::from_str(report).map_err(|e| config("the report", e))?;
    let mut runner = Runner::new(chart, &Search::default(), current)?;
    let mut map = vec![0; MAP + COVER];
    if let Some(inputs) = &report.inputs {
        let last = inputs.last().map_or(0.0, |s| s.at);
        let changes = runner
            .inputs
            .read(inputs, report.until.unwrap_or(last + chart.step))?;
        runner.run(&changes, None, &mut Seen(&mut map))?;
    }
    let mut failed = Vec::new();
    for t in &report.transitions {
        let Some(found) = &t.found else {
            continue;
        };
        let (from, to) = (&t.from, &t.to);
        let mut fail = |what: String, inputs: &serde_json::Value| {
            failed.push(json!({"what": format!("{from} -> {to}: {what}"), "inputs": inputs}));
        };
        let changes = runner.inputs.read(&found.inputs, found.at)?;
        let shown = runner.inputs.show(&changes);
        // A state of another name is not a transition that went away.
        if let Some(name) = [from, to]
            .into_iter()
            .find(|name| !chart.states.iter().any(|s| s.id == **name))
        {
            fail(format!("the chart has no state {name}"), &shown);
            continue;
        }
        let taken = runner.run(&changes, None, &mut Seen(&mut map))?;
        let times: Vec<f64> = taken
            .iter()
            .filter(|e| {
                let t = &chart.transitions[e.goal];
                t.from == *from && t.to == *to
            })
            .map(|e| runner.inputs.seconds(e.steps))
            .collect();
        let same = |at: &f64| (at - found.at).abs() < chart.step / 2.0;
        if t.never {
            if let Some(at) = times.first() {
                fail(format!("taken at {at} s, but never may be"), &shown);
            }
        } else if !times.iter().any(same) {
            let instead = match times.last() {
                Some(at) => format!(", but at {at} s"),
                None => String::new(),
            };
            fail(format!("not taken at {} s{instead}", found.at), &shown);
        }
    }
    if runner.runs == 0 && failed.is_empty() {
        return Err(config("the report", "it has no inputs to replay"));
    }
    Ok(json!({"replayed": runner.runs, "failed": failed}).to_string())
}
