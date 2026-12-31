//! Of a chart alone; an ECU beside its reference is in `tests/test_fuzz.py`.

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
    let Some(r) = report(door(), json!({"seconds": 600, "runs": 200_000})) else {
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
    let Some(found) = report(door(), json!({"seconds": 600, "runs": 200_000})) else {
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

#[test]
fn finds_where_an_ecu_is_not_as_its_reference() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
    let chart = |limit: &str| {
        let guard = format!("Speed.Value > {limit} && Speed.rx_age < 0.1 && on");
        json!({
            "name": "Limit", "step": 0.01, "initial": "A",
            "variables": [
                {"name": "on", "causality": "input", "type": "Boolean"},
                {"name": "Speed.Value", "causality": "input", "type": "Float64"},
                {"name": "Speed.rx_age", "causality": "input", "type": "Float64"},
                {"name": "Alarm.On", "causality": "output", "type": "Boolean"}
            ],
            "states": [{"id": "A"}, {"id": "B", "entry": "Alarm.On = true;"}],
            "transitions": [{"from": "A", "to": "B", "guard": guard}]
        })
        .to_string()
    };
    write(
        "net.dbc",
        r#"VERSION ""
BU_: X Y
BO_ 1 Speed: 2 Y
 SG_ Value : 0|16@1+ (0.5,0) [0|400] "" X
BO_ 2 Alarm: 1 X
 SG_ On : 0|1@1+ (1,0) [0|1] "" Y
BA_DEF_ BO_ "GenMsgCycleTime" INT 0 10000;
BA_DEF_DEF_ "GenMsgCycleTime" 0;
BA_ "GenMsgCycleTime" BO_ 1 20;
BA_ "GenMsgCycleTime" BO_ 2 10;
"#,
    );
    write("right.chart.json", &chart("250"));
    write("ecu.chart.json", &chart("251"));
    write(
        "system.json",
        &json!({
            "buses": {"can0": {"url": "can://none", "codec": "dbc:net.dbc"}},
            "ecus": {"X": {"model": "ecu.chart.json", "node": "X"}},
            "compare": {"X": {"reference": {"model": "right.chart.json"}}}
        })
        .to_string(),
    );
    let (path, current) = (dir.path().join("system.json"), dir.path().join("current"));
    let search = Search::parse(r#"{"seconds": 600, "runs": 1000}"#).unwrap();
    let found = match contrast(&path, None, &search, &current) {
        Err(e) if e.to_string().contains("needs a C compiler") => return,
        r => r.unwrap(),
    };
    // By the seed and the runs alone, not by how fast it is.
    assert_eq!(contrast(&path, None, &search, &current).unwrap(), found);
    let r: serde_json::Value = serde_json::from_str(&found).unwrap();
    let d = &r["differences"][0];
    assert_eq!((&d["kind"], &d["signal"]), (&json!("value"), &json!("On")));
    // The value is one that the signal can have.
    let speed = d["inputs"].to_string();
    assert!(speed.contains("250.5") || speed.contains("251"), "{speed}");

    let trace = dir.path().join("trace.jsonl");
    let again = || -> serde_json::Value {
        let r = replay_contrast(&path, None, &found, &current, Some(&trace)).unwrap();
        serde_json::from_str(&r).unwrap()
    };
    assert_eq!(again()["failed"].as_array().unwrap().len(), 1);
    let lines = std::fs::read_to_string(&trace).unwrap();
    for what in ["ecu.info", "ecu.values", "ecu.message", "ecu.mismatch"] {
        assert!(lines.contains(what), "{what}");
    }
    write("ecu.chart.json", &chart("250"));
    assert_eq!(again(), json!({"replayed": 1, "failed": []}));
}
