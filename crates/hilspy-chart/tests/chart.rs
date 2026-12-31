use hilspy_chart::{diagnostics, parse_event, Chart, System};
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

#[test]
fn code_is_c_with_the_variables_of_the_chart() {
    let source = |guard: &str, action: &str| {
        let files = lamp(guard, action).sources().unwrap();
        let file = files.into_iter().find(|f| f.path == "sources/chart.c");
        file.unwrap().text
    };
    let c = source("Cmd.On && rising(level > 1)", "level = 1;");
    for expected in [
        "struct h_Cmd { const bool On; };",
        "enum { mode_Eco = 1 };",
        "const struct h_Cmd Cmd = {.On = h_m->v0};",
        // As it is written, and named for the compiler's messages.
        "#line 1 \"chart-code/transition/0/guard\"\nCmd.On && rising(level > 1)\n",
        "    h_m->v1 = level;",
        // Watched whichever state is active.
        "static void chart_watch(Model *m) {\n    (void)m;\n    (void)transition_0_guard(m);",
    ] {
        assert!(c.contains(expected), "{expected} in {c}");
    }
    // Only what is used, and nothing where there is no code.
    let c = source("", "count++;");
    assert!(!c.contains("Cmd = {") && !c.contains("transition_0_guard"));
}

#[test]
fn enumerations_are_constants() {
    let c = chart(json!({
        "name": "E", "step": 1, "initial": "A", "states": [{"id": "A"}],
        "variables": [
            {"name": "M.Gear", "type": "Enumeration", "items": [
                {"name": "D", "value": 1}, {"name": "< 5", "value": 2}, {"name": "> 5", "value": -3}]},
            {"name": "M_Gear", "type": "Enumeration", "items": [{"name": "D", "value": 1}]},
            {"name": "M"}
        ]
    }));
    let names = hilspy_chart::constants(&c.variables[0]);
    assert_eq!(names, ["M_Gear_D", "M_Gear___5_2", "M_Gear___5_m3"]);
    let found: Vec<_> = c.check().iter().map(|p| p.describe(&c)).collect();
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found[0].contains("M is a variable"), "{found:?}");
    assert!(found[1].contains("two things called M_Gear_D"), "{found:?}");
}

#[test]
fn reads_what_compilers_say() {
    let found = diagnostics(
        "chart-code/state/2/during: In function 'state_2_during':\n\
         chart-code/state/2/during:3:10: error: 'nope' undeclared (first use in this function)\n\
         chart-code/state/2/during:4:1: error: another\n\
         chart-code/transition/0/guard:1:7: note: declared here\n\
         chart-code/transition/0/guard:1:7: warning: '&&' within '||' [-Wlogical-op-parentheses]\n\
         chart-code/transition/1/guard:1:7: warning: an error to come [-Wfloat-conversion]\n\
         D:\\work\\chart-code\\state\\0\\exit(1): error C2065: 'x': undeclared identifier\n\
         chart-code/state/1/entry:1:7: error: use of undeclared identifier 'h_state_Nope'\n\
         sources/chart.c:1:7: warning: ours [-Wunused]\n\
         sources/chart.c:9:7: error: 'h_state_No' undeclared\n\
         sources/chart.c:9:7: note: in definition of macro 'active'\n\
         chart-code/state/3/exit:2:7: note: in expansion of macro 'active'\n",
    );
    let found: Vec<_> = found
        .iter()
        .map(|p| (p.kind, p.index, p.field, p.message.as_str()))
        .collect();
    assert_eq!(
        found,
        [
            (
                "state",
                2,
                "during",
                "line 3: 'nope' undeclared (first use in this function)"
            ),
            ("transition", 1, "guard", "an error to come"),
            ("state", 0, "exit", "'x': undeclared identifier"),
            (
                "state",
                1,
                "entry",
                "use of undeclared identifier the state 'Nope'"
            ),
            ("state", 3, "exit", "line 2: the state 'No' undeclared"),
        ]
    );
    // A page gets them as JSON.
    let p = serde_json::json!({"kind": "state", "index": 1, "field": "exit", "message": "m"});
    let again: hilspy_chart::Problem = serde_json::from_value(p.clone()).unwrap();
    assert_eq!(serde_json::to_value(again).unwrap(), p);
}

#[test]
fn checks_names_and_nesting() {
    let c = chart(json!({
        "name": "a b", "step": 0,
        "variables": [{"name": "double"}, {"name": "state"}, {"name": "x"}, {"name": "x"},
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
    let mut c = lamp("Cmd.On && strlen(\"Max\")", "");
    c.description = "a <b> & \"c\"\n */".into();
    let files = c.sources().unwrap();
    let text = |path: &str| &files.iter().find(|f| f.path == path).unwrap().text;
    let xml = text("modelDescription.xml");
    assert!(xml.contains("description=\"a &lt;b&gt; &amp; &quot;c&quot;&#10; */\""));
    assert!(xml.contains("<Category name=\"logEvents\""));
    assert!(xml.contains("name=\"Cmd.On\" valueReference=\"1\" causality=\"input\""));
    let source = text("sources/chart.c");
    assert!(source.contains(r#"h_event(m, "transition 0: Off -> On [Cmd.On && strlen(\"Max\")]")"#));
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

#[test]
fn numbers_of_the_code() {
    let chart = Chart::parse(
        r#"{"name": "N", "step": 0.1, "initial": "A",
            "variables": [{"name": "x1", "type": "Float64", "start": 7}],
            "states": [{"id": "A", "entry": "x1 = 2.5f;"}, {"id": "B"}],
            "transitions": [{"from": "A", "to": "B",
                "guard": "x1 >= .5 && x1 < 0x1Fu || held(x1 < 2.5, 10)"}]}"#,
    )
    .unwrap();
    assert_eq!(chart.numbers(), [0.5, 2.5, 7.0, 10.0, 31.0]);
}
