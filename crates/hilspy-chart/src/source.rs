//! The files of the FMI 3.0 co-simulation FMU of a chart.

use std::collections::HashSet;
use std::fmt::Write;

use crate::chart::{c_variable, Causality, Chart, Checked, Children, Parent, Problem, Start, Type};

/// Where the FMU keeps the chart, so that it can be edited again.
pub const CHART_ENTRY: &str = "extra/io.github.autowarefoundation.hilspy/chart.json";

/// A file of the FMU, by its path in the archive.
pub struct SourceFile {
    pub path: &'static str,
    pub text: String,
}

const RUNTIME: &str = include_str!("fmu_runtime.c");
const HEADERS: [(&str, &str); 3] = [
    (
        "sources/fmi3PlatformTypes.h",
        include_str!("../fmi3/fmi3PlatformTypes.h"),
    ),
    (
        "sources/fmi3FunctionTypes.h",
        include_str!("../fmi3/fmi3FunctionTypes.h"),
    ),
    (
        "sources/fmi3Functions.h",
        include_str!("../fmi3/fmi3Functions.h"),
    ),
];

/// The helpers of translated expressions.
const HELPERS: &str = "\
/* Saturates; NaN gives 0. */
static int64_t h_int(double x) {
    if (!(x == x)) return 0;
    if (x >= 9.2233720368547748e18) return INT64_MAX;
    if (x <= -9.2233720368547748e18) return INT64_MIN;
    return (int64_t)x;
}
/* Division by zero gives 0. */
static int64_t h_div(int64_t a, int64_t b) {
    if (b == 0) return 0;
    if (b == -1) return (int64_t)(0 - (uint64_t)a);
    return a / b;
}
static int64_t h_mod(int64_t a, int64_t b) { return (b == 0 || b == -1) ? 0 : a % b; }
static int64_t h_min(int64_t a, int64_t b) { return a < b ? a : b; }
static int64_t h_max(int64_t a, int64_t b) { return a > b ? a : b; }
static int64_t h_abs(int64_t a) { return a < 0 ? (int64_t)(0 - (uint64_t)a) : a; }
";

/// State changes go to the importer's logger as FMI's standard category
/// `logEvents`; the text of a message is ours ([`crate::parse_event`]).
const LOG: &str = "\
static void h_event(Model *m, const char *what) {
    char text[1200];
    if (!m->events || m->log == NULL) return;
    /* Digits by hand: a program's locale may print a decimal comma. */
    long long us = (long long)floor(fabs(m->time) * 1e6 + 0.5);
    snprintf(text, sizeof text, \"t=%s%lld.%06lld %s\", m->time < 0 ? \"-\" : \"\", us / 1000000,
             us % 1000000, what);
    m->log(m->env, fmi3OK, \"logEvents\", text);
}
";

/// A C string literal.
fn c_string(text: &str) -> String {
    let mut out = String::from("\"");
    // Room for the time in h_event's buffer; whole characters only.
    let end = (0..=text.len().min(1000))
        .rev()
        .find(|&i| text.is_char_boundary(i))
        .unwrap_or(0);
    for b in text[..end].bytes() {
        match b {
            b'\n' | b'\r' | b'\t' => out.push(' '),
            // `?` would start a trigraph.
            b'"' | b'\\' | b'?' => {
                out.push('\\');
                out.push(b.into());
            }
            0x20..=0x7e => out.push(b.into()),
            _ => {
                let _ = write!(out, "\\{b:03o}");
            }
        }
    }
    out.push('"');
    out
}

impl Chart {
    /// The files of the FMU, less the compiled library: C sources, both XML
    /// descriptions and the chart itself.
    pub fn sources(&self) -> Result<Vec<SourceFile>, Vec<Problem>> {
        let checked = self.checked()?;
        let json = serde_json::to_string_pretty(self).unwrap_or_default();
        let token = token(&json);
        let mut files = vec![
            SourceFile {
                path: "modelDescription.xml",
                text: self.model_description(&token),
            },
            SourceFile {
                path: "sources/buildDescription.xml",
                text: format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                     <fmiBuildDescription fmiVersion=\"3.0\">\n  \
                     <BuildConfiguration modelIdentifier=\"{}\">\n    \
                     <SourceFileSet language=\"C99\">\n      \
                     <SourceFile name=\"chart.c\"/>\n    \
                     </SourceFileSet>\n  </BuildConfiguration>\n</fmiBuildDescription>\n",
                    self.name
                ),
            },
            SourceFile {
                path: "sources/chart.c",
                text: self.c_source(&checked, &token),
            },
            SourceFile {
                path: "sources/fmu_runtime.c",
                text: RUNTIME.into(),
            },
            SourceFile {
                path: CHART_ENTRY,
                text: json,
            },
        ];
        files.extend(HEADERS.iter().map(|(path, text)| SourceFile {
            path,
            text: (*text).into(),
        }));
        Ok(files)
    }

    /// The states whose active child is an output: `None`, the chart.
    fn regions(&self) -> Vec<Parent> {
        let parents: HashSet<&str> = self
            .states
            .iter()
            .filter_map(|s| s.parent.as_deref())
            .collect();
        let top = (!self.parallel).then_some(None);
        let inner = self
            .states
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.parallel && parents.contains(s.id.as_str()))
            .map(|(i, _)| Some(i));
        top.into_iter().chain(inner).collect()
    }

    fn model_description(&self, token: &str) -> String {
        let mut x = String::new();
        let w = &mut x;
        let _ = write!(
            w,
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <fmiModelDescription fmiVersion=\"3.0\" modelName=\"{}\" \
             instantiationToken=\"{token}\"{} generationTool=\"hilspy {}\" \
             variableNamingConvention=\"structured\">\n  \
             <CoSimulation modelIdentifier=\"{}\" \
             canHandleVariableCommunicationStepSize=\"true\" \
             canGetAndSetFMUState=\"true\" fixedInternalStepSize=\"{:?}\"/>\n",
            self.name,
            attribute("description", &self.description),
            env!("CARGO_PKG_VERSION"),
            self.name,
            self.step,
        );
        let regions = self.regions();
        let mut units: Vec<&str> = Vec::new();
        for v in &self.variables {
            if v.ty == Type::Float64 && !v.unit.is_empty() && !units.contains(&v.unit.as_str()) {
                units.push(&v.unit);
            }
        }
        if !units.is_empty() {
            w.push_str("  <UnitDefinitions>\n");
            for u in units {
                let _ = writeln!(w, "    <Unit{}/>", attribute("name", u));
            }
            w.push_str("  </UnitDefinitions>\n");
        }
        let enums: Vec<_> = self
            .variables
            .iter()
            .enumerate()
            .filter(|(_, v)| v.ty == Type::Enumeration)
            .collect();
        if !enums.is_empty() || !regions.is_empty() {
            w.push_str("  <TypeDefinitions>\n");
            let item = |w: &mut String, name: &str, value: i64| {
                let _ = writeln!(
                    w,
                    "      <Item{} value=\"{value}\"/>",
                    attribute("name", name)
                );
            };
            for (i, v) in enums {
                let _ = writeln!(w, "    <EnumerationType name=\"enum{i}\">");
                for e in &v.items {
                    item(w, &e.name, e.value);
                }
                w.push_str("    </EnumerationType>\n");
            }
            for (r, region) in regions.iter().enumerate() {
                let _ = writeln!(w, "    <EnumerationType name=\"states{r}\">");
                item(w, "-", 0);
                for (i, s) in self.states.iter().enumerate() {
                    let parent = region.map(|p| self.states[p].id.as_str());
                    if s.parent.as_deref() == parent {
                        item(w, &s.id, i as i64 + 1);
                    }
                }
                w.push_str("    </EnumerationType>\n");
            }
            w.push_str("  </TypeDefinitions>\n");
        }
        let _ = write!(
            w,
            "  <LogCategories>\n    <Category name=\"logEvents\" \
             description=\"State transitions\"/>\n    \
             <Category name=\"logStatusError\"/>\n  </LogCategories>\n  \
             <DefaultExperiment stepSize=\"{:?}\"/>\n  <ModelVariables>\n    \
             <Float64 name=\"time\" valueReference=\"0\" causality=\"independent\" \
             variability=\"continuous\"/>\n",
            self.step
        );
        let mut outputs = Vec::new();
        for (i, v) in self.variables.iter().enumerate() {
            let vr = i + 1;
            let (causality, variability) = match v.causality {
                Causality::Input => ("input", "discrete"),
                Causality::Output => ("output", "discrete"),
                Causality::Local => ("local", "discrete"),
                Causality::Parameter => ("parameter", "tunable"),
            };
            if v.causality == Causality::Output {
                outputs.push(vr);
            }
            let tag = match v.ty {
                Type::Float64 => "Float64",
                Type::Int32 => "Int32",
                Type::Boolean => "Boolean",
                Type::Enumeration => "Enumeration",
            };
            let _ = write!(
                w,
                "    <{tag}{} valueReference=\"{vr}\" causality=\"{causality}\" \
                 variability=\"{variability}\"{}",
                attribute("name", &v.name),
                attribute("description", &v.description),
            );
            if v.ty == Type::Enumeration {
                let _ = write!(w, " declaredType=\"enum{i}\"");
            }
            if v.ty == Type::Float64 {
                w.push_str(&attribute("unit", &v.unit));
            }
            if matches!(v.causality, Causality::Input | Causality::Parameter) {
                if let Ok(s) = crate::chart::start(v) {
                    let _ = write!(w, " start=\"{}\"", s.xml());
                }
            } else {
                w.push_str(" initial=\"calculated\"");
            }
            w.push_str("/>\n");
        }
        for (r, region) in regions.iter().enumerate() {
            let vr = self.variables.len() + 1 + r;
            outputs.push(vr);
            let _ = writeln!(
                w,
                "    <Enumeration name=\"{}\" valueReference=\"{vr}\" causality=\"output\" \
                 variability=\"discrete\" description=\"The active state\" \
                 declaredType=\"states{r}\" initial=\"calculated\"/>",
                region_name(self, *region)
            );
        }
        w.push_str("  </ModelVariables>\n  <ModelStructure>\n");
        for kind in ["Output", "InitialUnknown"] {
            for vr in &outputs {
                let _ = writeln!(w, "    <{kind} valueReference=\"{vr}\"/>");
            }
        }
        w.push_str("  </ModelStructure>\n</fmiModelDescription>\n");
        x
    }

    fn c_source(&self, checked: &Checked, token: &str) -> String {
        let regions = self.regions();
        let n = self.states.len();
        let mut c = format!(
            "/* The logic of the state chart {}. Generated by hilspy; edit the chart. */\n\
             #include <math.h>\n#include <stdbool.h>\n#include <stddef.h>\n\
             #include <stdint.h>\n#include <stdio.h>\n#include <stdlib.h>\n#include <string.h>\n\n\
             #include \"fmi3Functions.h\"\n\n\
             #define H_TOKEN \"{token}\"\n#define H_STEP {:?}\n\n\
             typedef struct {{\n    fmi3LogMessageCallback log;\n    void *env;\n    bool events;\n    \
             double start;\n    double time;\n    int64_t runs;\n    \
             double entered[{n}];\n    bool active[{n}];\n    int64_t region[{}];\n",
            self.name,
            self.step,
            regions.len().max(1),
        );
        for (i, v) in self.variables.iter().enumerate() {
            let ty = match v.ty {
                Type::Float64 => "double",
                Type::Int32 => "int32_t",
                Type::Boolean => "bool",
                Type::Enumeration => "int64_t",
            };
            let _ = writeln!(c, "    {ty} v{i}; /* {} */", v.name);
        }
        c.push_str("} Model;\n\n");
        c.push_str(HELPERS);
        c.push_str(LOG);

        c.push_str(
            "\nstatic const struct { size_t offset; char type; bool settable; } variables[] = {\n    \
             {offsetof(Model, time), 'f', false},\n",
        );
        for (i, v) in self.variables.iter().enumerate() {
            let tag = match v.ty {
                Type::Float64 => 'f',
                Type::Int32 => 'i',
                Type::Boolean => 'b',
                Type::Enumeration => 'e',
            };
            let set = matches!(v.causality, Causality::Input | Causality::Parameter);
            let _ = writeln!(c, "    {{offsetof(Model, v{i}), '{tag}', {set}}},");
        }
        for r in 0..regions.len() {
            let _ = writeln!(
                c,
                "    {{offsetof(Model, region) + {r} * sizeof(int64_t), 'e', false}},"
            );
        }
        c.push_str("};\n\nstatic void chart_defaults(Model *m) {\n");
        for (i, s) in checked.starts.iter().enumerate() {
            let _ = writeln!(c, "    {} = {};", c_variable(i), s.c());
        }
        c.push_str("    (void)m;\n}\n\n");

        let gen = Gen {
            chart: self,
            checked,
        };
        for i in 0..n {
            let _ = writeln!(
                c,
                "static void enter_{i}(Model *m);\nstatic void inside_{i}(Model *m);\n\
                 static void exit_{i}(Model *m);\nstatic int run_{i}(Model *m);"
            );
        }
        for (i, s) in checked.states.iter().enumerate() {
            let _ = write!(
                c,
                "\n/* {} */\nstatic void enter_{i}(Model *m) {{\n    m->active[{i}] = true;\n    \
                 m->entered[{i}] = m->time;\n    {}\n}}\n\
                 static void inside_{i}(Model *m) {{\n    (void)m;\n{}}}\n\
                 static void exit_{i}(Model *m) {{\n",
                self.states[i].id,
                s.entry,
                enter_children(&s.children, "    "),
            );
            for ch in s.children.ids.iter().rev() {
                let _ = writeln!(c, "    if (m->active[{ch}]) exit_{ch}(m);");
            }
            let _ = write!(c, "    {}\n    m->active[{i}] = false;\n}}\n", s.exit);
            c.push_str(&gen.run(i));
        }

        c.push_str("\nstatic void chart_regions(Model *m) {\n    (void)m;\n");
        for (r, region) in regions.iter().enumerate() {
            let ids = match region {
                None => &checked.top.ids,
                Some(p) => &checked.states[*p].children.ids,
            };
            let _ = write!(c, "    m->region[{r}] = ");
            for id in ids {
                let _ = write!(c, "m->active[{id}] ? {} : ", id + 1);
            }
            c.push_str("0;\n");
        }
        let _ = write!(
            c,
            "}}\n\nstatic void chart_init(Model *m) {{\n{}    chart_regions(m);\n}}\n\n\
             static void chart_run(Model *m) {{\n{}    chart_regions(m);\n}}\n\n\
             #include \"fmu_runtime.c\"\n",
            enter_children(&checked.top, "    "),
            run_children(&checked.top, checked_parallel(&checked.top), None),
        );
        c
    }
}

/// `state`, or `state.X` for the children of X.
fn region_name(chart: &Chart, region: Parent) -> String {
    match region {
        None => "state".into(),
        Some(p) => format!("state.{}", chart.states[p].id),
    }
}

fn checked_parallel(children: &Children) -> bool {
    children.initial.is_none()
}

/// Enter the children entered by default, and theirs.
fn enter_children(children: &Children, pad: &str) -> String {
    let ids: Vec<usize> = match children.initial {
        Some(i) => vec![i],
        None => children.ids.clone(),
    };
    ids.iter()
        .map(|i| format!("{pad}enter_{i}(m);\n{pad}inside_{i}(m);\n"))
        .collect()
}

/// Run the active children. A child returns 0, or 1 + the depth of the
/// state inside which a transition was taken; at a `depth` below that, this
/// state has been left and nothing more of it may run.
fn run_children(children: &Children, parallel: bool, depth: Option<usize>) -> String {
    let mut out = String::new();
    for (k, i) in children.ids.iter().enumerate() {
        let run = match depth {
            None => format!("(void)run_{i}(m);"),
            Some(d) => format!("{{ int r = run_{i}(m); if (r && r <= {d}) return r; }}"),
        };
        let or = if k > 0 && !parallel { "else " } else { "" };
        let _ = writeln!(out, "    {or}if (m->active[{i}]) {run}");
    }
    out
}

struct Gen<'a> {
    chart: &'a Chart,
    checked: &'a Checked,
}

impl Gen<'_> {
    /// `s` and what contains it, outermost first.
    fn path(&self, s: usize) -> Vec<usize> {
        let mut path = vec![s];
        while let Some(p) = self.checked.states[path[path.len() - 1]].parent {
            path.push(p);
        }
        path.reverse();
        path
    }

    fn run(&self, i: usize) -> String {
        let depth = self.path(i).len();
        let s = &self.checked.states[i];
        let mut c = format!("static int run_{i}(Model *m) {{\n");
        for (k, t) in self.checked.transitions.iter().enumerate() {
            if t.from != i {
                continue;
            }
            let drawn = &self.chart.transitions[k];
            let event = event_text(k, &drawn.from, &drawn.to, drawn.guard.trim());
            let scope_depth = t.scope.map_or(0, |a| self.path(a).len());
            let _ = write!(
                c,
                "    if ({}) {{\n        h_event(m, {});\n        exit_{}(m);\n        {}\n{}        return {};\n    }}\n",
                t.guard,
                c_string(&event),
                self.path(i)[scope_depth],
                t.action,
                self.enter_path(&self.path(t.to)[scope_depth..]),
                scope_depth + 1,
            );
        }
        let _ = write!(
            c,
            "    {}\n{}    return 0;\n}}\n",
            s.during,
            run_children(&s.children, s.parallel, Some(depth))
        );
        c
    }

    /// Enter the states of `path` from the outside in, with the regions
    /// beside it, and the default children of the last.
    fn enter_path(&self, path: &[usize]) -> String {
        let (first, rest) = (path[0], &path[1..]);
        let mut c = format!("        enter_{first}(m);\n");
        let Some(next) = rest.first() else {
            let _ = writeln!(c, "        inside_{first}(m);");
            return c;
        };
        let s = &self.checked.states[first];
        for &child in &s.children.ids {
            if child == *next {
                c.push_str(&self.enter_path(rest));
            } else if s.parallel {
                let _ = writeln!(c, "        enter_{child}(m);\n        inside_{child}(m);");
            }
        }
        c
    }
}

impl Start {
    fn c(&self) -> String {
        match self {
            Start::Float(x) => format!("{x:?}"),
            Start::Int(i) => format!("INT32_C({i})"),
            Start::Bool(b) => b.to_string(),
            Start::Enum(e) => format!("INT64_C({e})"),
        }
    }

    fn xml(&self) -> String {
        match self {
            Start::Float(x) => format!("{x:?}"),
            Start::Int(i) => i.to_string(),
            Start::Bool(b) => b.to_string(),
            Start::Enum(e) => e.to_string(),
        }
    }
}

fn event_text(index: usize, from: &str, to: &str, guard: &str) -> String {
    let mut text = format!("transition {index}: {from} -> {to}");
    if !guard.is_empty() {
        let _ = write!(text, " [{guard}]");
    }
    text
}

/// A state transition an FMU of a chart logged.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub time: f64,
    /// The transition's place in the chart.
    pub transition: usize,
    pub from: String,
    pub to: String,
    pub guard: String,
}

/// The transition a `logEvents` message of a chart's FMU reports:
/// `t=1.230000 transition 3: Standby -> Active [guard]`.
pub fn parse_event(message: &str) -> Option<Event> {
    let (time, rest) = message.strip_prefix("t=")?.split_once(' ')?;
    let (index, rest) = rest.strip_prefix("transition ")?.split_once(": ")?;
    let (from, rest) = rest.split_once(" -> ")?;
    let (to, guard) = match rest.split_once(" [") {
        Some((to, guard)) => (to, guard.strip_suffix(']').unwrap_or(guard)),
        None => (rest, ""),
    };
    Some(Event {
        time: time.parse().ok()?,
        transition: index.parse().ok()?,
        from: from.into(),
        to: to.into(),
        guard: guard.into(),
    })
}

/// ` name="value"`, nothing for an empty value.
fn attribute(name: &str, value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    let mut out = format!(" {name}=\"");
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' => out.push_str("&#10;"),
            // Not allowed in XML 1.0, not even escaped.
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Identifies the chart: an FMU's library refuses another's description.
fn token(json: &str) -> String {
    let a = crc::Crc::<u64>::new(&crc::CRC_64_XZ).checksum(json.as_bytes());
    let b = crc::Crc::<u64>::new(&crc::CRC_64_ECMA_182).checksum(json.as_bytes());
    format!("{{{a:016x}{b:016x}}}")
}
