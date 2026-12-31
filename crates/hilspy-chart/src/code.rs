//! The C a chart is written in: guards are expressions, actions statements.
//!
//! It is not translated: each piece becomes the body of a C function of its
//! own, in which the chart's variables are local variables, so that the C
//! compiler finds what is wrong with it. `#line` makes the compiler name the
//! piece ([`diagnostics`]).

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use crate::chart::{Causality, Chart, Problem, Type, Variable};

/// Before the place of a piece of code, in the compiler's messages.
const PLACE: &str = "chart-code";

/// The start of a name declared after each action.
const CLOSED: &str = "h_closed_";

/// What code may call besides C's `<math.h>` and `<stdlib.h>`. `h_m` is the
/// model and `h_self` the state the code belongs to.
const LANGUAGE: &str = "\
/* A condition that held() or rising() watches, by its place in the code. */
static const Watch *h_watch(Model *m, int place, bool now) {
    Watch *w = &m->watch[place];
    int64_t run = m->runs + 1; /* 0: never */
    if (w->run != run) {
        bool known = run > 1 && w->run == run - 1;
        if (!known || !w->now) w->since = m->time;
        w->rose = known && now && !w->now;
        w->now = now;
        w->run = run;
    }
    return w;
}
static bool h_held(Model *m, int place, bool now, double seconds) {
    const Watch *w = h_watch(m, place, now);
    return w->now && m->time - w->since >= seconds - 1e-9;
}
static bool h_rising(Model *m, int place, bool now) { return h_watch(m, place, now)->rose; }
enum { h_first = __COUNTER__ + 1 };
/* 1e-9: ticks are multiples of a step that need not be exact in binary. */
#define time() (h_m->time)
#define elapsed() (h_m->time - h_m->entered[h_self])
#define after(SECONDS) (elapsed() >= (SECONDS) - 1e-9)
#define active(STATE) (h_m->active[h_state_##STATE])
#define held(CONDITION, SECONDS) h_held(h_m, __COUNTER__ - h_first, (CONDITION), (SECONDS))
#define rising(CONDITION) h_rising(h_m, __COUNTER__ - h_first, (CONDITION))
";

const LANGUAGE_END: &str = "\
#undef time
#undef elapsed
#undef after
#undef active
#undef held
#undef rising
";

const KEYWORDS: &str =
    " auto bool break case char const constexpr continue default do double else \
    enum extern false float for goto if inline int long nullptr register restrict return short \
    signed sizeof static static_assert struct switch thread_local true typedef typeof union \
    unsigned void volatile while NULL ";

/// Whether `s` can name a state or a part of a variable's name.
pub(crate) fn is_name(s: &str) -> bool {
    s.starts_with(|c: char| c == '_' || c.is_alphabetic())
        && s.chars().all(|c| c == '_' || c.is_alphanumeric())
        && !s.starts_with("h_")
        && !KEYWORDS.contains(&format!(" {s} "))
}

/// The C lvalue of variable `i` in the model.
pub(crate) fn field(model: &str, i: usize) -> String {
    format!("{model}->v{i}")
}

pub(crate) fn c_type(ty: Type) -> &'static str {
    match ty {
        Type::Float64 => "double",
        Type::Int32 => "int32_t",
        Type::Boolean => "bool",
        Type::Enumeration => "int64_t",
    }
}

/// The C constants of an enumeration's items: `VehicleState_Mode_Drive` of
/// `VehicleState.Mode`. Two that would be the same get their value too.
pub fn constants(v: &Variable) -> Vec<String> {
    let word = |s: &str| {
        s.chars()
            .map(|c| if c.is_alphanumeric() { c } else { '_' })
            .collect::<String>()
    };
    let plain = v.items.iter().map(|i| word(&i.name)).collect::<Vec<_>>();
    let prefix = word(&v.name);
    let one = |(k, name): (usize, &String)| {
        if plain.iter().filter(|p| *p == name).count() == 1 {
            format!("{prefix}_{name}")
        } else {
            let value = v.items[k].value.to_string().replace('-', "m");
            format!("{prefix}_{name}_{value}")
        }
    };
    plain.iter().enumerate().map(one).collect()
}

/// Names that C cannot tell apart, by variable.
pub(crate) fn clashes(variables: &[Variable]) -> Vec<(usize, &'static str, String)> {
    let names: HashSet<&str> = variables.iter().map(|v| v.name.as_str()).collect();
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for (i, v) in variables.iter().enumerate() {
        let mut dots = v.name.match_indices('.').map(|(at, _)| &v.name[..at]);
        if let Some(message) = dots.find(|m| names.contains(m)) {
            let text = format!("{message} is a variable: it cannot have signals too");
            found.push((i, "name", text));
        }
        if v.ty == Type::Enumeration {
            for c in constants(v) {
                if names.contains(c.as_str()) || !seen.insert(c.clone()) {
                    found.push((i, "items", format!("C has two things called {c}")));
                }
            }
        }
    }
    found
}

/// A piece of code of a chart.
struct Piece<'a> {
    kind: &'static str,
    index: usize,
    field: &'static str,
    /// The state `after()` and `elapsed()` are about.
    state: usize,
    text: &'a str,
}

/// The C function of a piece of code.
pub(crate) fn function(kind: &str, index: usize, field: &str) -> String {
    format!("{kind}_{index}_{field}")
}

fn pieces(chart: &Chart) -> Vec<Piece<'_>> {
    let states: HashMap<_, _> = chart
        .states
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id.as_str(), i))
        .collect();
    let mut all = Vec::new();
    let mut add = |kind, index, field, state, text| {
        if !str::trim(text).is_empty() {
            all.push(Piece {
                kind,
                index,
                field,
                state,
                text,
            });
        }
    };
    for (i, s) in chart.states.iter().enumerate() {
        add("state", i, "entry", i, &s.entry);
        add("state", i, "during", i, &s.during);
        add("state", i, "exit", i, &s.exit);
    }
    for (i, t) in chart.transitions.iter().enumerate() {
        let from = states.get(t.from.as_str()).copied().unwrap_or_default();
        add("transition", i, "guard", from, &t.guard);
        add("transition", i, "action", from, &t.action);
    }
    all
}

/// The numbers in the code, for a search to try: not what they mean.
pub(crate) fn numbers(chart: &Chart) -> Vec<f64> {
    let number = |word: &str| {
        if let Some(hex) = word.strip_prefix("0x").or(word.strip_prefix("0X")) {
            let hex = hex.trim_end_matches(['l', 'L', 'u', 'U']);
            return u32::from_str_radix(hex, 16).ok().map(f64::from);
        }
        let word = word.trim_end_matches(['f', 'F', 'l', 'L', 'u', 'U']);
        word.parse::<f64>().ok().filter(|x| x.is_finite())
    };
    pieces(chart)
        .iter()
        .flat_map(|p| {
            p.text
                .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.'))
        })
        .filter(|w| w.starts_with(|c: char| c.is_ascii_digit() || c == '.'))
        .filter_map(number)
        .collect()
}

/// Whether a text may call `held()` or `rising()`, and how often at most.
fn watches(text: &str) -> usize {
    text.matches("held").count() + text.matches("rising").count()
}

/// How many conditions the model has to watch, at most.
pub(crate) fn watched(chart: &Chart) -> usize {
    pieces(chart).iter().map(|p| watches(p.text)).sum()
}

/// The functions of all code of a chart, and `chart_watch`, which looks at
/// the guards that watch a condition whichever state is active.
pub(crate) fn functions(chart: &Chart) -> String {
    let mut c = String::from("\nenum {\n");
    for (i, s) in chart.states.iter().enumerate() {
        let _ = writeln!(c, "    h_state_{} = {i},", s.id);
    }
    c.push_str("};\n");
    for v in chart.variables.iter().filter(|v| v.ty == Type::Enumeration) {
        for (name, item) in constants(v).iter().zip(&v.items) {
            let _ = match i32::try_from(item.value) {
                Ok(value) => writeln!(c, "enum {{ {name} = {value} }};"),
                Err(_) => writeln!(
                    c,
                    "static const int64_t {name} = (int64_t)UINT64_C({});",
                    item.value as u64
                ),
            };
        }
    }
    c.push_str(LANGUAGE);
    for (top, members) in tree(chart.variables.iter().enumerate()) {
        if let Node::Message(members) = members {
            let _ = writeln!(c, "struct h_{top} {{{}}};", declare(&members));
        }
    }
    let pieces = pieces(chart);
    for p in &pieces {
        write_function(&mut c, chart, p);
    }
    c.push_str(LANGUAGE_END);
    c.push_str("\nstatic void chart_watch(Model *m) {\n    (void)m;\n");
    for p in pieces.iter().filter(|p| p.field == "guard") {
        if watches(p.text) > 0 {
            let _ = writeln!(c, "    (void){}(m);", function(p.kind, p.index, p.field));
        }
    }
    c.push_str("}\n");
    c
}

fn write_function(c: &mut String, chart: &Chart, p: &Piece) {
    let guard = p.field == "guard";
    let name = function(p.kind, p.index, p.field);
    let ty = if guard { "bool" } else { "void" };
    let _ = write!(
        c,
        "\nstatic {ty} {name}(Model *h_m) {{\n    enum {{ h_self = {} }};\n    (void)h_m;\n",
        p.state
    );
    // Only what the text may name: a chart can have hundreds of signals.
    let used = |v: &Variable| {
        p.text
            .contains(v.name.split('.').next().unwrap_or_default())
    };
    let used = || {
        let all = chart.variables.iter().enumerate();
        all.filter(|(_, v)| used(v))
    };
    for (top, node) in tree(used()) {
        // A guard changes nothing: it may be looked at any time.
        let _ = match node {
            Node::Variable(i, v) => {
                let constant = if guard { "const " } else { constness(v) };
                let ty = c_type(v.ty);
                writeln!(c, "    {constant}{ty} {top} = {};", field("h_m", i))
            }
            Node::Message(members) => {
                let constant = if guard { "const " } else { "" };
                let values = initialize(&members);
                writeln!(c, "    {constant}struct h_{top} {top} = {values};")
            }
        };
    }
    // What is missing at the end of the text is found after it, so that the
    // place counts up to the end of the function.
    let place = format!("#line 1 \"{PLACE}/{}/{}/{}\"", p.kind, p.index, p.field);
    if guard {
        let _ = write!(
            c,
            "    return (\n{place}\n{}\n\n    );\n}}\n#line 1 \"generated\"\n",
            p.text
        );
        return;
    }
    let _ = write!(
        c,
        "#define return goto h_end\n    {{\n{place}\n{}\n\n    ;}}\n#undef return\n    \
         goto h_end;\nh_end:\n",
        p.text
    );
    for (i, v) in used().filter(|(_, v)| constness(v).is_empty()) {
        let _ = writeln!(c, "    {} = {};", field("h_m", i), v.name);
    }
    // Not allowed inside a function: an error if a `}` is missing.
    let _ = write!(
        c,
        "    ;\n}}\nstatic void {CLOSED}{name}(void);\n#line 1 \"generated\"\n"
    );
}

/// Inputs and parameters cannot be assigned.
fn constness(v: &Variable) -> &'static str {
    match v.causality {
        Causality::Input | Causality::Parameter => "const ",
        Causality::Output | Causality::Local => "",
    }
}

enum Node<'a> {
    Variable(usize, &'a Variable),
    Message(Vec<(&'a str, Node<'a>)>),
}

/// Variables by the parts of their names.
fn tree<'a>(variables: impl Iterator<Item = (usize, &'a Variable)>) -> Vec<(&'a str, Node<'a>)> {
    fn insert<'a>(all: &mut Vec<(&'a str, Node<'a>)>, path: &'a str, i: usize, v: &'a Variable) {
        let Some((first, rest)) = path.split_once('.') else {
            return all.push((path, Node::Variable(i, v)));
        };
        let at = all.iter().position(|(n, _)| *n == first);
        let at = at.unwrap_or_else(|| {
            all.push((first, Node::Message(Vec::new())));
            all.len() - 1
        });
        if let Node::Message(members) = &mut all[at].1 {
            insert(members, rest, i, v);
        }
    }
    let mut all = Vec::new();
    for (i, v) in variables {
        insert(&mut all, &v.name, i, v);
    }
    all
}

fn declare(members: &[(&str, Node)]) -> String {
    let one = |(name, node): &(&str, Node)| match node {
        Node::Variable(_, v) => format!(" {}{} {name};", constness(v), c_type(v.ty)),
        Node::Message(m) => format!(" struct {{{}}} {name};", declare(m)),
    };
    members.iter().map(one).collect::<String>() + " "
}

fn initialize(members: &[(&str, Node)]) -> String {
    let one = |(name, node): &(&str, Node)| match node {
        Node::Variable(i, _) => format!(".{name} = {}", field("h_m", *i)),
        Node::Message(m) => format!(".{name} = {}", initialize(m)),
    };
    let all: Vec<_> = members.iter().map(one).collect();
    format!("{{{}}}", all.join(", "))
}

/// What a C compiler (GCC, Clang or MSVC) says is wrong with the code of a
/// chart, from its messages. Warnings count: they are what C lets pass and
/// a chart should not, such as a number with a fraction in an integer.
pub fn diagnostics(output: &str) -> Vec<Problem> {
    let mut found: Vec<(bool, Problem)> = Vec::new();
    // GCC names the line of a macro such as `active` first, then in a note
    // the one that uses it.
    let mut in_macro = None;
    for line in output.lines() {
        let said = message(line);
        let Some((kind, index, field, row)) = place(line) else {
            in_macro = said.or(in_macro);
            continue;
        };
        let used = line.contains("note: in expansion of macro");
        let Some((error, text)) = said.or_else(|| in_macro.take().filter(|_| used)) else {
            continue;
        };
        let p = Problem {
            kind,
            index,
            field,
            message: if row > 1 {
                format!("line {row}: {text}")
            } else {
                text
            },
        };
        // One of a piece of code is enough to go on with: an error, if any.
        let same = |q: &Problem| (q.kind, q.index, q.field) == (kind, index, field);
        match found.iter_mut().find(|(_, q)| same(q)) {
            None => found.push((error, p)),
            Some(old) if error && !old.0 => *old = (error, p),
            Some(_) => {}
        }
    }
    found.into_iter().map(|(_, p)| p).collect()
}

/// The piece of code a message is about, and the line in it.
fn place(line: &str) -> Option<(&'static str, usize, &'static str, usize)> {
    let line = line.replace('\\', "/");
    let mut parts = line.split_once(&format!("{PLACE}/"))?.1.splitn(3, '/');
    let kind = Problem::name(parts.next()?)?;
    let index = parts.next()?.parse().ok()?;
    let rest = parts.next()?;
    let (field, rest) = rest.split_at(rest.find([':', '('])?);
    let mut numbers = rest[1..].split(|c: char| !c.is_ascii_digit());
    Some((
        kind,
        index,
        Problem::name(field)?,
        numbers.next()?.parse().ok()?,
    ))
}

/// Whether a message is an error, and its text: `...:1:5: error: text`,
/// `...(1): warning C4244: text`.
fn message(line: &str) -> Option<(bool, String)> {
    let after = |word| line.find(word).map(|at| (at, word == ": warning"));
    let starts = [": error", ": fatal error", ": warning"];
    let (at, warning) = starts.into_iter().filter_map(after).min()?;
    let text = line[at + 2..].split_once(": ")?.1.trim();
    if text.contains(CLOSED) {
        return (!warning).then(|| (true, "a } is missing".into()));
    }
    let harmless = [
        "within '",
        "[-Wunused-variable]",
        "[-Wunused-but-set-variable]",
    ];
    if warning && harmless.iter().any(|h| text.contains(h)) {
        return None;
    }
    let text = text.rsplit_once(" [-W").map_or(text, |(text, _)| text);
    Some((!warning, text.replace("'h_state_", "the state '")))
}
