//! What the network description of a bus says, for the engine and editor.

use std::path::Path;

use hilspy_chart::Bus;
use serde_json::json;

use crate::dbc::Database;
use crate::error::{Error, Result};
use crate::url::CodecSpec;
use crate::value::{from_json, Options};

/// The codec of `bus`, its file found from the directory of the system file.
pub(super) fn codec_of(bus: &Bus, dir: &Path) -> String {
    if let Some((name, file)) = bus.codec.split_once(':') {
        let path = dir.join(file);
        if Path::new(file).is_relative() && path.exists() {
            return format!("{name}:{}", path.display());
        }
    }
    bus.codec.clone()
}

pub(super) fn options_of(bus: &Bus) -> Options {
    bus.options
        .iter()
        .map(|(k, v)| (k.clone(), from_json(v.clone())))
        .collect()
}

/// Parse a bus of a system file.
pub fn parse_bus(json: &str) -> Result<Bus> {
    serde_json::from_str(json).map_err(|e| Error::Config(format!("not a bus: {e}")))
}

/// The messages of `bus`, if its codec takes them from a DBC or FIBEX file.
pub fn load_network(bus: &Bus, dir: &Path) -> Result<Option<Database>> {
    let spec = CodecSpec::parse(&codec_of(bus, dir), options_of(bus))?;
    let mut options = spec.options;
    match (spec.name.as_str(), spec.argument) {
        ("dbc", Some(file)) => Database::from_file(file).map(Some),
        ("fibex", Some(file)) => {
            let channel = options.take_str("channel")?;
            crate::fibex::load(file, channel.as_deref()).map(Some)
        }
        _ => Ok(None),
    }
}

/// The nodes, messages and signals of `bus` as JSON (`null` without a
/// network description).
pub fn describe_network(bus: &Bus, dir: &Path) -> Result<String> {
    let Some(db) = load_network(bus, dir)? else {
        return Ok("null".into());
    };
    let messages: Vec<_> = db
        .messages
        .iter()
        .map(|m| {
            let signals: Vec<_> = m
                .signals
                .iter()
                .map(|s| {
                    json!({
                        "name": s.name,
                        "unit": s.unit,
                        "integer": s.kind.is_integer() && s.factor.fract() == 0.0
                            && s.offset.fract() == 0.0,
                        "bits": s.size,
                        "comment": s.comment.as_deref().unwrap_or_default(),
                        "choices": s.choices.iter()
                            .map(|(value, name)| json!({"name": name, "value": value}))
                            .collect::<Vec<_>>(),
                    })
                })
                .collect();
            json!({
                "name": m.name,
                "comment": m.comment.as_deref().unwrap_or_default(),
                "transmitters": m.transmitters,
                "receivers": m.receivers,
                "cycle": m.cycle_time.map(|d| d.as_secs_f64()),
                "signals": signals,
            })
        })
        .collect();
    Ok(json!({ "nodes": db.ecus(), "messages": messages }).to_string())
}
