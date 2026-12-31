//! What the ECUs of a run (or of a log file) did: the messages of the
//! `ecu://` transport, by ECU and variable, for any moment of it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use hilspy_chart::{
    is_region, parse_event, region_name, Causality, Chart, Item, NEVER, REFERENCE_SUFFIX, RX_AGE,
};
use serde::Deserialize;
use serde_json::{Map, Value};

/// Points kept of a variable or message; the oldest go first.
const POINTS: usize = 80_000;
const ENTRIES: usize = 50_000;

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Variable {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub causality: Causality,
    pub fixed: bool,
    pub unit: String,
    pub items: Vec<Item>,
}

impl Variable {
    pub fn is_float(&self) -> bool {
        self.kind.starts_with("Float")
    }

    pub fn is_state(&self) -> bool {
        self.causality == Causality::Output && is_region(&self.name)
    }
}

type Series<T> = Vec<(f64, T)>;

#[derive(Default)]
pub struct Ecu {
    pub variables: Vec<Variable>,
    pub values: HashMap<String, Series<Value>>,
    /// The signals it sends (`Message.Signal`), where they change.
    pub sent: BTreeMap<String, Series<Value>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub t: f64,
    pub ecu: String,
    /// `error` for what went wrong outside the FMU.
    pub category: String,
    pub status: String,
    pub message: String,
}

impl Entry {
    pub fn is_problem(&self) -> bool {
        self.status != "OK"
    }
}

/// A message of a bus.
#[derive(Default)]
pub struct Frames {
    /// The ECU that sends it; empty: something outside the system.
    pub sender: String,
    pub receivers: Vec<String>,
    pub sent: Series<Map<String, Value>>,
    pub count: usize,
}

#[derive(Default)]
pub struct Trace {
    pub start: Option<f64>,
    pub end: f64,
    pub ecus: BTreeMap<String, Ecu>,
    pub log: Vec<Entry>,
    /// By bus and message name.
    pub frames: BTreeMap<(String, String), Frames>,
    /// Where an ECU is not as its reference: the ECU and the signal, or a
    /// whole message.
    pub different: BTreeSet<(String, String)>,
}

fn trim<T>(v: &mut Vec<T>, keep: usize) {
    if v.len() > keep + keep / 4 {
        v.drain(..v.len() - keep);
    }
}

/// The place of the last point at or before `t`.
fn index_at<T>(series: &[(f64, T)], t: f64) -> Option<usize> {
    series.partition_point(|p| p.0 <= t + 1e-9).checked_sub(1)
}

impl Frames {
    /// The time and fields of the message last sent at `t`, and the time
    /// since the one before.
    pub fn at(&self, t: f64) -> Option<(f64, &Map<String, Value>, Option<f64>)> {
        let i = index_at(&self.sent, t)?;
        let (sent, fields) = &self.sent[i];
        let period = i.checked_sub(1).map(|p| sent - self.sent[p].0);
        Some((*sent, fields, period))
    }
}

fn text(fields: &mut Map<String, Value>, name: &str) -> String {
    match fields.remove(name) {
        Some(Value::String(s)) => s,
        _ => String::new(),
    }
}

impl Trace {
    /// Take in one line of a trace; false: it is none.
    pub fn add(&mut self, line: Value) -> bool {
        let Value::Object(mut line) = line else {
            return false;
        };
        let name = text(&mut line, "name");
        let Some(Value::Object(mut f)) = line.remove("fields") else {
            return false;
        };
        let Some(t) = f.get("t").and_then(Value::as_f64) else {
            return false;
        };
        self.start.get_or_insert(t);
        self.end = self.end.max(t);
        let ecu = text(&mut f, "ecu");
        match name.as_str() {
            "ecu.info" => {
                let variables = f.remove("variables").unwrap_or_default();
                self.ecus.entry(ecu).or_default().variables =
                    serde_json::from_value(variables).unwrap_or_default();
            }
            "ecu.values" => {
                let e = self.ecus.entry(ecu).or_default();
                if let Some(Value::Object(values)) = f.remove("values") {
                    for (k, v) in values {
                        let s = e.values.entry(k).or_default();
                        s.push((t, v));
                        trim(s, POINTS);
                    }
                }
            }
            "ecu.message" => {
                let key = (text(&mut f, "bus"), text(&mut f, "message"));
                let sent = text(&mut f, "direction") == "tx";
                if let (true, Some(Value::Object(fields))) = (sent, f.get("fields")) {
                    let e = self.ecus.entry(ecu.clone()).or_default();
                    for (signal, v) in fields {
                        let s = e.sent.entry(format!("{}.{signal}", key.1)).or_default();
                        if s.last().is_none_or(|(_, last)| last != v) {
                            s.push((t, v.clone()));
                            trim(s, POINTS);
                        }
                    }
                }
                if ecu.ends_with(REFERENCE_SUFFIX) {
                    // It is on no bus.
                    return true;
                }
                let frames = self.frames.entry(key).or_default();
                if sent {
                    if frames.sender.is_empty() {
                        // What came before was its own, seen by a receiver.
                        frames.sent.clear();
                        frames.count = 0;
                    }
                    frames.sender = ecu;
                } else {
                    if !frames.receivers.contains(&ecu) {
                        frames.receivers.push(ecu.clone());
                    }
                    if !frames.sender.is_empty() || frames.receivers[0] != ecu {
                        return true;
                    }
                }
                if let Some(Value::Object(fields)) = f.remove("fields") {
                    frames.sent.push((t, fields));
                    frames.count += 1;
                    trim(&mut frames.sent, POINTS / 4);
                }
            }
            "ecu.log" => self.entry(Entry {
                t,
                ecu,
                category: text(&mut f, "category"),
                status: text(&mut f, "status"),
                message: text(&mut f, "message"),
            }),
            "ecu.error" => self.entry(Entry {
                t,
                ecu,
                category: "error".into(),
                status: "Error".into(),
                message: text(&mut f, "message"),
            }),
            "ecu.mismatch" => {
                let (kind, name) = (text(&mut f, "kind"), text(&mut f, "message"));
                let message = match text(&mut f, "signal") {
                    s if s.is_empty() => {
                        self.different.insert((ecu.clone(), name.clone()));
                        format!("{name}: {kind}")
                    }
                    s => {
                        self.different.insert((ecu.clone(), format!("{name}.{s}")));
                        let value = |field| show(&s, f.get(field).unwrap_or(&Value::Null));
                        let (actual, expected) = (value("actual"), value("expected"));
                        format!("{name}.{s} is {actual}, not {expected}")
                    }
                };
                self.entry(Entry {
                    t,
                    ecu,
                    category: "mismatch".into(),
                    status: "Error".into(),
                    message,
                });
            }
            "ecu.compare" => {}
            "ecu.overrun" => {
                let late = f.get("late").and_then(Value::as_f64).unwrap_or_default();
                self.entry(Entry {
                    t,
                    ecu,
                    category: "overrun".into(),
                    status: "Warning".into(),
                    message: format!("the simulation runs {:.0} ms late", late * 1e3),
                });
            }
            _ => return false,
        }
        true
    }

    fn entry(&mut self, e: Entry) {
        self.log.push(e);
        trim(&mut self.log, ENTRIES);
    }

    pub fn is_empty(&self) -> bool {
        self.start.is_none()
    }

    /// A variable's value at `t`.
    pub fn value(&self, ecu: &str, variable: &str, t: f64) -> Option<&Value> {
        let series = self.series(ecu, variable);
        index_at(series, t).map(|i| &series[i].1)
    }

    pub fn series(&self, ecu: &str, variable: &str) -> &[(f64, Value)] {
        self.ecus
            .get(ecu)
            .and_then(|e| e.values.get(variable))
            .map_or(&[], Vec::as_slice)
    }

    /// A signal that an ECU sends.
    pub fn sent(&self, ecu: &str, signal: &str) -> &[(f64, Value)] {
        self.ecus
            .get(ecu)
            .and_then(|e| e.sent.get(signal))
            .map_or(&[], Vec::as_slice)
    }

    /// The ECUs that run beside a reference, with the signals both send.
    pub fn compared(&self) -> Vec<(String, String)> {
        let mut all = Vec::new();
        for (name, reference) in &self.ecus {
            let Some(ecu) = name.strip_suffix(REFERENCE_SUFFIX) else {
                continue;
            };
            let Some(own) = self.ecus.get(ecu) else {
                continue;
            };
            let signals: BTreeSet<_> = reference.sent.keys().chain(own.sent.keys()).collect();
            all.extend(signals.into_iter().map(|s| (ecu.to_owned(), s.clone())));
        }
        all
    }

    /// Whether the ECU was found not to be as its reference in this signal.
    pub fn is_different(&self, ecu: &str, signal: &str) -> bool {
        let message = signal.split('.').next().unwrap_or_default();
        self.different
            .iter()
            .any(|(e, s)| e == ecu && (s == signal || s == message))
    }

    /// The states of `chart` that are active in `ecu` at `t`.
    pub fn active(&self, ecu: &str, chart: &Chart, t: f64) -> HashSet<String> {
        let mut active = HashSet::new();
        if self.ecus.contains_key(ecu) {
            self.active_in(ecu, chart, None, chart.parallel, t, &mut active);
        }
        active
    }

    /// The innermost active states, as one text.
    pub fn innermost(&self, ecu: &str, chart: &Chart, t: f64) -> String {
        let active = self.active(ecu, chart, t);
        let inner = |id: &str| {
            !chart
                .states
                .iter()
                .any(|s| s.parent.as_deref() == Some(id) && active.contains(&s.id))
        };
        let names: Vec<&str> = chart
            .states
            .iter()
            .map(|s| s.id.as_str())
            .filter(|id| active.contains(*id) && inner(id))
            .collect();
        names.join(", ")
    }

    fn active_in(
        &self,
        ecu: &str,
        chart: &Chart,
        parent: Option<&str>,
        parallel: bool,
        t: f64,
        out: &mut HashSet<String>,
    ) {
        let now = if parallel {
            None
        } else {
            match self
                .value(ecu, &region_name(parent), t)
                .and_then(Value::as_str)
            {
                Some(s) => Some(s.to_owned()),
                None => return,
            }
        };
        for s in &chart.states {
            if s.parent.as_deref() == parent
                && now.as_ref().is_none_or(|n| *n == s.id)
                && out.insert(s.id.clone())
            {
                self.active_in(ecu, chart, Some(&s.id), s.parallel, t, out);
            }
        }
    }

    /// The transitions (by place in the chart) taken shortly before `t`.
    pub fn recent(&self, ecu: &str, t: f64, within: f64) -> Vec<usize> {
        let end = self.log.partition_point(|e| e.t <= t + 1e-9);
        self.log[..end]
            .iter()
            .rev()
            .take_while(|e| e.t >= t - within)
            .filter(|e| e.ecu == ecu)
            .filter_map(|e| parse_event(&e.message).map(|e| e.transition))
            .collect()
    }

    /// What held a variable between `from` and `to`: value, start and end.
    pub fn spans(&self, ecu: &str, variable: &str, from: f64, to: f64) -> Vec<(String, f64, f64)> {
        let series = self.series(ecu, variable);
        let first = series.partition_point(|p| p.0 <= from).saturating_sub(1);
        let mut out: Vec<(String, f64, f64)> = Vec::new();
        for (i, (t, v)) in series.iter().enumerate().skip(first) {
            if *t > to {
                break;
            }
            let end = series.get(i + 1).map_or(to, |n| n.0.min(to));
            out.push((show(variable, v), t.max(from), end));
        }
        out
    }
}

/// Whether it is the `rx_age` of a message that has not come yet.
pub fn is_never(variable: &str, v: &Value) -> bool {
    variable.ends_with(RX_AGE) && v.as_f64().is_some_and(|x| x >= NEVER)
}

/// The value of a variable as the page shows it.
pub fn show(variable: &str, v: &Value) -> String {
    match v {
        v if is_never(variable, v) => "never".into(),
        Value::Null => "–".into(),
        Value::String(s) => s.clone(),
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                n.to_string()
            } else {
                let s = format!("{:.3}", n.as_f64().unwrap_or(f64::NAN));
                s.trim_end_matches('0').trim_end_matches('.').to_owned()
            }
        }
        v => v.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn trace() -> Trace {
        let mut trace = Trace::default();
        for (name, fields) in [
            (
                "ecu.info",
                json!({"t": 0, "ecu": "A", "variables": [
                {"name": "state", "type": "Enumeration", "causality": "output"}]}),
            ),
            (
                "ecu.values",
                json!({"t": 0, "ecu": "A", "values": {"state": "Off", "v": 1}}),
            ),
            (
                "ecu.values",
                json!({"t": 1, "ecu": "A", "values": {"state": "On", "state.On": "X"}}),
            ),
            (
                "ecu.log",
                json!({"t": 1, "ecu": "A", "status": "OK", "category": "logEvents",
                "message": "t=1.000000 transition 2: Off -> On"}),
            ),
            (
                "ecu.message",
                json!({"t": 1, "ecu": "B", "bus": "c", "direction": "rx",
                "message": "M", "fields": {"s": 1}}),
            ),
            (
                "ecu.message",
                json!({"t": 2, "ecu": "A", "bus": "c", "direction": "tx",
                "message": "M", "fields": {"s": 2}}),
            ),
            (
                "ecu.message",
                json!({"t": 3, "ecu": "B", "bus": "c", "direction": "rx",
                "message": "M", "fields": {"s": 2}}),
            ),
            (
                "ecu.message",
                json!({"t": 4, "ecu": "A", "bus": "c", "direction": "tx",
                "message": "M", "fields": {"s": 3}}),
            ),
        ] {
            assert!(trace.add(json!({"name": name, "fields": fields})));
        }
        assert!(!trace.add(json!({"name": "other", "fields": {"t": 1}})));
        assert!(!trace.add(json!(3)));
        trace
    }

    #[test]
    fn knows_the_active_states_at_any_time() {
        let t = trace();
        let chart = Chart::parse(
            &json!({"name": "C", "step": 1, "states": [
                {"id": "Off"}, {"id": "On"}, {"id": "X", "parent": "On", "parallel": true},
                {"id": "Y", "parent": "X"}, {"id": "Z", "parent": "On"}]})
            .to_string(),
        )
        .unwrap();
        assert_eq!(t.active("A", &chart, 0.5), HashSet::from(["Off".into()]));
        assert_eq!(
            t.active("A", &chart, 1.0),
            HashSet::from(["On".into(), "X".into(), "Y".into()])
        );
        assert_eq!(t.innermost("A", &chart, 1.0), "Y");
        assert!(t.active("B", &chart, 1.0).is_empty());
        assert_eq!(t.recent("A", 1.2, 0.5), [2]);
        assert!(t.recent("A", 0.9, 0.5).is_empty());
        assert_eq!(
            t.spans("A", "state", 0.5, 3.0),
            [("Off".into(), 0.5, 1.0), ("On".into(), 1.0, 3.0)]
        );
    }

    #[test]
    fn says_what_is_not_as_the_reference() {
        let mut t = Trace::default();
        for (name, f) in [
            (
                "ecu.mismatch",
                json!({"t": 1, "ecu": "A", "kind": "value", "message": "M",
                "signal": "S", "expected": 2, "actual": 3}),
            ),
            (
                "ecu.mismatch",
                json!({"t": 2, "ecu": "A", "kind": "missing", "message": "M"}),
            ),
            (
                "ecu.compare",
                json!({"t": 3, "ecu": "A", "frames": 9, "mismatches": 2}),
            ),
        ] {
            assert!(t.add(json!({"name": name, "fields": f})));
        }
        let said: Vec<_> = t.log.iter().map(|e| e.message.as_str()).collect();
        assert_eq!(said, ["M.S is 3, not 2", "M: missing"]);
    }

    #[test]
    fn knows_what_an_ecu_sends_beside_its_reference() {
        let mut t = Trace::default();
        for (at, ecu, v) in [
            (1, "A", 0),
            (1, "A.reference", 0),
            (2, "A", 0),
            (2, "A.reference", 3),
        ] {
            assert!(t.add(
                json!({"name": "ecu.message", "fields": {"t": at, "ecu": ecu, "bus": "c",
                "direction": "tx", "message": "M", "fields": {"s": v}}})
            ));
        }
        assert_eq!(t.compared(), [("A".to_owned(), "M.s".to_owned())]);
        assert_eq!(t.sent("A", "M.s"), [(1.0, json!(0))]);
        assert_eq!(
            t.sent("A.reference", "M.s"),
            [(1.0, json!(0)), (2.0, json!(3))]
        );
        // The reference is on no bus.
        assert_eq!(t.frames[&("c".into(), "M".into())].count, 2);
        assert!(!t.is_different("A", "M.s"));
        t.add(
            json!({"name": "ecu.mismatch", "fields": {"t": 2, "ecu": "A", "kind": "value",
            "bus": "c", "message": "M", "signal": "s", "expected": 3, "actual": 0}}),
        );
        assert!(t.is_different("A", "M.s") && !t.is_different("A", "M.other"));
    }

    #[test]
    fn counts_a_message_once() {
        let t = trace();
        let f = &t.frames[&("c".into(), "M".into())];
        assert_eq!((f.sender.as_str(), f.count), ("A", 2));
        assert_eq!(f.receivers, ["B"]);
        let (sent, fields, period) = f.at(4.5).unwrap();
        assert_eq!((sent, &fields["s"], period), (4.0, &json!(3), Some(2.0)));
        assert!(f.at(1.5).is_none());
    }

    #[test]
    fn shows_numbers_briefly() {
        for (v, s) in [
            (json!(3), "3"),
            (json!(0.1 + 0.2), "0.3"),
            (json!(1e9), "1000000000"),
            (json!("On"), "On"),
            (json!(true), "true"),
        ] {
            assert_eq!(show("x", &v), s);
        }
        assert_eq!(show("M.rx_age", &json!(1e9)), "never");
    }
}
