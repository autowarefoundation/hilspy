//! What computes an ECU: an FMU, or embedded code in a process of its own.

use super::fmu::{Entry, Fmu, Variable};
use super::process::Process;
use crate::error::Result;
use crate::value::Value;

pub(super) enum Model {
    Fmu(Fmu),
    Process(Process),
}

impl Model {
    pub fn variables(&self) -> &[Variable] {
        match self {
            Self::Fmu(m) => &m.variables,
            Self::Process(m) => &m.variables,
        }
    }

    /// The step it suggests, seconds.
    pub fn suggested_step(&self) -> Option<f64> {
        match self {
            Self::Fmu(m) => m.step,
            Self::Process(_) => None,
        }
    }

    pub fn set(&mut self, i: usize, value: &Value) -> Result<()> {
        match self {
            Self::Fmu(m) => m.set(i, value),
            Self::Process(m) => m.set(i, value),
        }
    }

    pub fn get(&self, i: usize) -> Result<Value> {
        match self {
            Self::Fmu(m) => m.get(i),
            Self::Process(m) => Ok(m.get(i)),
        }
    }

    pub fn initialize(&mut self, start: &[(usize, Value)]) -> Result<()> {
        match self {
            Self::Fmu(m) => m.initialize(start),
            Self::Process(m) => m.initialize(start),
        }
    }

    /// Compute from `time` to `time + step`, seconds.
    pub fn step(&mut self, time: f64, step: f64) -> Result<()> {
        match self {
            Self::Fmu(m) => m.step(time, step),
            Self::Process(m) => m.step(time + step),
        }
    }

    pub fn take_log(&mut self) -> Vec<Entry> {
        match self {
            Self::Fmu(m) => m.take_log(),
            Self::Process(m) => std::mem::take(&mut m.log),
        }
    }
}
