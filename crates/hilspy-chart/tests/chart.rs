use hilspy_chart::{parse_event, Chart, System};
use serde_json::json;

fn chart(v: serde_json::Value) -> Chart {
    Chart::parse(&v.to_string()).unwrap()
}

fn lamp(guard: &str, action: &str) -> Chart {
    chart(json!({
        "name": "Lamp", "step": 0.01, "initial": "Off",
        "variables": [
            {"name": "Cmd.On", "causality": "input", "type": "Boolean"},
            {"name": "level", "causality": "output", "type": "Float64", "unit": "%"},
            {"name": "count", "type": "Int32"},
            {"name": "limit", "causality": "parameter", "type": "Float64", "start": 5},
            {"name": "mode", "causality": "output", "type": "Enumeration",
             "items": [{"name": "Eco", "value": 1}, {"name": "Max", "value": 2}]}
        ],
        "states": [{"id": "Off"}, {"id": "On", "entry": action}],
        "transitions": [{"from": "Off", "to": "On", "guard": guard}]
    }))
}

/// The messages of what is wrong with a guard or an action.
fn problems(guard: &str, action: &str) -> Vec<String> {
    let c = lamp(guard, action);
    c.check().iter().map(|p| p.describe(&c)).collect()
}

#[test]
fn accepts_the_language() {
    for guard in [
        "",
        "Cmd.On",
        "!Cmd.On && level < 3.5 || count >= 2",
        "after(0.5) && elapsed() < limit",
        r#"mode == "Max" && "Eco" != mode"#,
        "active(Off) && min(count, 3) == 3 && abs(level) > 0.1",
        "if Cmd.On { count > 1 } else { false }",
        "count % 2 == 0 && count / 0 == 0",
        "held(level >= 10.0, 1.0) || held(count, limit) && rising(!Cmd.On)",
        "rising(held(active(On) && time() > 1.0, 0.5))",
    ] {
        assert_eq!(problems(guard, ""), Vec::<String>::new(), "{guard}");
    }
    for action in [
        "level = 1",
        "level += 0.5; count = int(level * 2.0);",
        r#"if count > 3 { mode = "Eco"; } else if Cmd.On { count = 0 } else { level = 2 * limit }"#,
        "level = clamp(level, 0, 100); count = -count + 1",
    ] {
        assert_eq!(problems("", action), Vec::<String>::new(), "{action}");
    }
}

#[test]
fn explains_what_is_wrong() {
    for (guard, action, expected) in [
        ("Cmd.Onn", "", "unknown variable Cmd.Onn"),
        ("level", "", "a condition is a boolean"),
        ("level = 3", "", "not supported"),
        ("Cmd.On &&", "", "syntax error"),
        ("mode == \"Low\"", "", "not one of Eco, Max"),
        ("system(1)", "", "unknown function system()"),
        ("active(Nope)", "", "unknown state Nope"),
        ("\"a\" == \"a\"", "", "cannot compare"),
        ("held(Cmd.On)", "", "takes 2 argument(s), not 1"),
        ("held(level, 1.0)", "", "a condition is a boolean"),
        ("held(Cmd.On, Cmd.On)", "", "takes seconds, not a boolean"),
        ("rising(after(1.0))", "", "is about one state"),
        ("held(elapsed() > 1.0, 1.0)", "", "is about one state"),
        ("", "Cmd.On = true", "is an input"),
        ("", "limit = 1", "unchangeable parameter"),
        ("", "count = 1.5", "round the value"),
        ("", "level", "assignments"),
        ("", "let x = 1;", "only"),
        ("", "level = true", "cannot hold a boolean"),
        ("", "std::process::exit(1)", "assignments"),
        (&"(".repeat(5000), "", "too long or too deeply nested"),
    ] {
        let found = problems(guard, action);
        assert!(
            found.len() == 1 && found[0].contains(expected),
            "{guard} {action}: {found:?}"
        );
    }
}

#[test]
fn checks_names_and_nesting() {
    let c = chart(json!({
        "name": "a b", "step": 0,
        "variables": [{"name": "type"}, {"name": "state"}, {"name": "x"}, {"name": "x"},
                      {"name": "*/ evil"}],
        "states": [{"id": "A", "parent": "B"}, {"id": "B", "parent": "A"}, {"id": "C"},
                   {"id": "C", "parent": "Nowhere"}]
    }));
    let found: Vec<_> = c
        .check()
        .iter()
        .map(|p| (p.kind, p.index, p.field))
        .collect();
    for expected in [
        ("chart", 0, "name"),
        ("chart", 0, "step"),
        ("variable", 0, "name"),
        ("variable", 1, "name"),
        ("variable", 3, "name"),
        ("variable", 4, "name"),
        ("state", 0, "parent"),
        ("state", 3, "id"),
        ("state", 3, "parent"),
    ] {
        assert!(found.contains(&expected), "{expected:?} in {found:?}");
    }

    // Default children, and transitions between parallel regions.
    let c = chart(json!({
        "name": "P", "step": 0.1, "initial": "Run",
        "states": [{"id": "Run", "parallel": true}, {"id": "L", "parent": "Run"},
                   {"id": "R", "parent": "Run"}, {"id": "R1", "parent": "R"}],
        "transitions": [{"from": "L", "to": "R1"}]
    }));
    let found: Vec<_> = c
        .check()
        .iter()
        .map(|p| (p.kind, p.index, p.field))
        .collect();
    assert_eq!(found, [("state", 2, "initial"), ("transition", 0, "to")]);
}

#[test]
fn writes_descriptions_and_escapes_text() {
    let mut c = lamp("Cmd.On && mode != \"Max\"", "");
    c.description = "a <b> & \"c\"\n */".into();
    let files = c.sources().unwrap();
    let text = |path: &str| &files.iter().find(|f| f.path == path).unwrap().text;
    let xml = text("modelDescription.xml");
    assert!(xml.contains("description=\"a &lt;b&gt; &amp; &quot;c&quot;&#10; */\""));
    assert!(xml.contains("<Category name=\"logEvents\""));
    assert!(xml.contains("name=\"Cmd.On\" valueReference=\"1\" causality=\"input\""));
    let source = text("sources/chart.c");
    assert!(source.contains(r#"h_event(m, "transition 0: Off -> On [Cmd.On && mode != \"Max\"]")"#));
    // The chart can be edited again.
    let again = Chart::parse(text(hilspy_chart::CHART_ENTRY)).unwrap();
    assert_eq!(again.description, c.description);
}

#[test]
fn reads_back_logged_transitions() {
    let e = parse_event("t=1.230000 transition 3: Standby -> Active [x[0] > 1]").unwrap();
    assert_eq!((e.time, e.transition), (1.23, 3));
    assert_eq!((e.from.as_str(), e.to.as_str()), ("Standby", "Active"));
    assert_eq!(e.guard, "x[0] > 1");
    assert_eq!(parse_event("t=0.0 transition 0: A -> B").unwrap().guard, "");
    assert!(parse_event("solver restarted").is_none());
}

#[test]
fn system_files() {
    let s = System::parse(
        r#"{"buses": {"can0": {"url": "mem://x", "codec": "raw"}},
            "ecus": {"A": {"model": "a.fmu"}}}"#,
    )
    .unwrap();
    assert_eq!(s.buses_of(&s.ecus["A"]), ["can0"]);
    let e = System::parse(r#"{"ecus": {"A": {"model": "a.fmu", "buses": ["can1"]}}}"#).unwrap_err();
    assert!(e.contains("unknown bus"), "{e}");
    assert!(System::parse(r#"{"ecuz": {}}"#).is_err());
}

#[test]
fn systems_with_embedded_code_and_references() {
    let parse = |ecu: &str, compare: &str| {
        System::parse(&format!(
            r#"{{"ecus": {{"A": {ecu}, "B": {{"model": "b.fmu"}}}}, "compare": {{{compare}}}}}"#
        ))
    };
    let code = r#"{"command": ["./a", "-v"], "start": {"x": 1}, "timeout": 2.0}"#;
    let reference = r#""A": {"reference": {"model": "a.chart.json"}, "time_tolerance": 0.02}"#;
    let s = parse(code, reference).unwrap();
    assert_eq!(s.ecus["A"].command, ["./a", "-v"]);
    assert_eq!(s.compare["A"].time_tolerance, 0.02);
    // The studio keeps what it does not edit, and writes no empty fields.
    let text = serde_json::to_string(&s).unwrap();
    assert_eq!(System::parse(&text).unwrap(), s);
    assert!(!text.contains(r#""model":"""#), "{text}");

    for (ecu, compare, error) in [
        (r#"{"model": "a.fmu", "command": ["a"]}"#, "", "not both"),
        (r#"{"model": "a.fmu", "timeout": 1}"#, "", "timeout"),
        (r#"{"command": ["a"], "cycle": {"M": 1}}"#, "", "of a model"),
        (
            r#"{"command": ["a"], "start": {"a b": 1}}"#,
            "",
            "without spaces",
        ),
        (
            r#"{"command": ["a"], "start": {"a": "b"}}"#,
            "",
            "not a number",
        ),
        (
            code,
            r#""C": {"reference": {"model": "a.fmu"}}"#,
            "unknown ECU",
        ),
        (code, r#""A": {}"#, "needs a model"),
        (
            code,
            r#""A": {"reference": {"model": "a.fmu", "node": "A"}}"#,
            "are the ECU's",
        ),
        (
            code,
            r#""A": {"reference": {"model": "a.fmu"}, "tolerance": {"M.S": -1}}"#,
            "tolerance",
        ),
        (
            code,
            r#""A": {"reference": {"model": "a.fmu"}, "time_tolerance": -1}"#,
            "time_tolerance",
        ),
    ] {
        let e = parse(ecu, compare).unwrap_err();
        assert!(e.contains(error), "{e}");
    }
}
