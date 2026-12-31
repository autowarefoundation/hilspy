//! Whether an ECU does what its reference does.
//!
//! The reference is an ECU of the engine that is on no bus: a [`Wire`] gives
//! it the frames the ECU received, and takes what it sends; a [`Tap`] notes
//! what the ECU sends. Both sides' frames are decoded the same way, so a value is compared as it is on the
//! bus (scaled and rounded), whatever the two calculate with.
//!
//! With the time tolerance T, a frame of the ECU at t needs one of the
//! reference in t-T..t+T and the other way round, one for one; and each of
//! its signals a value the reference's had at some time in t-T..t+T. A
//! signal with a tolerance is a quantity: anything between those values, or
//! as far from them as the tolerance, is right too.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use hilspy_chart::Compare as Config;

use crate::clock::{to_ns, Clock};
use crate::codec::Codec;
use crate::error::Result;
use crate::message::{Message, Packet};
use crate::queue::Queue;
use crate::transport::Transport;
use crate::value::Value;

pub(super) type Fields = Vec<(String, Value)>;

/// The frames of an ECU that is compared, or of its reference, on one bus.
#[derive(Default)]
pub(super) struct Wire {
    /// What the ECU received, for the reference; the two share it.
    pub received: Arc<Queue>,
    pub sent: Arc<Queue>,
}

/// In place of a bus, for the reference.
impl Transport for Wire {
    fn send(&self, packet: &Packet) -> Result<()> {
        self.sent.push(packet.clone());
        Ok(())
    }

    fn recv(&self, timeout: Option<Duration>) -> Result<Option<Packet>> {
        self.received.pop(timeout)
    }
}

/// A transport that notes what it has sent.
pub(super) struct Tap {
    pub transport: Arc<dyn Transport>,
    pub sent: Arc<Queue>,
}

impl Transport for Tap {
    fn start(&self, clock: Option<&Clock>) -> Result<()> {
        self.transport.start(clock)
    }

    fn send(&self, packet: &Packet) -> Result<()> {
        self.transport.send(packet)?;
        self.sent.push(packet.clone());
        Ok(())
    }

    fn recv(&self, timeout: Option<Duration>) -> Result<Option<Packet>> {
        self.transport.recv(timeout)
    }

    fn close(&self) {
        self.transport.close();
    }
}

/// The messages of a packet that have a name.
pub(super) fn decode_known(codec: &mut dyn Codec, packet: Packet) -> Result<Vec<(String, Fields)>> {
    let all = codec.decode(packet)?.into_iter();
    Ok(all.filter_map(|m| Some((m.name?, m.fields))).collect())
}

/// The messages of a packet; one the network description does not know is
/// named by its identifier.
pub(super) fn decode(codec: &mut dyn Codec, packet: Packet) -> Result<Vec<(String, Fields)>> {
    let id = match (packet.can, packet.lin, packet.flexray) {
        (Some(h), _, _) => format!("0x{:X}", h.id),
        (_, Some(h), _) => format!("0x{:X}", h.id),
        (_, _, Some(h)) => format!("slot {}", h.slot),
        _ => "bytes".into(),
    };
    let named = |m: Message| match (m.name, m.packet) {
        (Some(name), _) => (name, m.fields),
        (None, packet) => {
            let data = packet.map(|p| p.data).unwrap_or_default();
            let hex = data.iter().map(|b| format!("{b:02x}")).collect();
            (id.clone(), vec![("data".into(), Value::Str(hex))])
        }
    };
    Ok(codec.decode(packet)?.into_iter().map(named).collect())
}

/// A frame at its time.
type Frame = (i64, Fields);

/// The frames of one message.
#[derive(Default)]
struct Track {
    /// The ECU's whose values are not judged yet.
    pending: VecDeque<Frame>,
    /// The reference's, as far back as they matter.
    expected: VecDeque<Frame>,
    /// Times of the frames without a partner yet.
    alone_actual: VecDeque<i64>,
    alone_expected: VecDeque<i64>,
    /// What is wrong now, so that it is reported once: signals by name.
    wrong: BTreeSet<String>,
    /// `missing` or `extra`, likewise.
    unpaired: Option<&'static str>,
}

/// A difference, reported when it begins.
#[derive(Debug, PartialEq)]
pub(super) struct Mismatch {
    pub at: i64,
    /// `value`, `missing` (the ECU did not send) or `extra` (it did).
    pub kind: &'static str,
    pub bus: usize,
    pub message: String,
    /// The signal, the reference's value and the ECU's.
    pub value: Option<(String, Value, Value)>,
}

pub(super) struct Comparison {
    tolerance: BTreeMap<String, f64>,
    time: i64,
    ignore: BTreeSet<String>,
    tracks: BTreeMap<(usize, String), Track>,
    /// Frames of the ECU judged, and frames of either that were wrong.
    pub frames: i64,
    pub mismatches: i64,
}

impl Comparison {
    pub fn new(config: &Config) -> Result<Self> {
        Ok(Self {
            tolerance: config.tolerance.clone(),
            time: to_ns(config.time_tolerance)?,
            ignore: config.ignore.iter().cloned().collect(),
            tracks: BTreeMap::new(),
            frames: 0,
            mismatches: 0,
        })
    }

    fn track(&mut self, bus: usize, message: String) -> Option<&mut Track> {
        if self.ignore.contains(&message) {
            return None;
        }
        Some(self.tracks.entry((bus, message)).or_default())
    }

    /// The ECU sent a frame.
    pub fn actual(&mut self, at: i64, bus: usize, message: String, fields: Fields) {
        if let Some(t) = self.track(bus, message) {
            t.pending.push_back((at, fields));
            t.alone_actual.push_back(at);
        }
    }

    /// The reference sent a frame.
    pub fn expected(&mut self, at: i64, bus: usize, message: String, fields: Fields) {
        if let Some(t) = self.track(bus, message) {
            t.expected.push_back((at, fields));
            t.alone_expected.push_back(at);
        }
    }

    /// Judge what can be judged, now that all frames until `now` are here.
    pub fn judge(&mut self, now: i64) -> Vec<Mismatch> {
        let mut found = Vec::new();
        let time = self.time;
        for ((bus, message), t) in &mut self.tracks {
            let mut report = |at, kind, value| {
                found.push(Mismatch {
                    at,
                    kind,
                    bus: *bus,
                    message: message.clone(),
                    value,
                });
            };
            while let Some((at, unpaired)) = t.pair(time, now) {
                self.mismatches += i64::from(unpaired.is_some());
                if let Some(kind) = unpaired.filter(|_| t.unpaired != unpaired) {
                    report(at, kind, None);
                }
                t.unpaired = unpaired;
            }
            while t.pending.front().is_some_and(|(at, _)| at + time <= now) {
                let (at, fields) = t.pending.pop_front().expect("there is one");
                self.frames += 1;
                t.forget_before(at - time);
                let within: Vec<&Fields> = t
                    .expected
                    .iter()
                    .take_while(|(e, _)| *e <= at + time)
                    .map(|(_, f)| f)
                    .collect();
                let Some(last) = within.last() else { continue };
                let mut bad = false;
                for (signal, expected) in *last {
                    let full = format!("{message}.{signal}");
                    if self.ignore.contains(&full) {
                        continue;
                    }
                    let actual = field(&fields, signal).unwrap_or(&Value::Null);
                    let right: Vec<&Value> =
                        within.iter().filter_map(|f| field(f, signal)).collect();
                    if is_right(actual, &right, self.tolerance.get(&full).copied()) {
                        t.wrong.remove(signal);
                        continue;
                    }
                    bad = true;
                    if t.wrong.insert(signal.clone()) {
                        let value = (signal.clone(), expected.clone(), actual.clone());
                        report(at, "value", Some(value));
                    }
                }
                self.mismatches += i64::from(bad);
            }
            if t.pending.is_empty() {
                t.forget_before(now - time);
            }
        }
        found.sort_by_key(|m| m.at);
        found
    }
}

impl Track {
    /// Take the next frame, with its partner or, once none can come any more,
    /// alone: its time, and `extra` or `missing` if it is alone.
    fn pair(&mut self, time: i64, now: i64) -> Option<(i64, Option<&'static str>)> {
        let actual = self.alone_actual.front().copied();
        let expected = self.alone_expected.front().copied();
        match (actual, expected) {
            (Some(a), Some(e)) if (a - e).abs() <= time => {
                self.alone_actual.pop_front();
                self.alone_expected.pop_front();
                Some((a, None))
            }
            (Some(a), e) if a + time <= now && e.is_none_or(|e| a < e) => {
                self.alone_actual.pop_front();
                Some((a, Some("extra")))
            }
            (a, Some(e)) if e + time <= now && a.is_none_or(|a| e < a) => {
                self.alone_expected.pop_front();
                Some((e, Some("missing")))
            }
            _ => None,
        }
    }

    /// Drop what the reference sent before the frame that was the last at `at`.
    fn forget_before(&mut self, at: i64) {
        while self.expected.get(1).is_some_and(|(e, _)| *e <= at) {
            self.expected.pop_front();
        }
    }
}

fn field<'a>(fields: &'a Fields, name: &str) -> Option<&'a Value> {
    fields.iter().find(|(n, _)| n == name).map(|(_, v)| v)
}

fn is_right(actual: &Value, right: &[&Value], tolerance: Option<f64>) -> bool {
    if right.contains(&actual) {
        return true;
    }
    let Some(a) = actual.as_f64() else {
        return false;
    };
    let mut numbers = right.iter().filter_map(|v| v.as_f64());
    let Some(tolerance) = tolerance else {
        // 3 and 3.0 are the same.
        return numbers.any(|r| r == a);
    };
    let (low, high) = numbers.fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), r| {
        (l.min(r), h.max(r))
    });
    // What rounding adds to a difference of exactly the tolerance.
    let tolerance = tolerance + 1e-9 * a.abs().max(1.0);
    (low - tolerance..=high + tolerance).contains(&a)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: i64 = 1_000_000;

    fn comparison(json: serde_json::Value) -> Comparison {
        Comparison::new(&serde_json::from_value(json).unwrap()).unwrap()
    }

    fn speed(x: f64) -> Fields {
        vec![("Speed".into(), Value::Float(x))]
    }

    /// Kinds and times (ms) of what is found when frames (ms, value) of the
    /// ECU and the reference are judged every ms.
    fn judge(
        c: &mut Comparison,
        actual: &[(i64, f64)],
        expected: &[(i64, f64)],
    ) -> Vec<(&'static str, i64)> {
        let mut found = Vec::new();
        for ms in 0..200 {
            for (_, x) in actual.iter().filter(|(t, _)| *t == ms) {
                c.actual(ms * MS, 0, "M".into(), speed(*x));
            }
            for (_, x) in expected.iter().filter(|(t, _)| *t == ms) {
                c.expected(ms * MS, 0, "M".into(), speed(*x));
            }
            found.extend(c.judge(ms * MS).into_iter().map(|m| (m.kind, m.at / MS)));
        }
        found
    }

    #[test]
    fn exact_without_tolerances() {
        let right = [(10, 1.0), (20, 2.0), (30, 3.0)];
        let mut c = comparison(serde_json::json!({}));
        assert_eq!(judge(&mut c, &right, &right), []);
        assert_eq!((c.frames, c.mismatches), (3, 0));
        // Reported once while it lasts, and again when it comes back.
        let wrong = [(10, 9.0), (20, 9.0), (30, 3.0), (40, 9.0)];
        let right = [(10, 1.0), (20, 2.0), (30, 3.0), (40, 4.0)];
        let mut c = comparison(serde_json::json!({}));
        assert_eq!(
            judge(&mut c, &wrong, &right),
            [("value", 10), ("value", 40)]
        );
        assert_eq!((c.frames, c.mismatches), (4, 3));
    }

    #[test]
    fn frames_too_few_and_too_many() {
        let right = [(10, 1.0), (20, 1.0), (30, 1.0), (40, 1.0)];
        let mut c = comparison(serde_json::json!({}));
        assert_eq!(judge(&mut c, &right[..2], &right), [("missing", 30)]);
        assert_eq!(c.mismatches, 2);
        let mut c = comparison(serde_json::json!({}));
        assert_eq!(judge(&mut c, &right, &right[..2]), [("extra", 30)]);
        // A frame of its own time is both.
        let mut c = comparison(serde_json::json!({}));
        assert_eq!(
            judge(&mut c, &[(11, 1.0)], &[(10, 1.0)]),
            [("missing", 10), ("extra", 11)]
        );
    }

    #[test]
    fn time_tolerance() {
        let right = [(10, 1.0), (30, 5.0), (50, 9.0)];
        let late = [(15, 1.0), (35, 5.0), (55, 9.0)];
        let early = [(5, 1.0), (25, 5.0), (45, 9.0)];
        for shifted in [&late, &early] {
            let mut c = comparison(serde_json::json!({"time_tolerance": 0.005}));
            assert_eq!(judge(&mut c, shifted, &right), []);
            assert_eq!((c.frames, c.mismatches), (3, 0));
            let mut c = comparison(serde_json::json!({"time_tolerance": 0.004}));
            assert_ne!(judge(&mut c, shifted, &right), []);
        }
        // A value the reference had only longer ago is wrong.
        let stale = [(10, 1.0), (30, 1.0), (50, 1.0)];
        let mut c = comparison(serde_json::json!({"time_tolerance": 0.005}));
        assert_eq!(judge(&mut c, &stale, &right), [("value", 50)]);
    }

    #[test]
    fn tolerance_and_ignore() {
        let right = [(10, 1.0), (20, 2.0)];
        let near = [(10, 1.1), (20, 1.9)];
        let mut c = comparison(serde_json::json!({"tolerance": {"M.Speed": 0.1}}));
        assert_eq!(judge(&mut c, &near, &right), []);
        let mut c = comparison(serde_json::json!({"tolerance": {"M.Speed": 0.09}}));
        assert_eq!(judge(&mut c, &near, &right), [("value", 10)]);
        let mut c = comparison(serde_json::json!({"ignore": ["M.Speed"]}));
        assert_eq!(judge(&mut c, &near, &right), []);
        assert_eq!(judge(&mut c, &near, &[]), [("extra", 10)]);
        let mut c = comparison(serde_json::json!({"ignore": ["M"]}));
        assert_eq!(judge(&mut c, &near, &[]), []);
        assert_eq!(c.frames, 0);
    }
}
