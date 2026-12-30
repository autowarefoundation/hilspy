//! Virtual ECUs: FMUs (FMI 2.0 and 3.0 co-simulation) that share buses.
//!
//! `ecu://system.json` with the `json` codec runs the ECUs of a system file
//! ([`hilspy_chart::System`]). An ECU is an FMU: one another tool exported,
//! or one built here from a state chart ([`build_fmu`]). Its inputs and
//! outputs named `Message.Signal` are signals of its buses; see
//! [`engine`] for how a step runs, and `docs/design.md`.

mod build;
mod engine;
mod fmu;
mod network;
#[cfg(test)]
mod tests;

pub use build::{build_fmu, parse_chart, read_chart};
pub(crate) use engine::Ecus;
pub use network::{describe_network, load_network, parse_bus};
