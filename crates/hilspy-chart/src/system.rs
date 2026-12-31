//! A system: ECUs on buses, as a JSON file.

use std::collections::BTreeMap;

use crate::chart::{check_period, Item};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The input `Message.rx_age`: seconds since the message was last received.
pub const RX_AGE: &str = "rx_age";
/// `rx_age` before the first reception.
pub const NEVER: f64 = 1e9;
/// The boolean output `Message.tx_enable`: whether the message is sent.
pub const TX_ENABLE: &str = "tx_enable";

/// The end of the name of a chart file.
pub const CHART_SUFFIX: &str = ".chart.json";

/// Whether a model file is a chart; else it is an FMU.
pub fn is_chart(model: &str) -> bool {
    model.ends_with(CHART_SUFFIX)
}

/// A bus, as `hilspy.open` takes it. The DBC or FIBEX file in `codec` is
/// relative to the system file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Bus {
    pub url: String,
    pub codec: String,
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub options: Map<String, Value>,
}

/// A virtual ECU: an FMU, the chart to build one from, or embedded code.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Ecu {
    /// `*.fmu` or `*.chart.json`, relative to the system file.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// Instead of a model: the program, and its arguments, that is the ECU's
    /// embedded code built for this computer (`hilspy_sil.h`). A program
    /// with a `/` is relative to the system file; it runs in its directory.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// Seconds on the wall clock the program may take for one step.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<f64>,
    /// Seconds between its steps; by default what the FMU suggests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<f64>,
    /// The buses it is connected to; by default the only one.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub buses: Vec<String>,
    /// Its node in the network description: the codec's `ecu` option, so
    /// it sends and receives what the description says.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// Start values of parameters and inputs.
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub start: Map<String, Value>,
    /// The bus signal (`Message.Signal`) of FMU variables not named so.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub signals: BTreeMap<String, String>,
    /// Seconds between sends of a message; by default what the network
    /// description says.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub cycle: BTreeMap<String, f64>,
    /// What the FMU logs: all of it (default), nothing, or the categories
    /// of its model description listed here.
    #[serde(skip_serializing_if = "Logging::is_default")]
    pub log: Logging,
}

impl Ecu {
    /// What can be wrong without a look at the model.
    fn check(&self) -> Result<(), String> {
        if let Some(s) = self.step {
            check_period("the step", s)?;
        }
        if self.command.is_empty() {
            if self.timeout.is_some() {
                return Err("timeout: only a command has one".into());
            }
        } else {
            if !self.model.is_empty() {
                return Err("it has a model or a command, not both".into());
            }
            if !self.signals.is_empty() || !self.cycle.is_empty() || !self.log.is_default() {
                return Err("signals, cycle and log are of a model, not of a command".into());
            }
            if let Some(s) = self.timeout {
                check_period("the timeout", s)?;
            }
            for (input, value) in &self.start {
                // It goes into a line of text, and into a buffer in C.
                if input.is_empty() || input.len() > 255 || input.contains(char::is_whitespace) {
                    return Err(format!(
                        "start: {input:?} is not a name of up to 255 bytes without spaces"
                    ));
                }
                if !value.is_number() && !value.is_boolean() {
                    return Err(format!("start: {input:?} is not a number or a boolean"));
                }
            }
        }
        for (message, s) in &self.cycle {
            check_period(&format!("cycle: that of {message}"), *s)?;
        }
        match self.signals.values().find(|s| !s.contains('.')) {
            Some(s) => Err(format!("signals: {s:?} is not Message.Signal")),
            None => Ok(()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Logging {
    All(bool),
    Categories(Vec<String>),
}

impl Default for Logging {
    fn default() -> Self {
        Logging::All(true)
    }
}

impl Logging {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// What the name of the ECU a comparison adds ends with.
pub const REFERENCE_SUFFIX: &str = ".reference";

/// A check that an ECU does what a reference does: the reference gets the
/// same frames and inputs, and what it would send is compared with what the
/// ECU sends.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Compare {
    /// The model that is right by definition; `node` and `buses` are the
    /// ECU's.
    pub reference: Ecu,
    /// How far a signal (`Message.Signal`) may be from the reference's.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub tolerance: BTreeMap<String, f64>,
    /// Seconds a frame may come before or after the reference's.
    pub time_tolerance: f64,
    /// Messages (`Message`) and signals (`Message.Signal`) not compared.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ignore: Vec<String>,
}

impl Compare {
    fn check(&self) -> Result<(), String> {
        let r = &self.reference;
        if r.model.is_empty() {
            return Err("the reference needs a model".into());
        }
        if r.node.is_some() || !r.buses.is_empty() {
            return Err("node and buses of the reference are the ECU's".into());
        }
        r.check()?;
        for (signal, t) in &self.tolerance {
            if !signal.contains('.') || !(0.0..f64::INFINITY).contains(t) {
                return Err(format!(
                    "tolerance: {signal:?}: {t} is not Message.Signal and a number from 0"
                ));
            }
        }
        if !(0.0..=3600.0).contains(&self.time_tolerance) {
            return Err("time_tolerance is between 0 and 3600 seconds".into());
        }
        Ok(())
    }
}

/// What the network description of a bus says, for the editor.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Network {
    pub nodes: Vec<String>,
    pub messages: Vec<Message>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub name: String,
    pub comment: String,
    pub transmitters: Vec<String>,
    pub receivers: Vec<String>,
    /// Seconds.
    pub cycle: Option<f64>,
    pub signals: Vec<Signal>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Signal {
    pub name: String,
    pub unit: String,
    pub integer: bool,
    pub bits: u32,
    pub comment: String,
    pub choices: Vec<Item>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct System {
    pub description: String,
    pub buses: BTreeMap<String, Bus>,
    pub ecus: BTreeMap<String, Ecu>,
    /// The ECUs checked against a reference.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub compare: BTreeMap<String, Compare>,
}

impl System {
    pub fn parse(json: &str) -> Result<Self, String> {
        let system: Self =
            serde_json::from_str(json).map_err(|e| format!("not a system of ECUs: {e}"))?;
        for (name, ecu) in &system.ecus {
            if let Some(b) = ecu.buses.iter().find(|b| !system.buses.contains_key(*b)) {
                return Err(format!("ECU {name}: unknown bus {b:?}"));
            }
            ecu.check().map_err(|e| format!("ECU {name}: {e}"))?;
        }
        for (name, compare) in &system.compare {
            if !system.ecus.contains_key(name) {
                return Err(format!("compare: unknown ECU {name:?}"));
            }
            let reference = format!("{name}{REFERENCE_SUFFIX}");
            if system.ecus.contains_key(&reference) {
                return Err(format!("compare: {reference:?} names the reference"));
            }
            compare
                .check()
                .map_err(|e| format!("compare: {name}: {e}"))?;
        }
        Ok(system)
    }

    /// The buses of an ECU.
    pub fn buses_of<'a>(&'a self, ecu: &'a Ecu) -> Vec<&'a str> {
        if ecu.buses.is_empty() && self.buses.len() == 1 {
            self.buses.keys().map(String::as_str).collect()
        } else {
            ecu.buses.iter().map(String::as_str).collect()
        }
    }
}
