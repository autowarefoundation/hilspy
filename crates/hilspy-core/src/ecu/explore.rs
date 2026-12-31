//! Looking for inputs that make each transition of a state chart happen.
//!
//! The search is a fuzzer's, [`libafl`]'s: it keeps the inputs that did
//! something new and changes them further, so what reached a state is where
//! the search for the way out of it begins. Its mutations are of bytes; here
//! is only what the bytes mean ([`Inputs::decode`]) and what counts as new
//! ([`Runner`]): a transition, the one after another, an active state, a
//! new magnitude of a variable. The values and times to try first are the
//! numbers written in the chart ([`Chart::numbers`]).

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Seek, Write};
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use hilspy_chart::{parse_event, region_name, Causality, Chart, Logging, Type, NO_STATE};
use libafl::corpus::{CorpusId, InMemoryCorpus};
use libafl::events::NopEventManager;
use libafl::executors::{Executor, ExitKind, HasObservers};
use libafl::feedbacks::{ConstFeedback, MaxMapFeedback};
use libafl::inputs::{BytesInput, HasTargetBytes};
use libafl::mutators::{havoc_mutations, HavocScheduledMutator, MutationResult, Mutator};
use libafl::observers::{CanTrack, ExplicitTracking, HitcountsMapObserver, StdMapObserver};
use libafl::schedulers::{IndexesLenTimeMinimizerScheduler, QueueScheduler};
use libafl::stages::StdMutationalStage;
use libafl::state::{HasMaxSize, HasRand, StdState};
use libafl::{Evaluator, Fuzzer, StdFuzzer};
use libafl_bolts::rands::{Rand, StdRand};
use libafl_bolts::tuples::{tuple_list, RefIndexable};
use libafl_bolts::{AsSlice, Named};
use serde::Deserialize;
use serde_json::{json, Map};

use super::build::{build_covered, COVER};
use super::config;
use super::fmu::{Cover, Fmu};
use crate::error::{Error, Result};
use crate::value::{from_json, to_json, Value};

/// Bytes of a [`Change`], and the most changes of a run.
const CHANGE: usize = 5;
const MAX_CHANGES: usize = 64;
/// Size of the map of what a run did, less where the code has been; what does
/// not fit shares places.
const MAP: usize = 1 << 13;

/// How to search; as JSON, all optional.
#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Search {
    /// Seconds on the wall clock, at most.
    pub seconds: f64,
    /// Runs of the chart, at most.
    pub runs: Option<u64>,
    pub seed: u64,
    /// Go on when all transitions are found, for code that crashes.
    pub thorough: bool,
    /// Simulated seconds of one run, at most.
    pub length: f64,
    /// The lowest and highest value of an input.
    pub ranges: BTreeMap<String, (f64, f64)>,
}

impl Default for Search {
    fn default() -> Self {
        Self {
            seconds: 10.0,
            runs: None,
            seed: 0,
            thorough: false,
            length: 60.0,
            ranges: BTreeMap::new(),
        }
    }
}

impl Search {
    pub fn parse(json: &str) -> Result<Self> {
        let s: Self = serde_json::from_str(json).map_err(|e| config("the search", e))?;
        let positive = |x: f64| x.is_finite() && x > 0.0;
        if !positive(s.seconds) || !positive(s.length) {
            return Err(config("the search", "its times are above 0 seconds"));
        }
        Ok(s)
    }
}

/// An input gets a value, or none does, and the chart runs some steps.
#[derive(Clone, Debug, PartialEq)]
struct Change {
    set: Option<(usize, Value)>,
    steps: u32,
}

struct Input {
    name: String,
    ty: Type,
    /// Its place in the FMU.
    variable: usize,
    range: (f64, f64),
    /// The values written in the chart, and those near them; the simplest
    /// first.
    values: Vec<f64>,
    near: Vec<f64>,
}

struct Inputs {
    all: Vec<Input>,
    /// The numbers of steps to try first.
    steps: Vec<u32>,
    max_steps: u32,
}

impl Inputs {
    fn new(chart: &Chart, fmu: &Fmu, search: &Search) -> Result<Self> {
        let numbers = chart.numbers();
        let is_input = |v: &&hilspy_chart::Variable| v.causality == Causality::Input;
        for name in search.ranges.keys() {
            if !chart
                .variables
                .iter()
                .filter(is_input)
                .any(|v| v.name == *name)
            {
                return Err(config("range", format!("the chart has no input {name}")));
            }
        }
        let all = chart.variables.iter().filter(is_input).map(|v| {
            let range = search.ranges.get(&v.name).copied();
            let is_int = v.ty == Type::Int32;
            let (mut values, mut near) = match v.ty {
                Type::Boolean => (vec![0.0, 1.0], vec![]),
                Type::Enumeration => (v.items.iter().map(|i| i.value as f64).collect(), vec![]),
                // At a limit, and on either side of it.
                Type::Float64 | Type::Int32 => {
                    let limits = range.iter().flat_map(|(low, high)| [*low, *high]);
                    let values: Vec<f64> = limits.chain(numbers.iter().copied()).collect();
                    let near = values.iter().flat_map(|n| {
                        let part = if is_int { 1.0 } else { n.abs() * 0.01 };
                        [n + 1.0, n - 1.0, n + part, n - part, -n]
                    });
                    (
                        values.iter().copied().chain([0.0]).collect(),
                        near.collect(),
                    )
                }
            };
            let largest = values.iter().fold(1.0f64, |a, x| a.max(x.abs()));
            let (low, high) = range.unwrap_or((-2.0 * largest, 2.0 * largest));
            for all in [&mut values, &mut near] {
                if is_int {
                    all.iter_mut().for_each(|x| *x = x.round());
                    all.retain(|x| (i32::MIN.into()..=i32::MAX.into()).contains(x));
                }
                all.retain(|x| range.is_none() || (low..=high).contains(x));
                all.sort_by(|a, b| {
                    (*a < 0.0, a.abs())
                        .partial_cmp(&(*b < 0.0, b.abs()))
                        .expect("finite")
                });
                all.dedup();
            }
            if near.is_empty() {
                near.clone_from(&values);
            }
            if values.is_empty() {
                return Err(config(
                    "range",
                    format!("{} has no value from {low} to {high}", v.name),
                ));
            }
            Ok(Input {
                name: v.name.clone(),
                ty: v.ty,
                variable: index(fmu, &v.name)?,
                range: (low, high),
                values,
                near,
            })
        });
        let all = all.collect::<Result<_>>()?;
        let max_steps = (search.length / chart.step).ceil().min(1e9) as u32;
        // A time written in the chart, and a little more.
        let mut steps: Vec<u32> = numbers
            .iter()
            .map(|n| (n / chart.step).ceil() + 2.0)
            .filter(|n| *n < max_steps.into())
            .map(|n| n as u32)
            .chain([0, 1, 2])
            .collect();
        steps.sort_unstable();
        steps.dedup();
        Ok(Self {
            all,
            steps,
            max_steps,
        })
    }

    /// What the bytes of the fuzzer mean. Any bytes mean something, and a
    /// change of one byte changes one thing: which input, its value, or how
    /// long it stays.
    fn decode(&self, bytes: &[u8]) -> Vec<Change> {
        let mut left = self.max_steps;
        let mut changes = Vec::new();
        for c in bytes.as_chunks::<CHANGE>().0.iter().take(MAX_CHANGES) {
            // One more than there are: only time passes.
            let n = usize::from(u16::from_be_bytes([c[0], c[1]])) % (self.all.len() + 1);
            let set = self.all.get(n).map(|i| (n, i.value(c[2], c[3])));
            let steps = match c[4] {
                n @ 128.. => u32::from(n - 128),
                n => self.steps[usize::from(n) % self.steps.len()],
            };
            let steps = steps.min(left);
            left -= steps;
            changes.push(Change { set, steps });
        }
        // The last values count for at least one step.
        if left > 0 {
            changes.push(Change {
                set: None,
                steps: 1,
            });
        }
        changes
    }

    /// The changes as `[{"at": seconds, "set": {input: value}}]`.
    fn show(&self, fmu: &Fmu, step: f64, changes: &[Change]) -> Vec<serde_json::Value> {
        let mut shown: Vec<(u32, Map<String, serde_json::Value>)> = Vec::new();
        let mut last = BTreeMap::new();
        let mut at = 0;
        for c in changes {
            if let Some((i, value)) = &c.set {
                if last.insert(i, value) != Some(value) {
                    if shown.last().is_none_or(|(t, _)| *t != at) {
                        shown.push((at, Map::new()));
                    }
                    let input = &self.all[*i];
                    let value = to_json(&fmu.variables[input.variable].show(value));
                    let now = &mut shown.last_mut().expect("pushed above").1;
                    now.insert(input.name.clone(), value);
                }
            }
            at += c.steps;
        }
        let show = |(at, set)| json!({"at": seconds(at, step), "set": set});
        shown.into_iter().map(show).collect()
    }
}

impl Input {
    /// The value two bytes stand for: often one written in the chart, or
    /// near one, or anything between the limits.
    fn value(&self, kind: u8, n: u8) -> Value {
        let n = usize::from(n);
        self.convert(match (self.ty, kind) {
            (Type::Float64 | Type::Int32, 128..) => {
                let part = (f64::from(kind - 128) * 256.0 + n as f64) / 32767.0;
                self.range.0 + (self.range.1 - self.range.0) * part
            }
            (_, 64..) => self.near[(usize::from(kind) * 256 + n) % self.near.len()],
            _ => self.values[(usize::from(kind) * 256 + n) % self.values.len()],
        })
    }

    fn convert(&self, x: f64) -> Value {
        match self.ty {
            Type::Float64 => Value::Float(x),
            Type::Int32 => {
                let (low, high) = (self.range.0.ceil(), self.range.1.floor());
                Value::Int(x.round().max(low).min(high) as i32 as i64)
            }
            Type::Boolean => Value::Bool(x != 0.0),
            Type::Enumeration => Value::Int(x as i64),
        }
    }
}

/// Without the noise of the multiplication: 0.07, not 0.07000000000000001.
fn seconds(steps: u32, step: f64) -> f64 {
    (f64::from(steps) * step * 1e9).round() / 1e9
}

fn index(fmu: &Fmu, name: &str) -> Result<usize> {
    let i = fmu.variables.iter().position(|v| v.name == name);
    i.ok_or_else(|| Error::NotFound(format!("the FMU has no variable {name}")))
}

/// What a run did, for the fuzzer.
struct Seen<'a>(&'a mut [u8]);

impl Seen<'_> {
    /// `n` of `kind` happened, once more.
    fn note(&mut self, kind: usize, n: usize) {
        // Each kind has a quarter.
        let place = &mut self.0[kind * MAP / 4 + n % (MAP / 4)];
        *place = place.saturating_add(1);
    }
}

/// Runs the chart from its start with the changes given.
struct Runner {
    fmu: Fmu,
    cover: Option<Cover>,
    inputs: Inputs,
    step: f64,
    transitions: usize,
    /// The regions' variables; and of each state, its region (as a place in
    /// `regions`) and its value there, or its parent, which is parallel.
    regions: Vec<usize>,
    places: Vec<Place>,
    /// The chart's own variables.
    watched: Vec<usize>,
    /// The changes being run, as JSON, for when the process does not survive
    /// them.
    current: File,
    runs: u64,
    /// By state: whether it was ever active; by transition: the first
    /// changes that led to it.
    active: Vec<bool>,
    found: Vec<Option<Vec<Change>>>,
}

#[derive(Clone, Copy)]
enum Place {
    Region(usize, i64),
    /// Active whenever its parent is; `None`: always.
    With(Option<usize>),
}

impl Runner {
    fn new(chart: &Chart, search: &Search, current: &Path) -> Result<Self> {
        let work = tempfile::tempdir()?;
        let file = work.path().join("chart.fmu");
        build_covered(chart, &file)?;
        let fmu = Fmu::load(&file, &chart.name, &Logging::All(true))?;
        let inputs = Inputs::new(chart, &fmu, search)?;
        let mut regions = Vec::new();
        let mut places = Vec::new();
        for s in &chart.states {
            let parent = s.parent.as_deref();
            let name = region_name(parent);
            let at = chart
                .states
                .iter()
                .position(|p| Some(p.id.as_str()) == parent);
            // A parallel state has no region: all inside are active.
            let Ok(variable) = index(&fmu, &name) else {
                places.push(Place::With(at));
                continue;
            };
            let known = regions.iter().position(|r| *r == variable);
            let region = known.unwrap_or_else(|| {
                regions.push(variable);
                regions.len() - 1
            });
            let items = &fmu.variables[variable].items;
            let item = items.iter().find(|i| i.name == s.id && i.name != NO_STATE);
            places.push(Place::Region(region, item.map_or(0, |i| i.value)));
        }
        let own = |v: &&hilspy_chart::Variable| !v.causality.is_settable();
        let watched = chart.variables.iter().filter(own);
        let watched = watched
            .map(|v| index(&fmu, &v.name))
            .collect::<Result<_>>()?;
        Ok(Self {
            inputs,
            step: chart.step,
            transitions: chart.transitions.len(),
            regions,
            watched,
            current: File::create(current)?,
            runs: 0,
            active: vec![false; places.len()],
            places,
            found: vec![None; chart.transitions.len()],
            cover: fmu.cover(),
            fmu,
        })
    }

    fn is_active(&self, state: usize, regions: &[i64]) -> bool {
        match self.places[state] {
            Place::Region(r, value) => regions[r] == value,
            Place::With(parent) => parent.is_none_or(|p| self.is_active(p, regions)),
        }
    }

    /// Run the chart; the transitions it took, with the steps run and the
    /// changes made until then. `until` stops it at that transition.
    fn run(
        &mut self,
        changes: &[Change],
        until: Option<usize>,
        seen: &mut Seen,
    ) -> Result<Vec<(usize, u32, usize)>> {
        self.runs += 1;
        let shown = self.inputs.show(&self.fmu, self.step, changes);
        let line = serde_json::to_vec(&json!({
            "run": self.runs,
            "inputs": shown,
            "until": seconds(changes.iter().map(|c| c.steps).sum(), self.step),
        }));
        let line = line.unwrap_or_default();
        self.current.rewind()?;
        self.current.write_all(&line)?;
        self.current.set_len(line.len() as u64)?;

        self.fmu.reset()?;
        self.fmu.initialize(&[])?;
        self.fmu.take_log();
        let mut taken = Vec::new();
        let mut before = vec![-1; self.regions.len()];
        let mut magnitudes = vec![i32::MIN; self.watched.len()];
        let mut done = 0;
        self.look(&mut before, &mut magnitudes, seen)?;
        for (n, change) in changes.iter().enumerate() {
            if let Some((i, value)) = &change.set {
                self.fmu.set(self.inputs.all[*i].variable, value)?;
            }
            for _ in 0..change.steps {
                self.fmu.step(f64::from(done) * self.step, self.step)?;
                done += 1;
                for entry in self.fmu.take_log() {
                    let Some(e) = parse_event(&entry.message) else {
                        continue;
                    };
                    let k = e.transition;
                    let last = taken.last().map_or(self.transitions, |(k, _, _)| *k);
                    seen.note(0, k);
                    seen.note(1, last * self.transitions + k);
                    taken.push((k, done, n));
                    if until == Some(k) {
                        return Ok(taken);
                    }
                }
                self.look(&mut before, &mut magnitudes, seen)?;
            }
        }
        Ok(taken)
    }

    /// Note which states are active and how large the variables are, where
    /// that changed.
    fn look(
        &mut self,
        regions: &mut Vec<i64>,
        magnitudes: &mut [i32],
        seen: &mut Seen,
    ) -> Result<()> {
        let mut now = Vec::with_capacity(regions.len());
        for r in &self.regions {
            now.push(self.fmu.get(*r)?.as_i64().unwrap_or(0));
        }
        if now != *regions {
            *regions = now;
            for s in 0..self.places.len() {
                if self.is_active(s, regions) {
                    self.active[s] = true;
                    seen.note(2, s);
                }
            }
        }
        for (i, (v, last)) in self.watched.iter().zip(magnitudes).enumerate() {
            let x = self.fmu.get(*v)?.as_f64().unwrap_or(0.0);
            // Small numbers one by one (counters, phases), others by size.
            let size = if x.fract() == 0.0 && x.abs() < 16.0 {
                x as i32
            } else {
                let size = x.abs().log2().clamp(-8.0, 38.0) as i32 + 9;
                16 * x.signum() as i32 + size * x.signum() as i32
            };
            if size != *last {
                *last = size;
                seen.note(3, i * 128 + (size + 64) as usize);
            }
        }
        Ok(())
    }

    /// Fewer, shorter and simpler changes that lead to transition `k` too.
    fn shorten(&mut self, k: usize, mut changes: Vec<Change>) -> Result<Vec<Change>> {
        let mut map = vec![0; MAP];
        let mut works = |r: &mut Self, c: &[Change]| -> Result<bool> {
            let taken = r.run(c, Some(k), &mut Seen(&mut map))?;
            Ok(taken.last().is_some_and(|t| t.0 == k))
        };
        // Leave out many, then few.
        let mut size = changes.len().div_ceil(2);
        while size > 0 {
            let mut at = 0;
            while at < changes.len() {
                let mut fewer = changes.clone();
                fewer.drain(at..(at + size).min(changes.len()));
                if works(self, &fewer)? {
                    changes = fewer;
                } else {
                    at += size;
                }
            }
            size /= 2;
        }
        for i in 0..changes.len() {
            // Only the time of it.
            let mut other = changes.clone();
            other[i].set = None;
            if works(self, &other)? {
                changes = other;
            } else if let Some((input, value)) = changes[i].set.clone() {
                let input_of = &self.inputs.all[input];
                let all = input_of.values.iter().chain(&input_of.near);
                let all: Vec<Value> = all.map(|x| input_of.convert(*x)).collect();
                for simple in all.into_iter().take_while(|x| *x != value) {
                    let mut other = changes.clone();
                    other[i].set = Some((input, simple));
                    if works(self, &other)? {
                        changes = other;
                        break;
                    }
                }
            }
            let (mut low, mut high) = (0, changes[i].steps);
            while low < high {
                let middle = (low + high) / 2;
                let mut other = changes.clone();
                other[i].steps = middle;
                if works(self, &other)? {
                    changes = other;
                    high = middle;
                } else {
                    low = middle + 1;
                }
            }
        }
        Ok(changes)
    }
}

/// The mutation that LibAFL's do not know: whole changes, most of them at the
/// end, where they go on from the state reached.
struct PutIn {
    /// Of each input, whether it is a button and how many values it has in
    /// [`Input::values`] and [`Input::near`].
    inputs: Vec<(bool, usize, usize)>,
    /// How many of [`Inputs::steps`] there are.
    times: usize,
}

impl PutIn {
    fn new(inputs: &Inputs) -> Self {
        let sizes = |i: &Input| (i.ty == Type::Boolean, i.values.len(), i.near.len());
        Self {
            inputs: inputs.all.iter().map(sizes).collect(),
            times: inputs.steps.len().min(128),
        }
    }

    /// The bytes [`Inputs::decode`] reads as a change or two.
    fn piece(&self, rand: &mut impl Rand) -> Vec<u8> {
        let set = |i: usize, kind: usize, value: usize, steps: usize| {
            let value = kind * 256 + value;
            [i >> 8, i, value >> 8, value, steps]
                .map(|b| b as u8)
                .to_vec()
        };
        let i = rand.below_or_zero(self.inputs.len() + 1);
        let Some(&(is_button, values, near)) = self.inputs.get(i) else {
            return set(i, 0, 0, rand.below_or_zero(self.times));
        };
        // For one step.
        const ONCE: usize = 128 + 1;
        if is_button && rand.coinflip(0.5) {
            // It is let go and pressed, or the other way round.
            let first = rand.below_or_zero(2);
            return [set(i, 0, first, ONCE), set(i, 0, 1 - first, ONCE)].concat();
        }
        if rand.coinflip(0.3) {
            return set(i, 64, rand.below_or_zero(near.min(64 * 256)), ONCE);
        }
        set(i, 0, rand.below_or_zero(values.min(64 * 256)), ONCE)
    }
}

impl Named for PutIn {
    fn name(&self) -> &Cow<'static, str> {
        &Cow::Borrowed("PutIn")
    }
}

impl<S: HasRand> Mutator<BytesInput, S> for PutIn {
    fn mutate(
        &mut self,
        state: &mut S,
        input: &mut BytesInput,
    ) -> std::result::Result<MutationResult, libafl::Error> {
        let bytes = input.as_mut();
        let rand = state.rand_mut();
        let piece = self.piece(rand);
        let changes = bytes.len() / CHANGE;
        if (changes * CHANGE + piece.len()) > MAX_CHANGES * CHANGE {
            return Ok(MutationResult::Skipped);
        }
        bytes.truncate(changes * CHANGE);
        let at = match rand.coinflip(0.7) {
            true => changes,
            false => rand.below_or_zero(changes + 1),
        };
        bytes.splice(at * CHANGE..at * CHANGE, piece);
        Ok(MutationResult::Mutated)
    }

    fn post_exec(
        &mut self,
        _: &mut S,
        _: Option<CorpusId>,
    ) -> std::result::Result<(), libafl::Error> {
        Ok(())
    }
}

type Map8 = ExplicitTracking<HitcountsMapObserver<StdMapObserver<'static, u8, false>>, true, false>;

/// The [`Runner`] as the fuzzer sees it.
struct Target {
    runner: Rc<RefCell<Runner>>,
    observers: (Map8, ()),
    end: Instant,
    runs: u64,
    thorough: bool,
    error: Rc<RefCell<Option<Error>>>,
}

impl Target {
    /// Whether there is nothing more to do, or no time for it.
    fn is_done(&self) -> bool {
        let runner = self.runner.borrow();
        (!self.thorough && runner.found.iter().all(Option::is_some))
            || runner.runs >= self.runs
            || Instant::now() >= self.end
            || self.error.borrow().is_some()
    }
}

impl HasObservers for Target {
    type Observers = (Map8, ());

    fn observers(&self) -> RefIndexable<&Self::Observers, Self::Observers> {
        RefIndexable::from(&self.observers)
    }

    fn observers_mut(&mut self) -> RefIndexable<&mut Self::Observers, Self::Observers> {
        RefIndexable::from(&mut self.observers)
    }
}

impl<EM, S, Z> Executor<EM, BytesInput, S, Z> for Target {
    fn run_target(
        &mut self,
        _: &mut Z,
        _: &mut S,
        _: &mut EM,
        input: &BytesInput,
    ) -> std::result::Result<ExitKind, libafl::Error> {
        // The fuzzer looks here only after a round of mutations.
        if self.is_done() {
            return Ok(ExitKind::Ok);
        }
        let mut runner = self.runner.borrow_mut();
        let changes = runner.inputs.decode(input.target_bytes().as_slice());
        let mut seen = Seen(self.observers.0.as_mut());
        match runner.run(&changes, None, &mut seen) {
            Ok(taken) => {
                if let Some(cover) = &mut runner.cover {
                    seen.0[MAP..].copy_from_slice(&cover.take());
                }
                for (k, _, n) in taken {
                    runner.found[k].get_or_insert_with(|| changes[..=n].to_vec());
                }
                Ok(ExitKind::Ok)
            }
            Err(e) => {
                let text = e.to_string();
                *self.error.borrow_mut() = Some(e);
                Err(libafl::Error::illegal_state(text))
            }
        }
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
    let runner = Rc::new(RefCell::new(Runner::new(chart, search, current)?));
    let error = Rc::new(RefCell::new(None));
    let end = Duration::try_from_secs_f64(search.seconds).unwrap_or(Duration::MAX);
    let now = Instant::now();
    let mut target = Target {
        runner: Rc::clone(&runner),
        observers: tuple_list!(HitcountsMapObserver::new(StdMapObserver::owned(
            "chart",
            vec![0; MAP + COVER]
        ))
        .track_indices()),
        end: now
            .checked_add(end)
            .unwrap_or(now + Duration::from_secs(1 << 30)),
        runs: search.runs.unwrap_or(u64::MAX),
        thorough: search.thorough,
        error: Rc::clone(&error),
    };
    let fuzzed = fuzz(&mut target, search.seed);
    if let Some(e) = error.borrow_mut().take() {
        return Err(e);
    }
    fuzzed.map_err(|e| Error::Config(format!("the fuzzer failed: {e}")))?;

    let mut runner = runner.borrow_mut();
    let runs = runner.runs;
    let mut transitions = Vec::new();
    for (k, t) in chart.transitions.iter().enumerate() {
        let mut found = serde_json::Value::Null;
        if let Some(changes) = runner.found[k].take() {
            let changes = runner.shorten(k, changes)?;
            let taken = runner.run(&changes, Some(k), &mut Seen(&mut vec![0; MAP]))?;
            let at = taken.last().map_or(0, |t| t.1);
            found = json!({
                "at": seconds(at, chart.step),
                "inputs": runner.inputs.show(&runner.fmu, chart.step, &changes),
            });
        }
        let from = chart.states.iter().position(|s| s.id == t.from);
        transitions.push(json!({
            "from": t.from,
            "to": t.to,
            "guard": t.guard,
            "was_active": from.is_some_and(|s| runner.active[s]),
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
    found: Option<Found>,
    /// Written by hand: these inputs must not lead to it.
    #[serde(default)]
    never: bool,
}

#[derive(Debug, Deserialize)]
struct Found {
    at: f64,
    inputs: Vec<Set>,
}

#[derive(Debug, Deserialize)]
struct Set {
    at: f64,
    set: Map<String, serde_json::Value>,
}

impl Runner {
    /// The changes that [`Inputs::show`] shows as `inputs`, up to the time
    /// `until`.
    fn read(&self, inputs: &[Set], until: f64) -> Result<Vec<Change>> {
        let mut changes: Vec<Change> = Vec::new();
        let mut done = 0;
        // Let the time pass until `at`.
        let mut wait = |changes: &mut Vec<Change>, at: f64| {
            let to = (at / self.step).round();
            if !(f64::from(done)..=1e9).contains(&to) {
                return Err(config("the report", format!("{at} s is not in order")));
            }
            let steps = to as u32 - done;
            changes.push(Change { set: None, steps });
            done = to as u32;
            Ok(())
        };
        for s in inputs {
            wait(&mut changes, s.at)?;
            for (name, value) in &s.set {
                let input = self.inputs.all.iter().position(|i| i.name == *name);
                let input = input.ok_or_else(|| {
                    config("the report", format!("the chart has no input {name}"))
                })?;
                let variable = &self.fmu.variables[self.inputs.all[input].variable];
                let value = variable.convert(&from_json(value.clone()))?;
                changes.push(Change {
                    set: Some((input, value)),
                    steps: 0,
                });
            }
        }
        wait(&mut changes, until)?;
        Ok(changes)
    }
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
    let mut map = vec![0; MAP];
    if let Some(inputs) = &report.inputs {
        let last = inputs.last().map_or(0.0, |s| s.at);
        let changes = runner.read(inputs, report.until.unwrap_or(last + chart.step))?;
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
        let changes = runner.read(&found.inputs, found.at)?;
        let shown = json!(runner.inputs.show(&runner.fmu, chart.step, &changes));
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
            .filter(|(k, _, _)| {
                let t = &chart.transitions[*k];
                t.from == *from && t.to == *to
            })
            .map(|(_, at, _)| seconds(*at, chart.step))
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

fn fuzz(target: &mut Target, seed: u64) -> std::result::Result<(), libafl::Error> {
    let mut feedback = MaxMapFeedback::new(&target.observers.0);
    let mut objective = ConstFeedback::new(false);
    let mut state = StdState::new(
        StdRand::with_seed(seed),
        InMemoryCorpus::<BytesInput>::new(),
        InMemoryCorpus::new(),
        &mut feedback,
        &mut objective,
    )?;
    state.set_max_size(CHANGE * MAX_CHANGES);
    let mut fuzzer = StdFuzzer::new(
        IndexesLenTimeMinimizerScheduler::new(&target.observers.0, QueueScheduler::new()),
        feedback,
        objective,
    );
    let put_in = PutIn::new(&target.runner.borrow().inputs);
    let mut stages = tuple_list!(
        StdMutationalStage::new(HavocScheduledMutator::with_max_stack_pow(
            havoc_mutations(),
            3
        )),
        StdMutationalStage::new(HavocScheduledMutator::with_max_stack_pow(
            tuple_list!(put_in),
            2
        ))
    );
    let mut events = NopEventManager::new();
    // Nothing happens for a while.
    let first = BytesInput::new(vec![0xff; CHANGE * 4]);
    fuzzer.add_input(&mut state, target, &mut events, first)?;
    while !target.is_done() {
        fuzzer.fuzz_one(&mut stages, target, &mut state, &mut events)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The report on a chart; `None` without a C compiler.
    fn report(chart: serde_json::Value, search: serde_json::Value) -> Option<serde_json::Value> {
        let chart = Chart::parse(&chart.to_string()).unwrap();
        let search = Search::parse(&search.to_string()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        match explore(&chart, &search, &dir.path().join("current")) {
            Ok(r) => Some(serde_json::from_str(&r).unwrap()),
            Err(e) if e.to_string().contains("needs a C compiler") => {
                eprintln!("skipped: {e}");
                None
            }
            Err(e) => panic!("{e}"),
        }
    }

    fn door() -> serde_json::Value {
        json!({
            "name": "Door", "step": 0.01, "initial": "Off",
            "variables": [
                {"name": "brake", "causality": "input", "type": "Float64"},
                {"name": "key", "causality": "input", "type": "Int32"},
                {"name": "on", "causality": "input", "type": "Boolean"},
                {"name": "Req.Mode", "causality": "input", "type": "Enumeration",
                 "items": [{"name": "A", "value": 0}, {"name": "B", "value": 7}]},
                {"name": "n", "type": "Int32"}
            ],
            "states": [
                {"id": "Off"}, {"id": "S1"}, {"id": "S2"}, {"id": "S3"},
                {"id": "S4", "during": "if (rising(on)) n++;"}, {"id": "S5"}
            ],
            "transitions": [
                {"from": "Off", "to": "S1", "guard": "on && Req.Mode == Req_Mode_B"},
                {"from": "S1", "to": "S2", "guard": "held(brake >= 10.0, 1.0) && after(0.5)"},
                {"from": "S1", "to": "Off", "guard": "!on"},
                {"from": "S2", "to": "S3", "guard": "key == 1234"},
                {"from": "S2", "to": "Off", "guard": "after(3)"},
                {"from": "S3", "to": "S4", "guard": "key == 77 && brake < 0.5"},
                {"from": "S3", "to": "Off", "guard": "after(2)"},
                {"from": "S4", "to": "S5", "guard": "n >= 5"}
            ]
        })
    }

    #[test]
    fn finds_the_way_through_a_chart() {
        // It ends when all are found.
        let Some(r) = report(door(), json!({"seconds": 60})) else {
            return;
        };
        for t in r["transitions"].as_array().unwrap() {
            assert!(!t["found"].is_null(), "{r:#}");
        }
        // The shortest way with the simplest values.
        assert_eq!(
            r["transitions"][0]["found"],
            json!({"at": 0.01, "inputs": [{"at": 0.0, "set": {"on": true, "Req.Mode": "B"}}]})
        );
        assert_eq!(r["transitions"][3]["guard"], "key == 1234");
        let inputs = r["transitions"][3]["found"]["inputs"].to_string();
        assert!(inputs.contains("\"key\":1234"), "{inputs}");
    }

    #[test]
    fn replays_what_it_found() {
        let Some(found) = report(door(), json!({"seconds": 60})) else {
            return;
        };
        let again = |chart: serde_json::Value, report: &serde_json::Value| {
            let chart = Chart::parse(&chart.to_string()).unwrap();
            let dir = tempfile::tempdir().unwrap();
            let r = replay(&chart, &report.to_string(), &dir.path().join("current")).unwrap();
            serde_json::from_str::<serde_json::Value>(&r).unwrap()
        };
        let all = found["transitions"].as_array().unwrap().len();
        assert_eq!(
            again(door(), &found),
            json!({"replayed": all, "failed": []})
        );

        // The key is another one now: what is behind it is out of reach.
        let text = door().to_string().replace("key == 1234", "key == 1235");
        let r = again(serde_json::from_str(&text).unwrap(), &found);
        let failed = r["failed"].as_array().unwrap();
        assert!(!failed.is_empty() && failed.len() < all, "{r:#}");
        let what = failed[0]["what"].as_str().unwrap();
        assert!(what.starts_with("S2 -> S3: not taken at"), "{what}");

        let mut never = found.clone();
        never["transitions"][0]["never"] = true.into();
        let r = again(door(), &never);
        assert_eq!(
            r["failed"][0]["what"],
            "Off -> S1: taken at 0.01 s, but never may be"
        );
    }

    #[test]
    fn says_what_it_did_not_find() {
        let chart = json!({
            "name": "Lost", "step": 0.1, "initial": "A",
            "variables": [
                {"name": "x", "causality": "input", "type": "Float64"},
                {"name": "limit", "causality": "parameter", "type": "Float64", "start": 5}
            ],
            "states": [
                {"id": "A", "parallel": true}, {"id": "P", "parent": "A"},
                {"id": "Q", "parent": "A", "initial": "Q1"}, {"id": "Q1", "parent": "Q"},
                {"id": "Q2", "parent": "Q"}, {"id": "B"}, {"id": "C"}
            ],
            "transitions": [
                {"from": "Q1", "to": "Q2", "guard": "x > limit"},
                {"from": "P", "to": "B", "guard": "x * x < -1.0"},
                {"from": "B", "to": "C"}
            ]
        });
        let of = |r: &serde_json::Value| -> Vec<(bool, bool)> {
            let all = r["transitions"].as_array().unwrap().iter();
            all.map(|t| (t["was_active"] == true, !t["found"].is_null()))
                .collect()
        };
        let Some(r) = report(chart.clone(), json!({"runs": 300, "length": 5})) else {
            return;
        };
        assert_eq!(of(&r), [(true, true), (true, false), (false, false)]);
        assert_eq!(r["runs"], 300);
        // An input can be kept to what is possible.
        let search = json!({"runs": 300, "length": 5, "ranges": {"x": [-1, 5]}});
        let r = report(chart.clone(), search).unwrap();
        assert_eq!(of(&r), [(true, false), (true, false), (false, false)]);

        let chart = Chart::parse(&chart.to_string()).unwrap();
        for (search, expected) in [
            (r#"{"ranges": {"limit": [0, 1]}}"#, "no input limit"),
            (r#"{"seconds": 0}"#, "above 0 seconds"),
            (r#"{"sceonds": 1}"#, "unknown field"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let e = Search::parse(search)
                .and_then(|s| explore(&chart, &s, &dir.path().join("current")))
                .unwrap_err();
            assert!(e.to_string().contains(expected), "{e}");
        }
    }
}
