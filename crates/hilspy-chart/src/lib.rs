//! State charts, the logic of hilspy's virtual ECUs.
//!
//! [`Chart`] is what the editor saves (`*.chart.json`): [`Chart::check`]
//! finds what is wrong with it and [`Chart::sources`] gives the files of an
//! FMI 3.0 co-simulation FMU, in portable C. Its guards and actions are C
//! already: the compiler checks them, and [`diagnostics`] reads its messages. [`System`] says
//! which ECUs share which buses (`system.json`).
//!
//! Nothing here does I/O: the web editor runs the same code in the browser
//! (WebAssembly) as `hilspy-core` runs when it builds an FMU.

pub mod chart;
mod code;
mod source;
pub mod system;

pub use chart::{
    is_region, region_name, Causality, Chart, Item, Problem, State, Transition, Type, Variable,
    NO_STATE,
};
pub use code::{constants, diagnostics};
pub use source::{parse_event, Event, SourceFile, CHART_ENTRY};
pub use system::{
    is_chart, Bus, Compare, Ecu, Logging, Message, Network, Signal, System, CHART_SUFFIX, NEVER,
    REFERENCE_SUFFIX, RX_AGE, TX_ENABLE,
};
