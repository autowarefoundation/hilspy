//! A state chart: the logic of a virtual ECU, as the editor saves it
//! (`*.chart.json`), and its checks.
//!
//! States nest; the children of a `parallel` state are all active at once,
//! those of another state one at a time. The chart runs every `step`
//! seconds. In a run, from the outermost active state inwards, the first
//! transition of a state (in the order written) whose guard holds is taken,
//! and the states inside it do not run; a state that stays runs its `during`
//! action, then its active children. A transition leaves the states up to
//! the innermost one that holds both ends (`exit` actions, innermost first),
//! runs its action and enters the target (`entry` actions, outermost first)
//! with the initial children.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::expr;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Causality {
    Input,
    Output,
    #[default]
    Local,
    Parameter,
}

impl Causality {
    pub const ALL: [Self; 4] = [Self::Input, Self::Output, Self::Local, Self::Parameter];

    /// The name FMI, a chart file and a trace give it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Output => "output",
            Self::Local => "local",
            Self::Parameter => "parameter",
        }
    }

    /// Whether it is set from outside.
    pub fn is_settable(self) -> bool {
        matches!(self, Self::Input | Self::Parameter)
    }
}

/// The FMI type of a variable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Type {
    #[default]
    Float64,
    Int32,
    Boolean,
    Enumeration,
}

impl Type {
    pub const ALL: [Self; 4] = [Self::Float64, Self::Int32, Self::Boolean, Self::Enumeration];

    /// The name FMI and a chart file give it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Float64 => "Float64",
            Self::Int32 => "Int32",
            Self::Boolean => "Boolean",
            Self::Enumeration => "Enumeration",
        }
    }
}

/// An item of an enumeration (a value table entry of a bus signal).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub name: String,
    pub value: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Variable {
    /// `name`, or `Message.Signal` for a signal of a bus.
    pub name: String,
    pub causality: Causality,
    #[serde(rename = "type")]
    pub ty: Type,
    /// The value at the start: a number, a boolean, an item's name.
    pub start: serde_json::Value,
    pub unit: String,
    pub description: String,
    pub items: Vec<Item>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct State {
    pub id: String,
    pub parent: Option<String>,
    /// The child entered by default; required of a state with children
    /// unless it is parallel.
    pub initial: Option<String>,
    pub parallel: bool,
    pub entry: String,
    pub during: String,
    pub exit: String,
    pub description: String,
    /// Where the editor draws it.
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Transition {
    pub from: String,
    pub to: String,
    /// Empty: always taken.
    pub guard: String,
    pub action: String,
    pub description: String,
    /// How far the editor bends its line sideways.
    pub bend: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Chart {
    pub name: String,
    pub description: String,
    /// Seconds between two runs of the chart.
    pub step: f64,
    pub initial: Option<String>,
    pub parallel: bool,
    pub variables: Vec<Variable>,
    pub states: Vec<State>,
    pub transitions: Vec<Transition>,
}

/// Something wrong with a chart, and where: `chart`, `variable`, `state` or
/// `transition`, its index and the field.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Problem {
    pub kind: &'static str,
    pub index: usize,
    pub field: &'static str,
    pub message: String,
}

impl Problem {
    /// The problem with the name of what it is about.
    pub fn describe(&self, chart: &Chart) -> String {
        let place = match self.kind {
            "variable" => format!("variable {:?}", chart.variables[self.index].name),
            "state" => format!("state {:?}", chart.states[self.index].id),
            "transition" => {
                let t = &chart.transitions[self.index];
                format!("transition {} -> {}", t.from, t.to)
            }
            _ => return format!("{}: {}", self.field, self.message),
        };
        format!("{place}, {}: {}", self.field, self.message)
    }
}

/// The output that names the active state: `state` for the outermost
/// states, `state.X` for those directly inside X.
pub fn region_name(state: Option<&str>) -> String {
    state.map_or("state".into(), |s| format!("state.{s}"))
}

/// Whether a variable of a chart's FMU is one of [`region_name`].
pub fn is_region(variable: &str) -> bool {
    variable == "state" || variable.starts_with("state.")
}

/// What [`region_name`]'s output says when no state is active.
pub const NO_STATE: &str = "-";

/// Seconds a step or cycle may take.
pub(crate) fn check_period(what: &str, seconds: f64) -> Result<(), String> {
    if (1e-4..=3600.0).contains(&seconds) {
        return Ok(());
    }
    Err(format!("{what} is between 0.0001 and 3600 seconds"))
}

/// The root: the chart itself, above the outermost states.
pub(crate) type Parent = Option<usize>;

/// A chart whose names are resolved and whose code is translated.
pub(crate) struct Checked {
    pub states: Vec<CheckedState>,
    pub top: Children,
    pub transitions: Vec<CheckedTransition>,
    pub starts: Vec<Start>,
    /// The C conditions of `held()` and `rising()`, each after those in it.
    pub watched: Vec<String>,
}

pub(crate) struct Children {
    pub ids: Vec<usize>,
    /// The one entered by default; `None` without children or in parallel.
    pub initial: Option<usize>,
}

impl Children {
    pub fn parallel(&self) -> bool {
        self.initial.is_none()
    }
}

pub(crate) struct CheckedState {
    pub parent: Parent,
    pub children: Children,
    pub entry: String,
    pub during: String,
    pub exit: String,
}

pub(crate) struct CheckedTransition {
    pub from: usize,
    pub to: usize,
    /// The innermost state that contains both ends.
    pub scope: Parent,
    pub guard: String,
    pub action: String,
}

/// The value of a variable at the start, as text both C and XML read.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Start {
    Float(f64),
    Int(i32),
    Bool(bool),
    Enum(i64),
}

/// The C lvalue of variable `i`.
pub(crate) fn c_variable(i: usize) -> String {
    format!("m->v{i}")
}

struct Names<'a> {
    variables: HashMap<&'a str, usize>,
    states: HashMap<&'a str, usize>,
    chart: &'a Chart,
    watched: RefCell<Vec<String>>,
}

/// `s` and what contains it, innermost first.
pub(crate) fn path(s: usize, parent: impl Fn(usize) -> Parent) -> Vec<usize> {
    std::iter::successors(Some(s), |&s| parent(s)).collect()
}

/// Names as seen from the code of a state.
struct View<'a> {
    names: &'a Names<'a>,
    state: usize,
}

impl expr::Scope for View<'_> {
    fn variable(&self, name: &str) -> Option<expr::Variable> {
        let i = *self.names.variables.get(name)?;
        let v = &self.names.chart.variables[i];
        Some(expr::Variable {
            c: c_variable(i),
            ty: v.ty,
            items: v.items.clone(),
            causality: v.causality,
        })
    }

    fn active(&self, state: &str) -> Option<String> {
        let i = *self.names.states.get(state)?;
        Some(format!("m->active[{i}]"))
    }

    fn elapsed(&self) -> Option<String> {
        Some(format!("(m->time - m->entered[{}])", self.state))
    }

    fn watch(&self, condition: String) -> String {
        let mut all = self.names.watched.borrow_mut();
        let i = all.iter().position(|c| *c == condition);
        let i = i.unwrap_or_else(|| {
            all.push(condition);
            all.len() - 1
        });
        format!("m->watch[{i}]")
    }
}

#[derive(Default)]
struct Problems(Vec<Problem>);

impl Problems {
    fn add(&mut self, kind: &'static str, index: usize, field: &'static str, message: String) {
        self.0.push(Problem {
            kind,
            index,
            field,
            message,
        });
    }
}

impl Chart {
    pub fn parse(json: &str) -> Result<Self, String> {
        serde_json::from_str(json).map_err(|e| format!("not a state chart: {e}"))
    }

    /// Everything wrong with the chart (nothing: it can be built).
    pub fn check(&self) -> Vec<Problem> {
        self.checked().err().unwrap_or_default()
    }

    pub(crate) fn checked(&self) -> Result<Checked, Vec<Problem>> {
        let mut problems = Problems::default();
        if self.name.is_empty()
            || !self
                .name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
            || self.name.starts_with(|c: char| c.is_ascii_digit())
        {
            problems.add(
                "chart",
                0,
                "name",
                "the name is ASCII letters, digits and _, and starts with a letter".into(),
            );
        }
        if let Err(e) = check_period("the step", self.step) {
            problems.add("chart", 0, "step", e);
        }

        let mut variables = HashMap::new();
        let mut starts = Vec::new();
        for (i, v) in self.variables.iter().enumerate() {
            if !v.name.split('.').all(expr::is_name) {
                problems.add(
                    "variable",
                    i,
                    "name",
                    "the name is words of letters, digits and _, joined by dots \
                     (Message.Signal); reserved words such as \"type\" are not allowed"
                        .into(),
                );
            } else if v.name == "time" || is_region(&v.name) {
                problems.add(
                    "variable",
                    i,
                    "name",
                    "time, state and state.* are the chart's own".into(),
                );
            } else if variables.insert(v.name.as_str(), i).is_some() {
                problems.add("variable", i, "name", "the name is used twice".into());
            }
            if v.ty == Type::Enumeration {
                let names: HashSet<_> = v.items.iter().map(|i| &i.name).collect();
                let values: HashSet<_> = v.items.iter().map(|i| i.value).collect();
                if v.items.is_empty() || names.contains(&String::new()) {
                    problems.add(
                        "variable",
                        i,
                        "items",
                        "an enumeration needs items with names".into(),
                    );
                } else if names.len() < v.items.len() || values.len() < v.items.len() {
                    problems.add(
                        "variable",
                        i,
                        "items",
                        "two items have the same name or value".into(),
                    );
                }
            }
            match start(v) {
                Ok(s) => starts.push(s),
                Err(e) => problems.add("variable", i, "start", e),
            }
        }

        let mut states = HashMap::new();
        for (i, s) in self.states.iter().enumerate() {
            if !expr::is_name(&s.id) {
                problems.add(
                    "state",
                    i,
                    "id",
                    "the name is letters, digits and _, starts with a letter and is not \
                     a reserved word"
                        .into(),
                );
            }
            if states.insert(s.id.as_str(), i).is_some() {
                problems.add("state", i, "id", "the name is used twice".into());
            }
        }
        let mut parents = vec![None; self.states.len()];
        for (i, s) in self.states.iter().enumerate() {
            if let Some(p) = &s.parent {
                match states.get(p.as_str()) {
                    Some(&p) => parents[i] = Some(p),
                    None => problems.add("state", i, "parent", format!("unknown state {p:?}")),
                }
            }
        }
        for i in 0..parents.len() {
            let mut at = parents[i];
            let mut depth = 0;
            while let Some(p) = at {
                depth += 1;
                if p == i || depth > parents.len() {
                    problems.add("state", i, "parent", "the state is inside itself".into());
                    break;
                }
                at = parents[p];
            }
            if depth > 32 && depth <= parents.len() {
                problems.add("state", i, "parent", "too deeply nested".into());
            }
        }
        if !problems.0.is_empty() {
            // The rest relies on sound names and nesting.
            return Err(problems.0);
        }

        if self.states.is_empty() {
            problems.add("chart", 0, "states", "the chart has no state".into());
        }
        let mut children = |of: Parent, initial: &Option<String>, parallel: bool| {
            let ids: Vec<usize> = (0..parents.len()).filter(|&i| parents[i] == of).collect();
            let initial = if ids.is_empty() || parallel {
                None
            } else {
                let found = initial.as_deref().and_then(|n| states.get(n).copied());
                match found {
                    Some(i) if ids.contains(&i) => Some(i),
                    _ => {
                        let (kind, index) = of.map_or(("chart", 0), |i| ("state", i));
                        let message = match initial {
                            None => "choose the state entered first".into(),
                            Some(n) => format!("{n:?} is not one of the states directly inside"),
                        };
                        problems.add(kind, index, "initial", message);
                        None
                    }
                }
            };
            Children { ids, initial }
        };
        let top = children(None, &self.initial, self.parallel);
        let inner: Vec<Children> = self
            .states
            .iter()
            .enumerate()
            .map(|(i, s)| children(Some(i), &s.initial, s.parallel))
            .collect();

        let names = Names {
            variables,
            states,
            chart: self,
            watched: RefCell::default(),
        };
        let mut checked = Vec::new();
        for ((i, s), children) in self.states.iter().enumerate().zip(inner) {
            let view = View {
                names: &names,
                state: i,
            };
            let mut code = |field, source: &str| {
                expr::action(source, &view).unwrap_or_else(|e| {
                    problems.add("state", i, field, e);
                    String::new()
                })
            };
            checked.push(CheckedState {
                parent: parents[i],
                entry: code("entry", &s.entry),
                during: code("during", &s.during),
                exit: code("exit", &s.exit),
                children,
            });
        }
        let mut transitions = Vec::new();
        for (i, t) in self.transitions.iter().enumerate() {
            let mut end = |field, name: &str| {
                let found = names.states.get(name).copied();
                if found.is_none() {
                    problems.add("transition", i, field, format!("unknown state {name:?}"));
                }
                found
            };
            let (Some(from), Some(to)) = (end("from", &t.from), end("to", &t.to)) else {
                continue;
            };
            // Proper ancestors of both, innermost first.
            let above = |s| path(s, |s| parents[s]);
            let to_path = above(to);
            let scope = above(from)
                .into_iter()
                .skip(1)
                .find(|a| to_path[1..].contains(a));
            if scope.map_or(self.parallel, |s| self.states[s].parallel) {
                problems.add(
                    "transition",
                    i,
                    "to",
                    "both states are active at once (their parent is parallel): a \
                     transition cannot connect them"
                        .into(),
                );
            }
            let view = View {
                names: &names,
                state: from,
            };
            let guard = match t.guard.trim() {
                "" => Ok("true".into()),
                g => expr::condition(g, &view),
            };
            let guard = guard.unwrap_or_else(|e| {
                problems.add("transition", i, "guard", e);
                String::new()
            });
            let action = expr::action(&t.action, &view).unwrap_or_else(|e| {
                problems.add("transition", i, "action", e);
                String::new()
            });
            transitions.push(CheckedTransition {
                from,
                to,
                scope,
                guard,
                action,
            });
        }
        if problems.0.is_empty() {
            Ok(Checked {
                states: checked,
                top,
                transitions,
                starts,
                watched: names.watched.into_inner(),
            })
        } else {
            Err(problems.0)
        }
    }
}

fn start(v: &Variable) -> Result<Start, String> {
    use serde_json::Value as J;
    let x = v.start.as_f64();
    match (v.ty, &v.start) {
        (Type::Float64, J::Null) => Ok(Start::Float(0.0)),
        (Type::Float64, _) => x.map(Start::Float).ok_or("a number is needed".into()),
        (Type::Int32, J::Null) => Ok(Start::Int(0)),
        (Type::Int32, _) => x
            .filter(|x| x.fract() == 0.0 && *x >= f64::from(i32::MIN) && *x <= f64::from(i32::MAX))
            .map(|x| Start::Int(x as i32))
            .ok_or("a 32-bit integer is needed".into()),
        (Type::Boolean, J::Null) => Ok(Start::Bool(false)),
        (Type::Boolean, J::Bool(b)) => Ok(Start::Bool(*b)),
        (Type::Boolean, _) => match x {
            Some(0.0) => Ok(Start::Bool(false)),
            Some(1.0) => Ok(Start::Bool(true)),
            _ => Err("true or false is needed".into()),
        },
        (Type::Enumeration, J::Null) => Ok(Start::Enum(v.items.first().map_or(0, |i| i.value))),
        (Type::Enumeration, s) => v
            .items
            .iter()
            .find(|i| s.as_str() == Some(&i.name) || s.as_i64() == Some(i.value))
            .map(|i| Start::Enum(i.value))
            .ok_or("the start is not one of the items".into()),
    }
}
