//! Looking for inputs that show something: how each transition of a state
//! chart happens ([`explore`]), or where an ECU does not do what its
//! reference does ([`contrast`]).
//!
//! The search is a fuzzer's, [`libafl`]'s: it keeps the inputs that did
//! something new and changes them further, so what reached a state is where
//! the search for the way out of it begins. Its mutations are of bytes; here
//! is only what the bytes mean ([`Inputs::decode`]) and what counts as new
//! ([`Watch`]): a transition, the one after another, an active state, a
//! new magnitude of a variable. The values and times to try first are the
//! numbers written in the chart ([`Chart::numbers`]).

mod chart;
mod compare;
#[cfg(test)]
mod tests;
mod watch;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Seek, Write};
use std::num::NonZeroUsize;
use std::time::{Duration, Instant};

use hilspy_chart::Chart;
use libafl::corpus::{Corpus, CorpusId, InMemoryCorpus};
use libafl::events::NopEventManager;
use libafl::executors::{Executor, ExitKind, HasObservers};
use libafl::feedbacks::{ConstFeedback, MaxMapFeedback};
use libafl::inputs::{BytesInput, HasTargetBytes};
use libafl::mutators::{havoc_mutations, HavocScheduledMutator, MutationResult, Mutator};
use libafl::observers::{HitcountsMapObserver, StdMapObserver};
use libafl::schedulers::QueueScheduler;
use libafl::stages::StdMutationalStage;
use libafl::state::{HasCorpus, HasMaxSize, HasRand, StdState};
use libafl::{Evaluator, Fuzzer, StdFuzzer};
use libafl_bolts::rands::{Rand, StdRand};
use libafl_bolts::tuples::{tuple_list, RefIndexable};
use libafl_bolts::{AsSlice, Named};
use serde::Deserialize;
use serde_json::{json, Map};

use super::build::COVER;
use super::config;
use super::fmu::{Kind, Variable};
use crate::error::{Error, Result};
use crate::value::{from_json, to_json, Value};

pub use chart::{explore, replay};
pub use compare::{contrast, replay_contrast};

/// Bytes of a [`Change`], and the most changes of a run.
const CHANGE: usize = 5;
const MAX_CHANGES: usize = 64;
/// Size of the map of what a run did, less where the code has been; what does
/// not fit shares places.
const MAP: usize = 1 << 13;

/// How to search; as JSON, all optional. The same `seed` and `runs` find the
/// same, if `seconds` does not end it first.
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

/// What the search can set.
struct Input {
    variable: Variable,
    range: (f64, f64),
    /// The values it can have, if not all in the range: every so many from
    /// there, as a signal of a frame has.
    grid: Option<(f64, f64)>,
    /// The values written in the chart, and those near them; the simplest
    /// first.
    values: Vec<Value>,
    near: Vec<Value>,
}

impl Input {
    /// `range` is what it can have if not everything.
    fn new(
        variable: Variable,
        numbers: &[f64],
        range: Option<(f64, f64)>,
        grid: Option<(f64, f64)>,
    ) -> Result<Self> {
        let is_quantity = !matches!(variable.kind, Kind::Boolean | Kind::Enumeration);
        // At a limit, and on either side of it.
        let limits = range.iter().flat_map(|(low, high)| [*low, *high]);
        let (mut values, mut near) = match variable.kind {
            Kind::Boolean => (vec![0.0, 1.0], vec![]),
            Kind::Enumeration => {
                let items = variable.items.iter().map(|i| i.value as f64);
                (items.collect(), vec![])
            }
            kind => {
                let values: Vec<f64> = limits.chain(numbers.iter().copied()).collect();
                let near = values.iter().flat_map(|n| {
                    let part = match (kind, grid) {
                        (Kind::Float32 | Kind::Float64, Some((unit, _))) => unit,
                        (Kind::Float32 | Kind::Float64, None) => n.abs() * 0.01,
                        _ => 1.0,
                    };
                    [n + 1.0, n - 1.0, n + part, n - part, -n]
                });
                // Where a signal goes on in its next byte.
                let bytes = grid.into_iter().flat_map(|(unit, from)| {
                    let size = |n: i32| 256f64.powi(n);
                    (1..8).flat_map(move |n| [size(n), size(n) - 1.0].map(|x| x * unit + from))
                });
                let near = near.chain(bytes).collect();
                (values.into_iter().chain([0.0]).collect(), near)
            }
        };
        let largest = values.iter().fold(1.0f64, |a, x| a.max(x.abs()));
        let range = match (range, variable.kind) {
            (Some(range), _) => range,
            (None, Kind::Int32) => {
                let most = (2.0 * largest).min(i32::MAX.into());
                (-most, most)
            }
            (None, _) => (-2.0 * largest, 2.0 * largest),
        };
        let mut input = Self {
            variable,
            range,
            grid,
            values: Vec::new(),
            near: Vec::new(),
        };
        let convert = |all: &mut Vec<f64>| {
            all.retain(|x| (range.0..=range.1).contains(x));
            all.sort_by(|a, b| {
                (*a < 0.0, a.abs())
                    .partial_cmp(&(*b < 0.0, b.abs()))
                    .expect("finite")
            });
            let mut all: Vec<Value> = all.iter().map(|x| input.convert(*x)).collect();
            all.dedup();
            all
        };
        let (values, mut near) = (convert(&mut values), convert(&mut near));
        if near.is_empty() || !is_quantity {
            near.clone_from(&values);
        }
        if values.is_empty() {
            let (low, high) = range;
            let name = &input.variable.name;
            return Err(config(
                "range",
                format!("{name} has no value from {low} to {high}"),
            ));
        }
        (input.values, input.near) = (values, near);
        Ok(input)
    }

    /// The value two bytes stand for: often one written in the chart, or
    /// near one, or anything between the limits.
    fn value(&self, kind: u8, n: u8) -> Value {
        let place = usize::from(kind) * 256 + usize::from(n);
        match (self.variable.kind, kind) {
            (Kind::Boolean | Kind::Enumeration, _) | (_, ..64) => {
                self.values[place % self.values.len()].clone()
            }
            (_, ..128) => self.near[place % self.near.len()].clone(),
            _ => {
                let part = (place - 128 * 256) as f64 / 32767.0;
                self.convert(self.range.0 + (self.range.1 - self.range.0) * part)
            }
        }
    }

    /// The value it can have that is next to `x`.
    fn convert(&self, x: f64) -> Value {
        match self.variable.kind {
            Kind::Boolean => Value::Bool(x != 0.0),
            Kind::Enumeration => Value::Int(x as i64),
            kind => {
                let x = match self.grid {
                    Some((unit, from)) => clean(((x - from) / unit).round() * unit + from),
                    None => x,
                };
                let x = x.clamp(self.range.0, self.range.1);
                match kind {
                    Kind::Float32 | Kind::Float64 => Value::Float(x),
                    _ => Value::Int(
                        (x.round() as i64)
                            .clamp(self.range.0.ceil() as i64, self.range.1.floor() as i64),
                    ),
                }
            }
        }
    }
}

struct Inputs {
    all: Vec<Input>,
    /// The numbers of steps to try first.
    steps: Vec<u32>,
    max_steps: u32,
    /// How many steps a value needs to be seen.
    once: u8,
    /// Seconds.
    step: f64,
}

impl Inputs {
    fn new(all: Vec<Input>, chart: &Chart, search: &Search, step: f64) -> Result<Self> {
        for name in search.ranges.keys() {
            if !all.iter().any(|i| i.variable.name == *name) {
                return Err(config("range", format!("there is no input {name}")));
            }
        }
        let max_steps = (search.length / step).ceil().min(1e9) as u32;
        // A time written in the chart, and a little more.
        let numbers = chart.numbers();
        let mut steps: Vec<u32> = numbers
            .iter()
            .map(|n| (n / step).ceil() + 2.0)
            .filter(|n| (0.0..max_steps.into()).contains(n))
            .map(|n| n as u32)
            .chain([0, 1, 2])
            .collect();
        steps.sort_unstable();
        steps.dedup();
        Ok(Self {
            all,
            steps,
            max_steps,
            once: 1,
            step,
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
    fn show(&self, changes: &[Change]) -> serde_json::Value {
        let mut shown: Vec<(u32, Map<String, serde_json::Value>)> = Vec::new();
        let mut last = BTreeMap::new();
        let mut at = 0;
        for c in changes {
            if let Some((i, value)) = &c.set {
                if last.insert(i, value) != Some(value) {
                    if shown.last().is_none_or(|(t, _)| *t != at) {
                        shown.push((at, Map::new()));
                    }
                    let variable = &self.all[*i].variable;
                    let now = &mut shown.last_mut().expect("pushed above").1;
                    now.insert(variable.name.clone(), to_json(&variable.show(value)));
                }
            }
            at += c.steps;
        }
        let show = |(at, set)| json!({"at": self.seconds(at), "set": set});
        shown.into_iter().map(show).collect()
    }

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
                let input = self.all.iter().position(|i| i.variable.name == *name);
                let input = input
                    .ok_or_else(|| config("the report", format!("there is no input {name}")))?;
                let value = self.all[input]
                    .variable
                    .convert(&from_json(value.clone()))?;
                changes.push(Change {
                    set: Some((input, value)),
                    steps: 0,
                });
            }
        }
        wait(&mut changes, until)?;
        Ok(changes)
    }

    fn seconds(&self, steps: u32) -> f64 {
        clean(f64::from(steps) * self.step)
    }
}

/// Inputs in a report.
#[derive(Debug, Deserialize)]
struct Set {
    at: f64,
    set: Map<String, serde_json::Value>,
}

/// Without the noise of a multiplication: 0.07, not 0.07000000000000001.
fn clean(x: f64) -> f64 {
    (x * 1e9).round() / 1e9
}

fn steps_of(changes: &[Change]) -> u32 {
    changes.iter().map(|c| c.steps).sum()
}

/// The inputs being run, as JSON, for when the process does not survive them.
struct Current(File);

impl Current {
    fn write(&mut self, inputs: &Inputs, changes: &[Change], run: u64) -> Result<()> {
        let until = inputs.seconds(steps_of(changes));
        let all = json!({"run": run, "inputs": inputs.show(changes), "until": until});
        let line = serde_json::to_vec(&all).unwrap_or_default();
        self.0.rewind()?;
        self.0.write_all(&line)?;
        self.0.set_len(line.len() as u64)?;
        Ok(())
    }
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

/// Fewer, shorter and simpler changes that lead to `goal` too, as far as there
/// is time until `end`.
fn shorten<T: Subject>(
    subject: &mut T,
    goal: usize,
    mut changes: Vec<Change>,
    end: Option<Instant>,
) -> Result<Vec<Change>> {
    let mut map = vec![0; MAP + COVER];
    let mut works = |s: &mut T, c: &[Change]| -> Result<bool> {
        if end.is_some_and(|end| Instant::now() >= end) {
            return Ok(false);
        }
        let events = s.run(c, Some(goal), &mut Seen(&mut map))?;
        Ok(events.last().is_some_and(|e| e.goal == goal))
    };
    // Leave out many, then few.
    let mut size = changes.len().div_ceil(2);
    while size > 0 {
        let mut at = 0;
        while at < changes.len() {
            let mut fewer = changes.clone();
            fewer.drain(at..(at + size).min(changes.len()));
            if works(subject, &fewer)? {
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
        if works(subject, &other)? {
            changes = other;
        } else if let Some((input, value)) = changes[i].set.clone() {
            let of = &subject.inputs().all[input];
            let all: Vec<Value> = of.values.iter().chain(&of.near).cloned().collect();
            for simple in all.into_iter().take_while(|x| *x != value) {
                let mut other = changes.clone();
                other[i].set = Some((input, simple));
                if works(subject, &other)? {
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
            if works(subject, &other)? {
                changes = other;
                high = middle;
            } else {
                low = middle + 1;
            }
        }
    }
    Ok(changes)
}

/// The mutation that LibAFL's do not know: whole changes, most of them at the
/// end, where they go on from the state reached.
struct PutIn {
    /// Of each input, whether it is a button and how many values it has in
    /// [`Input::values`] and [`Input::near`].
    inputs: Vec<(bool, usize, usize)>,
    /// How many of [`Inputs::steps`] there are.
    times: usize,
    /// [`Inputs::once`] as the byte for it.
    once: usize,
}

impl PutIn {
    fn new(inputs: &Inputs) -> Self {
        let sizes = |i: &Input| {
            let is_button = i.variable.kind == Kind::Boolean;
            (is_button, i.values.len(), i.near.len())
        };
        Self {
            inputs: inputs.all.iter().map(sizes).collect(),
            times: inputs.steps.len().min(128),
            once: 128 + usize::from(inputs.once.min(127)),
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
        if is_button && rand.coinflip(0.5) {
            // It is let go and pressed, or the other way round.
            let first = rand.below_or_zero(2);
            return [set(i, 0, first, self.once), set(i, 0, 1 - first, self.once)].concat();
        }
        if rand.coinflip(0.3) {
            return set(i, 64, rand.below_or_zero(near.min(64 * 256)), self.once);
        }
        set(i, 0, rand.below_or_zero(values.min(64 * 256)), self.once)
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

type Map8 = HitcountsMapObserver<StdMapObserver<'static, u8, false>>;

/// What the inputs are for: a chart, or an ECU beside its reference.
trait Subject {
    /// Whether to stop when nothing new has shown for as many runs as it took
    /// until then, and some more.
    const SETTLES: bool = false;
    /// How often at most an input is changed, in either way, before it is the
    /// next one's turn.
    const TRIES: NonZeroUsize = NonZeroUsize::new(128).unwrap();

    fn inputs(&self) -> &Inputs;

    /// Run it from its start with the changes given: what it came to, in
    /// order. `until` stops it at that goal.
    fn run(
        &mut self,
        changes: &[Change],
        until: Option<usize>,
        seen: &mut Seen,
    ) -> Result<Vec<Event>>;

    /// Whether there is nothing left to look for with these goals found.
    fn is_complete(&self, found: &Found) -> bool;
}

/// A run came to something the search looks for.
struct Event {
    goal: usize,
    /// How many steps had run then, and which change was the last.
    steps: u32,
    change: usize,
}

/// By goal, the first changes that led to it.
type Found = BTreeMap<usize, Vec<Change>>;

/// The [`Subject`] as the fuzzer sees it.
struct Target<'a, T> {
    subject: &'a mut T,
    observers: (Map8, ()),
    end: Instant,
    runs: u64,
    most: u64,
    found: Found,
    error: Option<Error>,
}

impl<T: Subject> Target<'_, T> {
    /// Whether there is nothing more to do, or no time for it.
    fn is_done(&self) -> bool {
        self.runs >= self.most
            || self.error.is_some()
            || self.subject.is_complete(&self.found)
            || Instant::now() >= self.end
    }
}

impl<T> HasObservers for Target<'_, T> {
    type Observers = (Map8, ());

    fn observers(&self) -> RefIndexable<&Self::Observers, Self::Observers> {
        RefIndexable::from(&self.observers)
    }

    fn observers_mut(&mut self) -> RefIndexable<&mut Self::Observers, Self::Observers> {
        RefIndexable::from(&mut self.observers)
    }
}

impl<EM, S, T: Subject, Z> Executor<EM, BytesInput, S, Z> for Target<'_, T> {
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
        self.runs += 1;
        let changes = self
            .subject
            .inputs()
            .decode(input.target_bytes().as_slice());
        let mut seen = Seen(self.observers.0.as_mut());
        match self.subject.run(&changes, None, &mut seen) {
            Ok(events) => {
                for e in events {
                    self.found
                        .entry(e.goal)
                        .or_insert_with(|| changes[..=e.change].to_vec());
                }
                Ok(ExitKind::Ok)
            }
            Err(e) => {
                let text = e.to_string();
                self.error = Some(e);
                Err(libafl::Error::illegal_state(text))
            }
        }
    }
}

/// Look for what `subject` can come to, beginning with the inputs `first`; and
/// the inputs that did something new.
fn look_for(
    subject: &mut impl Subject,
    search: &Search,
    first: Vec<BytesInput>,
) -> Result<(Found, Vec<BytesInput>)> {
    let time = Duration::try_from_secs_f64(search.seconds).unwrap_or(Duration::MAX);
    let now = Instant::now();
    let map = StdMapObserver::owned("run", vec![0; MAP + COVER]);
    let mut target = Target {
        subject,
        observers: tuple_list!(HitcountsMapObserver::new(map)),
        end: now
            .checked_add(time)
            .unwrap_or(now + Duration::from_secs(1 << 30)),
        runs: 0,
        most: search.runs.unwrap_or(u64::MAX),
        found: Found::new(),
        error: None,
    };
    let fuzzed = fuzz(&mut target, search.seed, first);
    if let Some(e) = target.error {
        return Err(e);
    }
    let kept = fuzzed.map_err(|e| Error::Config(format!("the fuzzer failed: {e}")))?;
    Ok((target.found, kept))
}

fn fuzz<T: Subject>(
    target: &mut Target<T>,
    seed: u64,
    first: Vec<BytesInput>,
) -> std::result::Result<Vec<BytesInput>, libafl::Error> {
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
    // Not by how long they took: a search with the same seed does the same.
    let mut fuzzer = StdFuzzer::new(QueueScheduler::new(), feedback, objective);
    let put_in = PutIn::new(target.subject.inputs());
    let mut stages = tuple_list!(
        StdMutationalStage::with_max_iterations(
            HavocScheduledMutator::with_max_stack_pow(havoc_mutations(), 3),
            T::TRIES
        ),
        StdMutationalStage::with_max_iterations(
            HavocScheduledMutator::with_max_stack_pow(tuple_list!(put_in), 2),
            T::TRIES
        )
    );
    let mut events = NopEventManager::new();
    // Nothing happens for a while.
    let nothing = BytesInput::new(vec![0xff; CHANGE * 4]);
    fuzzer.add_input(&mut state, target, &mut events, nothing)?;
    for input in first {
        fuzzer.evaluate_input(&mut state, target, &mut events, &input)?;
    }
    let mut last = (0, 0);
    while !target.is_done() {
        fuzzer.fuzz_one(&mut stages, target, &mut state, &mut events)?;
        if state.corpus().count() > last.0 {
            last = (state.corpus().count(), target.runs);
        }
        if T::SETTLES && target.runs > last.1 * 2 + 2000 {
            break;
        }
    }
    let corpus = state.corpus();
    let kept = corpus.ids().map(|id| corpus.cloned_input_for_id(id));
    kept.collect()
}
