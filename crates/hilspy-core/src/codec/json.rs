//! `json`: messages as JSON lines, one object `{"name": ..., "fields":
//! {...}}` per line; the messages of the `ecu://` transport. Over `file://`
//! or `tcp://` it records and carries messages in a form other tools read.
//!
//! Lines may be split across packets (one decoder per packet source). A line
//! that is not such an object is a decode error.

use std::collections::HashMap;

use super::Codec;
use crate::error::{Error, Result};
use crate::message::{Message, Packet};
use crate::url::CodecSpec;
use crate::value::{from_json, to_json, Value};

/// Longest line kept while waiting for its end.
const MAX_LINE: usize = 1 << 24;

pub(crate) struct Json {
    buffers: HashMap<Option<u64>, Vec<u8>>,
}

impl Json {
    pub(crate) fn open(spec: CodecSpec) -> Result<Self> {
        if spec.argument.is_some() {
            return Err(Error::Config("the json codec takes no argument".into()));
        }
        spec.options.finish("the json codec")?;
        Ok(Self {
            buffers: HashMap::new(),
        })
    }
}

/// A message as a line, with its newline.
pub(crate) fn line(name: &str, fields: &[(String, Value)]) -> Vec<u8> {
    let fields: serde_json::Map<_, _> = fields
        .iter()
        .map(|(k, v)| (k.clone(), to_json(v)))
        .collect();
    let mut line = serde_json::json!({ "name": name, "fields": fields }).to_string();
    line.push('\n');
    line.into_bytes()
}

/// The name and fields of a line.
pub(crate) fn parse(line: &[u8]) -> Result<(String, Vec<(String, Value)>)> {
    let bad = || Error::decode("not a JSON message ({\"name\": ..., \"fields\": {...}})");
    let v: serde_json::Value = serde_json::from_slice(line).map_err(|_| bad())?;
    let serde_json::Value::Object(mut o) = v else {
        return Err(bad());
    };
    let Some(serde_json::Value::String(name)) = o.remove("name") else {
        return Err(bad());
    };
    let fields = match o.remove("fields").map(from_json) {
        Some(Value::Map(f)) => f,
        None => Vec::new(),
        Some(_) => return Err(bad()),
    };
    Ok((name, fields))
}

impl Codec for Json {
    fn encode(&mut self, message: &Message) -> Result<Vec<Packet>> {
        let name = message.name.as_deref().unwrap_or_default();
        let mut p = Packet::bytes(line(name, &message.fields));
        p.timestamp = message.timestamp();
        Ok(vec![p])
    }

    fn decode(&mut self, packet: Packet) -> Result<Vec<Message>> {
        let buffer = self.buffers.entry(packet.source).or_default();
        buffer.extend_from_slice(&packet.data);
        let mut out = Vec::new();
        let mut error = None;
        let Some(end) = buffer.iter().rposition(|b| *b == b'\n') else {
            if buffer.len() > MAX_LINE {
                buffer.clear();
                return Err(Error::decode("a JSON line is too long"));
            }
            return Ok(out);
        };
        let lines: Vec<u8> = buffer.drain(..=end).collect();
        for l in lines.split(|b| *b == b'\n') {
            if l.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            match parse(l) {
                Ok((name, fields)) => out.push(Message {
                    name: Some(name),
                    fields,
                    packet: Some(Packet {
                        data: l.to_vec(),
                        ..packet.clone()
                    }),
                }),
                Err(e) => error = Some(e),
            }
        }
        match error {
            // The good lines beside a bad one are not lost.
            Some(e) if out.is_empty() => Err(e),
            _ => Ok(out),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Options;

    fn codec() -> Json {
        Json::open(CodecSpec::parse("json", Options::new()).unwrap()).unwrap()
    }

    #[test]
    fn round_trips_across_split_packets() {
        let mut c = codec();
        let m = Message::new(
            "ecu.values",
            vec![
                ("t".into(), Value::Float(0.25)),
                (
                    "values".into(),
                    Value::Map(vec![("on".into(), Value::Bool(true))]),
                ),
                ("text".into(), Value::Str("a\nb \"é\"".into())),
            ],
        );
        let data = c.encode(&m).unwrap().remove(0).data;
        let (a, b) = data.split_at(9);
        assert!(c.decode(Packet::bytes(a)).unwrap().is_empty());
        let mut rest = b.to_vec();
        rest.extend_from_slice(b"{\"name\": \"x\"}\n");
        let got = c.decode(Packet::bytes(rest)).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].name.as_deref(), Some("ecu.values"));
        for (name, value) in &m.fields {
            assert_eq!(got[0].field(name), Some(value));
        }
        assert_eq!(got[1].name.as_deref(), Some("x"));
        assert!(got[1].fields.is_empty());
    }

    #[test]
    fn rejects_other_json() {
        let mut c = codec();
        assert!(c.decode(Packet::bytes(b"[1]\n".to_vec())).is_err());
        assert!(c.decode(Packet::bytes(b"nope\n".to_vec())).is_err());
        assert!(c
            .decode(Packet::bytes(b"{\"name\":\"a\",\"fields\":3}\n".to_vec()))
            .is_err());
    }
}
