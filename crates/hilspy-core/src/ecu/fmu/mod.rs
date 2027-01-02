//! A co-simulation FMU behind one interface: [`native`], or in a browser
//! (`web`), where only the FMUs of charts run.

#[cfg(not(target_family = "wasm"))]
mod native;
#[cfg(target_family = "wasm")]
mod web;

use std::sync::Mutex;

use hilspy_chart::{Causality, Item};

use crate::error::{Error, Result};
use crate::value::Value;

#[cfg(not(target_family = "wasm"))]
pub(super) use native::{Cover, Fmu, PLATFORM_TUPLE};
#[cfg(target_family = "wasm")]
pub(super) use web::{Cover, Fmu, PLATFORM_TUPLE};

/// The type of a variable, which chooses the functions that access it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Float32,
    Float64,
    Int8,
    UInt8,
    Int16,
    UInt16,
    Int32,
    UInt32,
    Int64,
    UInt64,
    Boolean,
    String,
    Enumeration,
}

#[derive(Clone, Debug)]
pub(super) struct Variable {
    pub name: String,
    pub reference: u32,
    pub kind: Kind,
    pub causality: Causality,
    /// Whether it is set only before the first step.
    pub fixed: bool,
    pub items: Vec<Item>,
    pub unit: Option<String>,
}

impl Variable {
    /// `value` as this variable takes it.
    pub fn convert(&self, value: &Value) -> Result<Value> {
        let bad = || Error::Encode(format!("{} cannot be {value}", self.name));
        let int = |low: i64, high: i64| {
            value
                .as_i64()
                .filter(|i| (low..=high).contains(i))
                .map(Value::Int)
                .ok_or_else(bad)
        };
        match self.kind {
            Kind::Float32 | Kind::Float64 => value.as_f64().map(Value::Float).ok_or_else(bad),
            Kind::Boolean => value
                .as_f64()
                .map(|x| Value::Bool(x != 0.0))
                .ok_or_else(bad),
            Kind::String => match value {
                Value::Str(_) => Ok(value.clone()),
                _ => Err(bad()),
            },
            Kind::Enumeration => match value {
                Value::Str(name) => self
                    .items
                    .iter()
                    .find(|i| i.name == *name)
                    .map(|i| Value::Int(i.value))
                    .ok_or_else(bad),
                _ => int(i64::MIN, i64::MAX),
            },
            Kind::Int8 => int(i8::MIN.into(), i8::MAX.into()),
            Kind::UInt8 => int(0, u8::MAX.into()),
            Kind::Int16 => int(i16::MIN.into(), i16::MAX.into()),
            Kind::UInt16 => int(0, u16::MAX.into()),
            Kind::Int32 => int(i32::MIN.into(), i32::MAX.into()),
            Kind::UInt32 => int(0, u32::MAX.into()),
            Kind::Int64 => int(i64::MIN, i64::MAX),
            Kind::UInt64 => match value {
                Value::UInt(_) => Ok(value.clone()),
                _ => int(0, i64::MAX),
            },
        }
    }

    /// A value as a person reads it: an enumeration's item by name.
    pub fn show(&self, value: &Value) -> Value {
        match value {
            Value::Int(i) if self.kind == Kind::Enumeration => self
                .items
                .iter()
                .find(|item| item.value == *i)
                .map_or_else(|| value.clone(), |item| Value::Str(item.name.clone())),
            _ => value.clone(),
        }
    }
}

/// Something an FMU logged through FMI's `logMessage` callback.
pub(super) struct Entry {
    /// `OK`, `Warning`, `Discard`, `Error` or `Fatal`.
    pub status: &'static str,
    pub category: String,
    pub message: String,
}

/// What an FMU logged since it was last asked.
#[derive(Default)]
struct Log {
    entries: Mutex<Vec<Entry>>,
    /// The categories kept of what is not a problem; all if `None`.
    only: Option<Vec<String>>,
}

impl Log {
    fn add(&self, status: &'static str, category: &str, message: &str) {
        if let (Some(only), "OK") = (&self.only, status) {
            if !only.iter().any(|c| c == category) {
                return;
            }
        }
        let mut log = self.entries.lock().unwrap();
        // More in one step is not a log anyone reads.
        if log.len() < 1000 {
            log.push(Entry {
                status,
                category: category.to_owned(),
                message: message.trim().to_owned(),
            });
        }
    }

    /// The warnings and errors so far, in one line.
    fn complaints(&self) -> String {
        let log = self.entries.lock().unwrap();
        let said: Vec<_> = log
            .iter()
            .filter(|e| e.status != "OK")
            .map(|e| e.message.as_str())
            .collect();
        said.join("; ")
    }
}
