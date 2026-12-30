//! A system: ECUs on buses, as a JSON file.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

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

/// A virtual ECU: an FMU, or the chart to build one from.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Ecu {
    /// `*.fmu` or `*.chart.json`, relative to the system file.
    pub model: String,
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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct System {
    pub description: String,
    pub buses: BTreeMap<String, Bus>,
    pub ecus: BTreeMap<String, Ecu>,
}

impl System {
    pub fn parse(json: &str) -> Result<Self, String> {
        let system: Self =
            serde_json::from_str(json).map_err(|e| format!("not a system of ECUs: {e}"))?;
        for (name, ecu) in &system.ecus {
            if let Some(b) = ecu.buses.iter().find(|b| !system.buses.contains_key(*b)) {
                return Err(format!("ECU {name}: unknown bus {b:?}"));
            }
            if ecu.step.is_some_and(|s| !(1e-4..=3600.0).contains(&s)) {
                return Err(format!(
                    "ECU {name}: the step is between 0.0001 and 3600 seconds"
                ));
            }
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
