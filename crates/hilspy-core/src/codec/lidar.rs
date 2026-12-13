//! `lidar:MODEL`: LiDAR data packets <-> point clouds.
//!
//! `MODEL` names a profile (`pandar_xt32`, `vlp16`, ...; see
//! [`crate::lidar`]). Options:
//!
//! | Option | Default | |
//! | --- | --- | --- |
//! | `profiles` | | a serialized `ProfileSet` file searched before the defaults |
//! | `frame` | `scan` | `scan`: one message per revolution (or frame); `packet`: one per packet |
//! | `phase` | `0` | azimuth (degrees) where a scan starts (rotating sensors) |
//! | `rpm` | profile | rotation speed of encoded scans (rotating sensors) |
//! | `frame_rate` | profile | frames per second of encoded scans (Seyond, Cepton) |
//! | `return_mode` | `strongest` | return mode of encoded packets (single-return) |
//! | `angle_table` | nominal | the sensor's angle table file (Seyond Robin-E1X, Hummingbird) |
//! | `pace` | `true` | send a scan's packets spread over its duration, as the sensor does |
//! | `http` | | `HOST:PORT` to answer a Seyond sensor's HTTP command API on (its port is 8010) |
//! | `data_port` | profile `port` | the UDP data port the command API reports (with `http`) |
//!
//! Decoded messages are named `scan`, with arrays `x`, `y`, `z` (metres;
//! x forward, y left, z up), `intensity`, `channel`, `azimuth` (degrees),
//! `distance` (metres), `return` (index into the return mode's returns) and
//! `time` (seconds after `timestamp`), and scalars `timestamp` (the first
//! firing, seconds since the Unix epoch), `model`, `return_mode`, `rpm` and
//! `packets`. A rotating sensor's scan ends when the azimuth passes
//! `phase`; the first scan after opening is usually partial. A Seyond scan
//! is the packets of one frame index, a Cepton scan a run of frame parity 0
//! followed by one of parity 1 (as the SDK assembles frames). Packets
//! without points (status, messages) decode to nothing.
//!
//! Encoding takes a `scan` with `x`, `y`, `z` (on a rotating sensor each
//! point goes to the channel of the nearest elevation) or `distance`,
//! `azimuth`, `channel` (as decoded; rotating sensors), optional
//! `intensity` and `timestamp` (default: now), and returns the data packets
//! of one revolution, firing column by column, the nearest point per
//! channel and column; or of one frame: Seyond keeps the nearest point per
//! cell of its scan grid (or per angle-table slot), Cepton every point in
//! the field of view. A decoded scan can be sent back unchanged.
//!
//! With `http`, the codec answers what a Seyond SDK client asks a sensor
//! before it reads packets (versions, frame rate, UDP ports, the angle
//! table: [`crate::lidar::command`]), so `get_pcd` or the ROS driver reads
//! the encoded stream live. The UDP ports it reports are `data_port` and the
//! client's address; send the packets there.

use std::collections::HashMap;

use super::Codec;
use crate::error::{Error, Result};
use crate::lidar::{self, Cloud, Decoded, Encoder, Frame, Model, Points};
use crate::message::{now_timestamp, Message, Packet};
use crate::url::CodecSpec;
use crate::value::{Array, Value};

const SCAN: &str = "scan";

#[derive(Default)]
struct Assembly {
    cloud: Cloud,
    /// First firing, nanoseconds since the Unix epoch.
    start: Option<i64>,
    last: Option<f64>,
    packets: i64,
    rpm: Option<u16>,
    return_mode: Option<String>,
    /// Seyond: the frame index of the scan.
    frame: Option<u64>,
    /// Cepton: the frame parity of the last point.
    parity: Option<bool>,
}

pub(crate) struct Lidar {
    model: Model,
    encoder: Encoder,
    per_packet: bool,
    pace: bool,
    phase: f64,
    /// One scan in progress per packet source.
    scans: HashMap<Option<u64>, Assembly>,
    /// The Seyond command API, served while the codec is open.
    _http: Option<lidar::command::CommandServer>,
}

impl Lidar {
    pub(crate) fn open(spec: CodecSpec) -> Result<Self> {
        let mut o = spec.options;
        let name = spec.argument.filter(|a| !a.is_empty()).ok_or_else(|| {
            Error::Config(format!(
                "the lidar codec needs a model: lidar:MODEL (default models: {})",
                lidar::names().join(", ")
            ))
        })?;
        let extra = o.take_str("profiles")?.map(lidar::load).transpose()?;
        let mut model = Model::find(&name, extra.as_deref())?;
        if let Some(path) = o.take_str("angle_table")? {
            let data = std::fs::read(&path)
                .map_err(|e| Error::Config(format!("option angle_table: {path}: {e}")))?;
            model.set_angle_table(&data)?;
        }
        let per_packet = match o.take_str("frame")?.as_deref() {
            None | Some("scan") => false,
            Some("packet") => true,
            Some(other) => {
                return Err(Error::Config(format!(
                    "option frame: {other:?} is not scan or packet"
                )))
            }
        };
        let phase = o.take_f64("phase")?.unwrap_or(0.0);
        if !phase.is_finite() {
            return Err(Error::Config("option phase must be finite".into()));
        }
        let rpm = match (o.take_f64("rpm")?, o.take_f64("frame_rate")?) {
            (Some(_), Some(_)) => {
                return Err(Error::Config(
                    "options rpm and frame_rate set the same scan rate: give one".into(),
                ))
            }
            (rpm, frame_rate) => rpm.or(frame_rate.map(|f| f * 60.0)),
        };
        let return_mode = o.take_str("return_mode")?;
        let pace = o.take_bool("pace", true)?;
        let encoder = Encoder::new(&model, rpm, return_mode.as_deref())?;
        let data_port = o.take_u16("data_port")?;
        let http = match o.take_str("http")? {
            Some(addr) => {
                let port = match data_port {
                    Some(p) => p,
                    None => u16::try_from(model.profile.port).map_err(|_| {
                        Error::Config(format!(
                            "{}: port {} is not a UDP port",
                            model.name(),
                            model.profile.port
                        ))
                    })?,
                };
                let info = model
                    .command_info(encoder.rpm() / 60.0, port)
                    .ok_or_else(|| {
                        Error::Config(format!(
                            "option http: {} is not a Seyond sensor (only they have a command API)",
                            model.name()
                        ))
                    })?;
                Some(lidar::command::CommandServer::start(&addr, info)?)
            }
            None if data_port.is_some() => {
                return Err(Error::Config("option data_port needs option http".into()))
            }
            None => None,
        };
        o.finish("the lidar codec")?;
        Ok(Self {
            model,
            encoder,
            per_packet,
            pace,
            phase,
            scans: HashMap::new(),
            _http: http,
        })
    }

    fn message(&self, a: Assembly, data: Vec<u8>, source: Option<u64>) -> Message {
        let c = a.cloud;
        let start_ns = a.start.unwrap_or_default();
        let start = start_ns as f64 * 1e-9;
        let time = c
            .time
            .iter()
            .map(|t| ((t - start_ns) as f64 * 1e-9) as f32)
            .collect();
        let fields = vec![
            ("timestamp".into(), Value::Float(start)),
            ("model".into(), Value::Str(self.model.name().to_owned())),
            (
                "return_mode".into(),
                a.return_mode.map_or(Value::Null, Value::Str),
            ),
            (
                "rpm".into(),
                a.rpm.map_or(Value::Null, |r| Value::Int(r.into())),
            ),
            ("packets".into(), Value::Int(a.packets)),
            ("x".into(), Value::Array(Array::F32(c.x))),
            ("y".into(), Value::Array(Array::F32(c.y))),
            ("z".into(), Value::Array(Array::F32(c.z))),
            ("intensity".into(), Value::Array(Array::U8(c.intensity))),
            ("channel".into(), Value::Array(Array::U16(c.channel))),
            ("azimuth".into(), Value::Array(Array::F32(c.azimuth))),
            ("distance".into(), Value::Array(Array::F32(c.distance))),
            ("return".into(), Value::Array(Array::U8(c.ret))),
            ("time".into(), Value::Array(Array::F32(time))),
        ];
        Message {
            name: Some(SCAN.into()),
            fields,
            packet: Some(Packet {
                data,
                can: None,
                lin: None,
                flexray: None,
                timestamp: Some(start),
                source,
            }),
        }
    }

    fn decode_scan(&mut self, mut d: Decoded, source: Option<u64>) -> Vec<Message> {
        match std::mem::replace(&mut d.frame, Frame::None) {
            Frame::None => Vec::new(),
            Frame::Azimuth => {
                d.frame = Frame::Azimuth;
                self.decode_revolution(d, source)
            }
            Frame::Index(i) => {
                let mut out = Vec::new();
                let mut st = self.scans.remove(&source).unwrap_or_default();
                if st.frame.is_some_and(|f| f != i) {
                    out.push(self.message(std::mem::take(&mut st), Vec::new(), source));
                }
                st.frame = Some(i);
                self.add(&mut st, d);
                self.scans.insert(source, st);
                out
            }
            Frame::Parity(runs) => {
                let mut out = Vec::new();
                let mut st = self.scans.remove(&source).unwrap_or_default();
                let mut rest = d.cloud;
                let mut taken = 0;
                let mut counted = false;
                st.start
                    .get_or_insert(rest.time.first().copied().unwrap_or(d.timestamp));
                for (index, parity) in runs {
                    if !parity && st.parity == Some(true) {
                        let tail = rest.split_off(index - taken);
                        st.cloud.append(&mut rest);
                        rest = tail;
                        taken = index;
                        out.push(self.message(std::mem::take(&mut st), Vec::new(), source));
                        counted = false;
                    }
                    if !counted {
                        st.packets += 1;
                        counted = true;
                    }
                    st.parity = Some(parity);
                }
                // Points of a cut-off part are timed from their own scan.
                if let Some(t) = rest.time.first() {
                    st.start.get_or_insert(*t);
                }
                st.start.get_or_insert(d.timestamp);
                st.cloud.append(&mut rest);
                st.rpm = d.rpm;
                st.return_mode = Some(d.return_mode.name.clone());
                self.scans.insert(source, st);
                out
            }
        }
    }

    /// Add a whole packet to a scan.
    fn add(&self, st: &mut Assembly, mut d: Decoded) {
        if let Some(g) = d.groups.first() {
            st.start.get_or_insert(g.2);
        }
        st.cloud.append(&mut d.cloud);
        st.packets += 1;
        st.rpm = d.rpm;
        st.return_mode = Some(d.return_mode.name.clone());
    }

    fn decode_revolution(&mut self, d: Decoded, source: Option<u64>) -> Vec<Message> {
        let phase = self.phase;
        let mut out = Vec::new();
        let mut st = self.scans.remove(&source).unwrap_or_default();
        let mut rest = d.cloud;
        let mut taken = 0;
        // The packet counts in the scan its first firing belongs to, and in
        // every scan it starts.
        let mut counted = false;
        for (index, azimuth, time) in d.groups {
            let rel = (azimuth - phase).rem_euclid(360.0);
            if st.last.is_some_and(|last| rel < last) {
                let tail = rest.split_off(index - taken);
                st.cloud.append(&mut rest);
                rest = tail;
                taken = index;
                let done = std::mem::take(&mut st);
                out.push(self.message(done, Vec::new(), source));
                st.packets = 1;
                counted = true;
            }
            if !counted {
                st.packets += 1;
                counted = true;
            }
            st.start.get_or_insert(time);
            st.last = Some(rel);
        }
        st.cloud.append(&mut rest);
        st.rpm = d.rpm;
        st.return_mode = Some(d.return_mode.name.clone());
        self.scans.insert(source, st);
        out
    }
}

/// The numbers of a field, None if absent or null.
fn numbers(fields: &mut Vec<(String, Value)>, name: &str) -> Result<Option<Vec<f64>>> {
    let Some(i) = fields.iter().position(|(n, _)| n == name) else {
        return Ok(None);
    };
    match fields.remove(i).1 {
        Value::Null => Ok(None),
        v => v
            .to_f64_vec()
            .map(Some)
            .ok_or_else(|| Error::encode(format!("field {name}: {v} is not numbers"))),
    }
}

impl Codec for Lidar {
    fn encode(&mut self, message: &Message) -> Result<Vec<Packet>> {
        let name = message.name.as_deref().unwrap_or_default();
        if name != SCAN {
            return Err(Error::NotFound(format!(
                "the lidar codec encodes {SCAN:?} messages, not {name:?}"
            )));
        }
        let mut f = message.fields.clone();
        // Fields decoding reports that encoding derives itself.
        f.retain(|(n, _)| {
            !matches!(
                n.as_str(),
                "time" | "return" | "model" | "return_mode" | "rpm" | "packets"
            )
        });
        let timestamp = match numbers(&mut f, "timestamp")?.as_deref() {
            None => message.timestamp().unwrap_or_else(now_timestamp),
            Some([t]) => *t,
            Some(_) => return Err(Error::encode("field timestamp: expected one number")),
        };
        if !timestamp.is_finite() {
            return Err(Error::encode(format!(
                "field timestamp: {timestamp} is not a finite time"
            )));
        }
        let intensity = numbers(&mut f, "intensity")?;
        let (distance, azimuth, channel) = (
            numbers(&mut f, "distance")?,
            numbers(&mut f, "azimuth")?,
            numbers(&mut f, "channel")?,
        );
        let (x, y, z) = (
            numbers(&mut f, "x")?,
            numbers(&mut f, "y")?,
            numbers(&mut f, "z")?,
        );
        let rotating = self.model.rotating();
        let points = match (distance, azimuth, channel, x, y, z) {
            (_, _, _, Some(x), Some(y), Some(z)) if !rotating => Points::Cartesian { x, y, z },
            (Some(distance), Some(azimuth), Some(channel), ..) if rotating => Points::Polar {
                distance,
                azimuth,
                channel,
            },
            (None, None, None, Some(x), Some(y), Some(z)) => Points::Cartesian { x, y, z },
            _ => {
                return Err(Error::encode(if rotating {
                    "a scan needs x, y and z, or distance, azimuth and channel"
                } else {
                    "a scan needs x, y and z"
                }))
            }
        };
        if let Some((n, _)) = f.first() {
            return Err(Error::encode(format!("a scan has no field {n:?}")));
        }
        self.encoder
            .encode(&self.model, &points, intensity.as_deref(), timestamp)
    }

    fn paced(&self) -> bool {
        self.pace
    }

    fn pace_period(&self) -> Option<std::time::Duration> {
        self.pace
            .then(|| std::time::Duration::from_secs_f64(60.0 / self.encoder.rpm()))
    }

    fn decode(&mut self, packet: Packet) -> Result<Vec<Message>> {
        let decoded = self.model.decode(&packet.data, packet.timestamp)?;
        if decoded.frame == Frame::None {
            return Ok(Vec::new());
        }
        if !self.per_packet {
            return Ok(self.decode_scan(decoded, packet.source));
        }
        let a = Assembly {
            start: decoded.groups.first().map(|g| g.2),
            cloud: decoded.cloud,
            last: None,
            packets: 1,
            rpm: decoded.rpm,
            return_mode: Some(decoded.return_mode.name.clone()),
            ..Assembly::default()
        };
        Ok(vec![self.message(a, packet.data, packet.source)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Options;

    fn codec(spec: &str, options: &[(&str, Value)]) -> Lidar {
        let o: Options = options
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect();
        Lidar::open(CodecSpec::parse(spec, o).unwrap()).unwrap()
    }

    fn arr(v: &[f64]) -> Value {
        Value::Array(Array::F64(v.to_vec()))
    }

    /// A ring of points 10 m away at 0 degrees elevation, every 0.5 degrees.
    fn ring() -> Message {
        let (mut x, mut y, mut z) = (Vec::new(), Vec::new(), Vec::new());
        for i in 0..720 {
            let a = (f64::from(i) * 0.5).to_radians();
            x.push(10.0 * a.cos());
            y.push(-10.0 * a.sin());
            z.push(0.0);
        }
        Message::new(
            "scan",
            vec![
                ("x".into(), arr(&x)),
                ("y".into(), arr(&y)),
                ("z".into(), arr(&z)),
            ],
        )
    }

    fn field<'a>(m: &'a Message, name: &str) -> &'a Value {
        m.field(name).unwrap()
    }

    #[test]
    fn scans_are_cut_at_the_phase() {
        let mut c = codec("lidar:vlp16", &[]);
        let mut scan = ring();
        let mut packets = Vec::new();
        for rev in 0..3 {
            scan.fields.retain(|(n, _)| n != "timestamp");
            scan.fields.push((
                "timestamp".into(),
                Value::Float(1000.0 + f64::from(rev) * 0.1),
            ));
            packets.extend(c.encode(&scan).unwrap());
        }
        let mut out = Vec::new();
        for p in packets {
            out.extend(c.decode(p).unwrap());
        }
        // Revolutions 1 and 2 end when the next starts; 3 is in progress.
        assert_eq!(out.len(), 2);
        for (i, m) in out.iter().enumerate() {
            assert_eq!(m.name.as_deref(), Some("scan"));
            let Value::Array(Array::F32(x)) = field(m, "x") else {
                panic!()
            };
            // One point per 0.5 degrees lands in its own firing column.
            assert_eq!(x.len(), 720);
            assert_eq!(field(m, "model"), &Value::Str("vlp16".into()));
            assert_eq!(field(m, "return_mode"), &Value::Str("strongest".into()));
            let Value::Float(t) = field(m, "timestamp") else {
                panic!()
            };
            assert!((t - (1000.0 + i as f64 * 0.1)).abs() < 1e-5, "{t}");
            assert_eq!(m.timestamp(), Some(*t));
            let Value::Array(Array::F32(time)) = field(m, "time") else {
                panic!()
            };
            assert!(time.iter().all(|t| (0.0..0.1).contains(t)));
            assert!(matches!(field(m, "packets"), Value::Int(n) if *n >= 75));
        }
    }

    #[test]
    fn packet_frames_and_sending_a_scan_back() {
        let mut c = codec(
            "lidar:pandar_xt32",
            &[("frame", Value::Str("packet".into()))],
        );
        let mut scan = ring();
        scan.fields.push(("intensity".into(), arr(&[42.0; 720])));
        scan.fields.push(("timestamp".into(), Value::Float(5.0)));
        let packets = c.encode(&scan).unwrap();
        let decoded: Vec<Message> = packets
            .iter()
            .flat_map(|p| c.decode(p.clone()).unwrap())
            .collect();
        assert_eq!(decoded.len(), packets.len());
        assert_eq!(decoded[3].packet.as_ref().unwrap().data, packets[3].data);
        let points: usize = decoded
            .iter()
            .map(|m| match field(m, "x") {
                Value::Array(a) => a.len(),
                _ => 0,
            })
            .sum();
        // Channel 15 of the XT32 is the one nearest the horizon.
        assert_eq!(points, 720);
        // A decoded message (with every field) encodes back to its points.
        let mut again = codec("lidar:xt32", &[]);
        let repacked = again.encode(&decoded[3]).unwrap();
        let back = again.model.decode(&repacked[3].data, None).unwrap();
        let orig = c.model.decode(&packets[3].data, None).unwrap();
        assert_eq!(back.cloud.channel, orig.cloud.channel);
        assert_eq!(back.cloud.distance, orig.cloud.distance);
        assert_eq!(back.cloud.intensity, vec![42; orig.cloud.len()]);
    }

    #[test]
    fn bad_specs_and_messages() {
        let open = |spec: &str, o: &[(&str, Value)]| {
            let o: Options = o
                .iter()
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect();
            Lidar::open(CodecSpec::parse(spec, o).unwrap())
                .err()
                .unwrap()
                .to_string()
        };
        assert!(open("lidar", &[]).contains("vlp16"));
        assert!(open("lidar:nope", &[]).contains("unknown LiDAR"));
        assert!(open("lidar:vlp16", &[("frame", Value::Str("x".into()))]).contains("frame"));
        assert!(open("lidar:vlp16", &[("typo", Value::Int(1))]).contains("typo"));
        assert!(open(
            "lidar:vlp16",
            &[("profiles", Value::Str("/nonexistent".into()))]
        )
        .contains("/nonexistent"));
        let http = |v: &str| ("http", Value::Str(v.into()));
        assert!(open("lidar:vlp16", &[http("127.0.0.1:0")]).contains("not a Seyond"));
        assert!(open("lidar:robin_w", &[http("nowhere")]).contains("nowhere"));
        assert!(
            open("lidar:robin_w", &[("data_port", Value::Int(9))]).contains("needs option http")
        );
        assert!(open(
            "lidar:robin_w",
            &[http("127.0.0.1:0"), ("data_port", Value::Int(70000))]
        )
        .contains("70000"));
        let c = codec(
            "lidar:robin_e1x",
            &[http("127.0.0.1:0"), ("frame_rate", Value::Int(20))],
        );
        assert!(c._http.as_ref().unwrap().local_addr().port() > 0);
        let mut c = codec("lidar:vlp16", &[("rpm", Value::Str("1200".into()))]);
        assert!(c.encode(&Message::new("cloud", vec![])).is_err());
        assert!(c.encode(&Message::new("scan", vec![])).is_err());
        let mut m = ring();
        m.fields.push(("timestamp".into(), Value::Float(f64::NAN)));
        assert!(c.encode(&m).unwrap_err().to_string().contains("finite"));
        let mut m = ring();
        m.fields.push(("colour".into(), Value::Int(1)));
        assert!(c.encode(&m).unwrap_err().to_string().contains("colour"));
        // 1200 rpm: half as many firings per revolution as at 600.
        assert_eq!(c.encode(&ring()).unwrap().len(), 38);
        assert_eq!(codec("lidar:vlp16", &[]).encode(&ring()).unwrap().len(), 75);
    }
}
