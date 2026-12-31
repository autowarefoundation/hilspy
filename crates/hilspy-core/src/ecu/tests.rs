use std::path::Path;
use std::time::Duration;

use hilspy_chart::{Chart, Logging};
use serde_json::json;

use super::build::{check, find_compiler};
use super::fmu::Fmu;
use super::{build_fmu, read};
use crate::{Channel, Clock, Message, Options, Value};

/// FMUs are built with the machine's C compiler; without one there is
/// nothing to test.
fn has_compiler() -> bool {
    let chart = json!({"name": "Probe", "step": 1, "initial": "A", "states": [{"id": "A"}]});
    let dir = tempfile::tempdir().unwrap();
    let chart = Chart::parse(&chart.to_string()).unwrap();
    match build_fmu(&chart, &dir.path().join("x.fmu")) {
        Ok(()) => true,
        Err(e) if e.to_string().contains("needs a C compiler") => {
            eprintln!("skipped: {e}");
            false
        }
        Err(e) => panic!("{e}"),
    }
}

/// A chart's FMU, by variable name.
struct Model {
    fmu: Fmu,
    time: f64,
    step: f64,
}

impl Model {
    fn new(chart: serde_json::Value) -> Self {
        let chart = Chart::parse(&chart.to_string()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("model.fmu");
        build_fmu(&chart, &file).unwrap();
        let mut fmu = Fmu::load(&file, "model", &Logging::All(true)).unwrap();
        fmu.initialize(&[]).unwrap();
        let step = fmu.step.unwrap();
        assert_eq!(step, chart.step);
        Self {
            fmu,
            time: 0.0,
            step,
        }
    }

    fn index(&self, name: &str) -> usize {
        let mut all = self.fmu.variables.iter();
        all.position(|v| v.name == name).expect(name)
    }

    fn set(&mut self, name: &str, value: Value) {
        let i = self.index(name);
        let value = self.fmu.variables[i].convert(&value).unwrap();
        self.fmu.set(i, &value).unwrap();
    }

    fn get(&self, name: &str) -> Value {
        let i = self.index(name);
        self.fmu.variables[i].show(&self.fmu.get(i).unwrap())
    }

    fn text(&self, name: &str) -> String {
        match self.get(name) {
            Value::Str(s) => s,
            v => v.to_string(),
        }
    }

    fn step(&mut self) -> &mut Self {
        self.fmu.step(self.time, self.step).unwrap();
        self.time += self.step;
        self
    }

    fn log(&self) -> Vec<String> {
        let log = self.fmu.take_log();
        assert!(log.iter().all(|e| e.category == "logEvents"));
        log.into_iter().map(|e| e.message).collect()
    }
}

/// Every action appends a digit to `trace`, so its digits are the order
/// things happened in.
fn mark(digit: u32) -> String {
    format!("trace = trace * 10 + {digit};")
}

#[test]
fn runs_nested_and_parallel_states() {
    if !has_compiler() {
        return;
    }
    let mut m = Model::new(json!({
        "name": "Nested", "step": 0.1, "initial": "Off",
        "variables": [
            {"name": "go", "causality": "input", "type": "Boolean"},
            {"name": "stop", "causality": "input", "type": "Boolean"},
            {"name": "trace", "causality": "output", "type": "Float64"}
        ],
        "states": [
            {"id": "Off"},
            {"id": "Run", "parallel": true, "entry": mark(1), "exit": mark(9)},
            {"id": "L", "parent": "Run", "initial": "L1", "entry": mark(2), "exit": mark(8)},
            {"id": "L1", "parent": "L", "entry": mark(3), "exit": mark(7), "during": "trace = 0;"},
            {"id": "L2", "parent": "L"},
            {"id": "R", "parent": "Run", "initial": "R1", "entry": mark(4)},
            {"id": "R1", "parent": "R", "entry": mark(5)},
            {"id": "R2", "parent": "R", "entry": mark(6)}
        ],
        "transitions": [
            {"from": "Off", "to": "R2", "guard": "go", "action": "trace = 0;"},
            {"from": "Run", "to": "Off", "guard": "stop"},
            {"from": "L1", "to": "L2", "guard": "after(0.2)"},
            {"from": "L2", "to": "L2", "guard": "active(R2)", "action": mark(5)},
            {"from": "R2", "to": "R1", "guard": "after(0.3)"}
        ]
    }));
    assert_eq!(m.text("state"), "Off");
    assert_eq!(m.text("state.L"), "-");
    m.step();
    assert_eq!(m.text("state"), "Off");
    m.set("go", Value::Bool(true));
    m.step();
    // Run, then its regions in order: L with its default child, R to R2.
    assert_eq!(m.get("trace"), Value::Float(12346.0));
    assert_eq!(
        (m.text("state.L"), m.text("state.R")),
        ("L1".into(), "R2".into())
    );
    m.step();
    assert_eq!(
        (m.text("state.L"), m.get("trace")),
        ("L1".into(), Value::Float(0.0))
    );
    m.step();
    // after(0.2): two steps after the entry.
    assert_eq!(
        (m.text("state.L"), m.get("trace")),
        ("L2".into(), Value::Float(7.0))
    );
    // Both regions run in one step; L2's guard sees R2 still active.
    m.step();
    assert_eq!(
        (m.text("state.R"), m.get("trace")),
        ("R1".into(), Value::Float(755.0))
    );
    m.set("stop", Value::Bool(true));
    m.set("go", Value::Bool(false));
    m.step();
    assert_eq!(
        (m.text("state"), m.text("state.L")),
        ("Off".into(), "-".into())
    );
    assert_eq!(m.get("trace"), Value::Float(75589.0));
    assert_eq!(
        m.log(),
        [
            "t=0.200000 transition 0: Off -> R2 [go]",
            "t=0.400000 transition 2: L1 -> L2 [after(0.2)]",
            "t=0.500000 transition 3: L2 -> L2 [active(R2)]",
            "t=0.500000 transition 4: R2 -> R1 [after(0.3)]",
            "t=0.600000 transition 1: Run -> Off [stop]",
        ]
    );
}

#[test]
fn a_transition_out_stops_the_other_regions() {
    if !has_compiler() {
        return;
    }
    let mut m = Model::new(json!({
        "name": "Out", "step": 0.1, "initial": "Run",
        "variables": [{"name": "n", "causality": "output", "type": "Int32"}],
        "states": [
            {"id": "Run", "parallel": true},
            {"id": "A", "parent": "Run"},
            {"id": "B", "parent": "Run", "during": "n += 1;"},
            {"id": "End"}
        ],
        "transitions": [{"from": "A", "to": "End", "guard": "n == 2"}]
    }));
    m.step().step();
    assert_eq!((m.text("state"), m.get("n")), ("Run".into(), Value::Int(2)));
    m.step();
    assert_eq!((m.text("state"), m.get("n")), ("End".into(), Value::Int(2)));
}

#[test]
fn code_is_c() {
    if !has_compiler() {
        return;
    }
    let mut m = Model::new(json!({
        "name": "Math", "step": 0.1, "initial": "S",
        "variables": [
            {"name": "x", "causality": "input", "type": "Float64"},
            {"name": "gain", "causality": "parameter", "type": "Float64", "start": 2.5},
            {"name": "y", "causality": "output", "type": "Float64"},
            {"name": "i", "causality": "output", "type": "Int32", "start": 7},
            {"name": "r", "causality": "output", "type": "Int32"},
            {"name": "gear", "causality": "output", "type": "Enumeration", "start": "N",
             "items": [{"name": "P", "value": 0}, {"name": "N", "value": 2}]}
        ],
        "states": [{"id": "S", "during":
            "double wanted = x * gain; /* C99 */\n\
             y = fmin(fmax(wanted, -10), 10);\n\
             for (int k = 0; k < 3; k++) r += k;\n\
             if (x > 0) { gear = gear_P; } else { gear = gear_N; return; }\n\
             i = (int)floor(x) % 2 // the last line needs no end"}]
    }));
    assert_eq!((m.get("i"), m.text("gear")), (Value::Int(7), "N".into()));
    m.set("x", Value::Int(3));
    m.step();
    assert_eq!(m.get("y"), Value::Float(7.5));
    assert_eq!(m.get("r"), Value::Int(3));
    assert_eq!((m.get("i"), m.text("gear")), (Value::Int(1), "P".into()));
    // What was assigned before a `return` stays.
    m.set("x", Value::Int(-4));
    m.step();
    assert_eq!(
        (m.get("y"), m.get("r")),
        (Value::Float(-10.0), Value::Int(6))
    );
    assert_eq!((m.get("i"), m.text("gear")), (Value::Int(1), "N".into()));
}

#[test]
fn the_compiler_checks_the_code() {
    if !has_compiler() {
        return;
    }
    let found = |guard: &str, action: &str| {
        let chart = json!({
            "name": "Lamp", "step": 0.01, "initial": "Off",
            "variables": [
                {"name": "Cmd.On", "causality": "input", "type": "Boolean"},
                {"name": "level", "causality": "output", "type": "Float64"},
                {"name": "count", "type": "Int32"},
                {"name": "limit", "causality": "parameter", "type": "Float64"},
                {"name": "mode", "type": "Enumeration", "items": [{"name": "Eco", "value": 1}]}
            ],
            "states": [{"id": "Off"}, {"id": "On", "entry": action}],
            "transitions": [{"from": "Off", "to": "On", "guard": guard}]
        });
        check(&Chart::parse(&chart.to_string()).unwrap()).unwrap()
    };
    for (guard, action) in [
        ("", ""),
        (
            "Cmd.On && level < 3.5 || count >= 2",
            "level = count; count += 1",
        ),
        (
            "mode == mode_Eco && time() > 1",
            "if (active(Off)) { mode = mode_Eco; }",
        ),
        (
            "held(level >= 10, 1.0) || rising(held(!Cmd.On, limit))",
            "int unused = 1;",
        ),
        ("after(0.5) && elapsed() < limit // why", "/* nothing */"),
    ] {
        assert_eq!(found(guard, action), [], "{guard} {action}");
    }
    for (guard, action, named) in [
        ("Cmd.Onn", "", "Onn"),
        ("Cmd.On &&", "", ""),
        ("(Cmd.On", "", ""),
        ("active(Nope)", "", "Nope"),
        ("mode == \"Eco\"", "", ""),
        ("level = 3", "", ""),
        ("", "Cmd.On = true;", "On"),
        ("", "limit = 1;", "limit"),
        ("", "count = 1.5;", ""),
        ("", "count == 1;", ""),
        ("", "nothing();", "nothing"),
        ("", "if (Cmd.On) { level = 1;", ""),
    ] {
        let found = found(guard, action);
        let place = if action.is_empty() { "guard" } else { "entry" };
        assert_eq!(found.len(), 1, "{guard} {action}: {found:?}");
        assert_eq!(found[0].field, place, "{found:?}");
        assert!(found[0].message.contains(named), "{found:?}");
    }
}

#[test]
fn conditions_are_held_and_rise() {
    if !has_compiler() {
        return;
    }
    let mut m = Model::new(json!({
        "name": "Watch", "step": 0.1, "initial": "Off",
        "variables": [
            {"name": "on", "causality": "input", "type": "Boolean", "start": true},
            {"name": "x", "causality": "input", "type": "Float64"},
            {"name": "limit", "causality": "parameter", "type": "Float64", "start": 0.3},
            {"name": "rises", "causality": "output", "type": "Int32"},
            {"name": "falls", "causality": "output", "type": "Int32"},
            {"name": "late", "causality": "output", "type": "Int32"},
            {"name": "waiting", "causality": "output", "type": "Boolean", "start": true}
        ],
        "states": [
            {"id": "Off", "parallel": true},
            {"id": "Count", "parent": "Off", "during": "
                if (rising(on)) rises++;
                if (rising(!on)) falls++;
                if (rising(held(on, limit))) late++;"},
            {"id": "Wait", "parent": "Off", "initial": "W1"},
            {"id": "W1", "parent": "Wait"},
            {"id": "W2", "parent": "Wait", "entry": "waiting = false;"},
            {"id": "Pressed"}
        ],
        "transitions": [
            {"from": "W1", "to": "W2", "guard": "x > 5"},
            // Not active until then: the time counts all the same.
            {"from": "W2", "to": "Pressed", "guard": "held(x > 1, 0.3)"}
        ]
    }));
    let mut run = |on: bool| {
        m.set("on", Value::Bool(on));
        m.step();
        ["rises", "falls", "late"].map(|n| m.text(n)).join(" ")
    };
    // True from the start on: held, but it did not rise.
    assert_eq!(
        [true; 4].map(&mut run).join(", "),
        "0 0 0, 0 0 0, 0 0 0, 0 0 1"
    );
    assert_eq!(run(false), "0 1 1");
    // A break starts the time again.
    assert_eq!([true; 3].map(&mut run).join(", "), "1 1 1, 1 1 1, 1 1 1");
    assert_eq!(run(false), "1 2 1");
    assert_eq!(
        [true; 4].map(&mut run).join(", "),
        "2 2 1, 2 2 1, 2 2 1, 2 2 2"
    );

    m.set("x", Value::Float(2.0));
    for _ in 0..5 {
        m.step();
    }
    assert_eq!(
        (m.text("state"), m.text("waiting")),
        ("Off".into(), "true".into())
    );
    m.set("x", Value::Float(6.0));
    m.step();
    assert_eq!(m.text("waiting"), "false");
    assert_eq!(m.step().text("state"), "Pressed");
}

const NETWORK: &str = r#"VERSION ""

BU_: Pedal Brake

BO_ 256 Request: 2 Pedal
 SG_ Level : 0|8@1+ (0.5,0) [0|100] "%" Brake
 SG_ Mode : 8|2@1+ (1,0) [0|3] "" Brake

BO_ 512 Status: 1 Brake
 SG_ Active : 0|1@1+ (1,0) [0|1] "" Pedal

BA_DEF_ BO_  "GenMsgCycleTime" INT 0 10000;
BA_DEF_DEF_  "GenMsgCycleTime" 0;
BA_ "GenMsgCycleTime" BO_ 256 20;
VAL_ 256 Mode 0 "Off" 1 "Normal" 2 "Boost" ;
"#;

/// Two ECUs on one bus: the pedal asks, the brake answers and falls back
/// when the request stops coming.
fn write_system(dir: &Path, bus: &str) {
    let pedal = json!({
        "name": "Pedal", "step": 0.01, "initial": "S",
        "variables": [
            {"name": "press", "causality": "input", "type": "Float64"},
            {"name": "cut", "causality": "input", "type": "Boolean"},
            {"name": "Status.Active", "causality": "input", "type": "Boolean"},
            {"name": "Request.Level", "causality": "output", "type": "Float64"},
            {"name": "Request.Mode", "causality": "output", "type": "Enumeration", "items": [
                {"name": "Off", "value": 0}, {"name": "Normal", "value": 1},
                {"name": "Boost", "value": 2}]},
            {"name": "Request.tx_enable", "causality": "output", "type": "Boolean", "start": true}
        ],
        "states": [{"id": "S", "during":
            "Request.Level = press; Request.tx_enable = !cut;\
             Request.Mode = press > 50 ? Request_Mode_Boost : Request_Mode_Normal;"}]
    });
    let brake = json!({
        "name": "Brake", "step": 0.01, "initial": "Idle",
        "variables": [
            {"name": "Request.Level", "causality": "input", "type": "Float64"},
            {"name": "Request.Mode", "causality": "input", "type": "Enumeration", "items": [
                {"name": "Off", "value": 0}, {"name": "Normal", "value": 1},
                {"name": "Boost", "value": 2}]},
            {"name": "Request.rx_age", "causality": "input", "type": "Float64"},
            {"name": "Status.Active", "causality": "output", "type": "Boolean"}
        ],
        "states": [{"id": "Idle", "entry": "Status.Active = false;"},
                   {"id": "Braking", "entry": "Status.Active = true;"}, {"id": "Lost"}],
        "transitions": [
            {"from": "Idle", "to": "Braking", "guard": "Request.Level > 10"},
            {"from": "Braking", "to": "Lost", "guard": "Request.rx_age > 0.1"},
            {"from": "Braking", "to": "Idle", "guard": "Request.Level <= 10"}
        ]
    });
    let system = json!({
        "buses": {"can0": {"url": format!("mem://{bus}"), "codec": "dbc:net.dbc"}},
        "ecus": {
            "Brake": {"model": "brake.chart.json", "node": "Brake"},
            "Pedal": {"model": "pedal.chart.json", "node": "Pedal"}
        }
    });
    std::fs::write(dir.join("net.dbc"), NETWORK).unwrap();
    std::fs::write(dir.join("pedal.chart.json"), pedal.to_string()).unwrap();
    std::fs::write(dir.join("brake.chart.json"), brake.to_string()).unwrap();
    std::fs::write(dir.join("system.json"), system.to_string()).unwrap();
}

fn drain(ch: &Channel) -> Vec<Message> {
    let mut out = Vec::new();
    while let Some(m) = ch.recv(Some(Duration::ZERO)).unwrap() {
        out.push(m);
    }
    out
}

fn text(m: &Message, field: &str) -> String {
    match m.field(field) {
        Some(Value::Str(s)) => s.clone(),
        v => format!("{v:?}"),
    }
}

/// What a variable of an ECU became, with the times.
fn history(trace: &[Message], ecu: &str, variable: &str) -> Vec<(f64, Value)> {
    trace
        .iter()
        .filter(|m| m.name.as_deref() == Some("ecu.values") && text(m, "ecu") == ecu)
        .filter_map(|m| {
            let Some(Value::Map(values)) = m.field("values") else {
                return None;
            };
            let (_, v) = values.iter().find(|(k, _)| k == variable)?;
            Some((m.field("t")?.as_f64()?, v.clone()))
        })
        .collect()
}

#[test]
fn ecus_talk_over_a_bus() {
    if !has_compiler() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    write_system(dir.path(), "t-ecu-talk");
    let url = format!("ecu://{}", dir.path().join("system.json").display());
    let clock = Clock::new(0.0).unwrap();
    // A program on the same bus sees and is seen by the ECUs.
    let codec = format!("dbc:{}", dir.path().join("net.dbc").display());
    let bus = Channel::open("mem://t-ecu-talk", &codec, Options::new()).unwrap();
    let ch = Channel::open_on(&url, "json", Options::new(), Some(clock.clone())).unwrap();
    let start = drain(&ch);
    assert_eq!(
        start
            .iter()
            .filter(|m| m.name.as_deref() == Some("ecu.info"))
            .count(),
        2
    );
    assert_eq!(
        history(&start, "Brake", "state"),
        [(0.0, Value::Str("Idle".into()))]
    );

    clock.advance(0.1).unwrap();
    let frames = drain(&bus);
    let count = |name: &str| {
        frames
            .iter()
            .filter(|m| m.name.as_deref() == Some(name))
            .count()
    };
    // Every 20 ms from the first step on; Status has no cycle: once.
    assert_eq!((count("Request"), count("Status")), (5, 1));

    ch.send(&Message::new(
        "Pedal",
        vec![("press".into(), Value::Int(60))],
    ))
    .unwrap();
    drain(&ch);
    clock.advance(0.1).unwrap();
    let trace = drain(&ch);
    // Pressed at 0.1: the pedal computes it at 0.11 and sends it then (its
    // message is due), the brake sees it one step later.
    let state = history(&trace, "Brake", "state");
    assert_eq!(state.len(), 1);
    assert!((state[0].0 - 0.12).abs() < 1e-9, "{state:?}");
    assert_eq!(state[0].1, Value::Str("Braking".into()));
    assert_eq!(
        history(&trace, "Brake", "Request.Mode"),
        [(state[0].0, Value::Str("Boost".into()))]
    );
    assert_eq!(
        history(&trace, "Pedal", "Status.Active")[0].1,
        Value::Bool(true)
    );
    let log: Vec<_> = trace
        .iter()
        .filter(|m| m.name.as_deref() == Some("ecu.log"))
        .map(|m| (text(m, "ecu"), text(m, "category"), text(m, "message")))
        .collect();
    assert_eq!(
        log,
        [(
            "Brake".into(),
            "logEvents".into(),
            "t=0.120000 transition 0: Idle -> Braking [Request.Level > 10]".into()
        )]
    );

    // The request stops: the brake notices.
    ch.send(&Message::new(
        "Pedal",
        vec![("cut".into(), Value::Bool(true))],
    ))
    .unwrap();
    clock.advance(0.2).unwrap();
    let trace = drain(&ch);
    assert_eq!(
        history(&trace, "Brake", "state")[0].1,
        Value::Str("Lost".into())
    );
    assert!(
        !trace.iter().any(|m| m.name.as_deref() == Some("ecu.error")),
        "{trace:?}"
    );

    // Mistakes are refused at the call.
    for (ecu, field, expected) in [
        ("Horn", "x", "no ECU named"),
        ("Pedal", "x", "no variable named"),
        ("Pedal", "Request.Level", "not an input"),
    ] {
        let e = ch
            .send(&Message::new(ecu, vec![(field.into(), Value::Int(1))]))
            .unwrap_err();
        assert!(e.to_string().contains(expected), "{e}");
    }
    ch.close();
    clock.advance(1.0).unwrap();
    assert!(clock.next_due().is_none());
}

#[test]
fn runs_on_the_wall_clock() {
    if !has_compiler() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    write_system(dir.path(), "t-ecu-wall");
    let url = format!("ecu://{}", dir.path().join("system.json").display());
    let ch = Channel::open(&url, "json", Options::new()).unwrap();
    ch.send(&Message::new(
        "Pedal",
        vec![("press".into(), Value::Int(60))],
    ))
    .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        assert!(std::time::Instant::now() < deadline, "never braked");
        let m = ch.recv(Some(Duration::from_secs(5))).unwrap().unwrap();
        if history(&[m], "Brake", "state")
            .iter()
            .any(|s| s.1 == Value::Str("Braking".into()))
        {
            break;
        }
    }
    ch.close();
}

#[test]
fn explains_bad_systems() {
    let dir = tempfile::tempdir().unwrap();
    let open = |system: serde_json::Value| {
        let file = dir.path().join("system.json");
        std::fs::write(&file, system.to_string()).unwrap();
        let url = format!("ecu://{}", file.display());
        Channel::open(&url, "json", Options::new())
            .err()
            .expect("an error")
            .to_string()
    };
    std::fs::write(dir.path().join("bad.fmu"), b"not a zip").unwrap();
    let chart = json!({"name": "C", "step": 1, "initial": "A",
        "states": [{"id": "A", "entry": "x = 1"}]});
    std::fs::write(dir.path().join("c.chart.json"), chart.to_string()).unwrap();
    for (model, expected) in [
        ("none.fmu", "no such FMU"),
        ("bad.fmu", "not an FMU"),
        ("none.chart.json", "cannot read"),
        ("c.chart.json", "state \"A\", entry: "),
    ] {
        let e = open(json!({"ecus": {"E": {"model": model}}}));
        assert!(e.contains("ECU E") && e.contains(expected), "{e}");
    }
    let e = open(json!({"buses": {"b": {"url": "mem://x", "codec": "dbc:no.dbc"}}}));
    assert!(e.contains("bus b"), "{e}");
    assert!(read(&dir.path().join("bad.fmu"), Chart::parse).is_err());
}

#[test]
fn a_compiler_is_brought_only_where_none_is_installed() {
    let brought = || Some(("zig".into(), vec!["cc".to_owned()]));
    let find = |cc: &str, path: &Path| find_compiler(cc, path.as_os_str(), brought);
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(find("", dir.path()).unwrap(), brought().unwrap());
    let e = find_compiler("", dir.path().as_os_str(), || None).unwrap_err();
    assert!(e.to_string().contains("hilspy[ecu]"), "{e}");
    let gcc = dir
        .path()
        .join(format!("gcc{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(&gcc, "").unwrap();
    assert_eq!(find("", dir.path()).unwrap(), (gcc, Vec::new()));
    let chosen = ("ccache".into(), vec!["gcc".to_owned()]);
    assert_eq!(find("ccache gcc", dir.path()).unwrap(), chosen);
}

#[test]
fn frames_of_embedded_code() {
    use super::process::{frame_text, parse_frame};
    use crate::message::{FlexRayChannel, LinChecksum, Packet};
    let mut fd = Packet::can(0x1234_5678, vec![0, 0xAB, 0xFF]);
    let h = fd.can.as_mut().unwrap();
    (h.fd, h.brs) = (true, true);
    for (bus, packet, text) in [
        (0, Packet::can(0x100, vec![1, 0x20]), "0 can 100 - 0120"),
        (1, Packet::can(0x7FF, vec![]), "1 can 7ff - "),
        (2, fd, "2 can 12345678 -xfb 00abff"),
        (
            0,
            Packet::lin(0x21, LinChecksum::Enhanced, vec![1]),
            "0 lin 21 - 01",
        ),
        (
            0,
            Packet::lin(0x3C, LinChecksum::Classic, vec![1]),
            "0 lin 3c -c 01",
        ),
        (
            0,
            Packet::flexray(5, 63, FlexRayChannel::AB, vec![1, 2]),
            "0 flexray 5 63 3 0102",
        ),
        (3, Packet::bytes(vec![0xFE]), "3 bytes fe"),
        (3, Packet::bytes(vec![]), "3 bytes "),
    ] {
        assert_eq!(frame_text(bus, &packet), text);
        assert_eq!(parse_frame(text), Some((bus, packet)));
    }
    let mut bad = Packet::lin(1, LinChecksum::Enhanced, vec![1]);
    bad.lin.as_mut().unwrap().checksum ^= 1;
    assert_eq!(frame_text(0, &bad), "0 lin 1 -b 01");
    for bad in [
        "",
        "0",
        "0 can zz - 00",
        "0 can 100 - 0",
        "0 can 100 - 0g",
        "x can 100 - 00",
        "0 lin 100 - 00",
        "0 flexray 1 0 0 00",
        "0 flexray 1 0 4 00",
        "0 most 00",
    ] {
        assert_eq!(parse_frame(bad), None, "{bad}");
    }
}
