//! What `hilspy.studio` needs beyond the public API: building the FMU of a
//! chart and reading a network description. Texts are JSON.

use std::path::{Path, PathBuf};

use hilspy_core::ecu;
use pyo3::prelude::*;

use crate::errors::IntoPyResult;

/// Build the FMU of the state chart `chart` (the text of a `*.chart.json`)
/// into the file `path`.
#[pyfunction(name = "_build_fmu")]
pub(crate) fn build_fmu(py: Python<'_>, chart: &str, path: PathBuf) -> PyResult<()> {
    py.detach(|| ecu::build_fmu(&ecu::parse_chart(chart)?, &path))
        .py()
}

/// The nodes, messages and signals of a bus of a system file (its JSON
/// object), `null` without a network description; `directory` is that of
/// the system file.
#[pyfunction(name = "_describe_network")]
pub(crate) fn describe_network(py: Python<'_>, bus: &str, directory: PathBuf) -> PyResult<String> {
    let directory: &Path = &directory;
    py.detach(|| ecu::describe_network(&ecu::parse_bus(bus)?, directory))
        .py()
}
