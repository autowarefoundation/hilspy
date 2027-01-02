//! Virtual ECUs: FMUs (FMI 2.0 and 3.0 co-simulation) that share buses.
//!
//! `ecu://system.json` with the `json` codec runs the ECUs of a system file
//! ([`hilspy_chart::System`]). An ECU is an FMU: one another tool exported,
//! or one built here from a state chart ([`build_fmu`]). Its inputs and
//! outputs named `Message.Signal` are signals of its buses; see
//! [`engine`] for how a step runs, and `docs/design.md`. Or it is embedded
//! code built for this computer ([`process`]). What an ECU sends can be
//! compared with what a reference would send ([`compare`]). A fuzzer looks
//! for inputs that make a chart's transitions happen, or with which an ECU
//! is not as its reference ([`explore`](mod@explore)).

mod build;
mod compare;
mod engine;
mod explore;
mod fmu;
#[cfg(target_family = "wasm")]
mod host;
mod model;
mod network;
mod process;
#[cfg(test)]
mod tests;

use std::fmt::Display;
use std::path::Path;

use crate::error::{Error, Result};

pub use build::{build_fmu, check_chart, parse_chart};
#[cfg(not(target_family = "wasm"))]
pub use build::{compiler, set_fallback_compiler};
pub(crate) use engine::Ecus;
pub use explore::{contrast, explore, replay, replay_contrast, Search};
pub use hilspy_chart::{CHART_ENTRY, CHART_SUFFIX};
pub use network::{describe_network, parse_bus};

/// An error in `place`: a file, an ECU, a bus.
fn config(place: impl Display, e: impl Display) -> Error {
    Error::Config(format!("{place}: {e}"))
}

/// Read and parse a file.
fn read<T>(path: &Path, parse: fn(&str) -> std::result::Result<T, String>) -> Result<T> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| Error::Config(format!("cannot read {}: {e}", path.display())))?;
    parse(&text).map_err(|e| config(path.display(), e))
}
