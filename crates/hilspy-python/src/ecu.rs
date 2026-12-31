//! What `hilspy.studio`, `hilspy.fuzz` and `hilspy.examples` need beyond the public API:
//! checking and building the FMU of a chart, the C compiler for it, and reading a network
//! description. Texts are JSON.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use hilspy_core::ecu;
use pyo3::prelude::*;

use crate::errors::IntoPyResult;

/// The names the studio shares with the core, and the C compiler of the
/// `ziglang` package (`hilspy[ecu]`) for a machine without one.
pub(crate) fn init(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("_CHART_ENTRY", ecu::CHART_ENTRY)?;
    m.add("_CHART_SUFFIX", ecu::CHART_SUFFIX)?;
    ecu::set_fallback_compiler(|| {
        Python::attach(|py| {
            let package = py.import("ziglang").ok()?;
            let file: PathBuf = package.getattr("__file__").ok()?.extract().ok()?;
            let zig = file.with_file_name(format!("zig{}", std::env::consts::EXE_SUFFIX));
            zig.is_file().then(|| (zig, vec!["cc".into()]))
        })
    });
    Ok(())
}

/// Build the FMU of the state chart `chart` (the text of a `*.chart.json`)
/// into the file `path`.
#[pyfunction(name = "_build_fmu")]
pub(crate) fn build_fmu(py: Python<'_>, chart: &str, path: PathBuf) -> PyResult<()> {
    py.detach(|| ecu::build_fmu(&ecu::parse_chart(chart)?, &path))
        .py()
}

/// Everything wrong with the state chart `chart`, as a JSON list of `kind`,
/// `index`, `field` and `message`; its code is compiled, not run.
#[pyfunction(name = "_check_chart")]
pub(crate) fn check_chart(py: Python<'_>, chart: &str) -> PyResult<String> {
    py.detach(|| ecu::check_chart(&ecu::parse_chart(chart)?))
        .py()
}

/// Look for inputs that make each transition of the state chart `chart`
/// happen; `search` and the report are JSON (`hilspy_core::ecu::explore`).
/// The chart runs in this process; the inputs it has are in the file `current`.
#[pyfunction(name = "_explore_chart")]
pub(crate) fn explore_chart(
    py: Python<'_>,
    chart: &str,
    search: &str,
    current: PathBuf,
) -> PyResult<String> {
    py.detach(|| {
        let search = ecu::Search::parse(search)?;
        ecu::explore(&ecu::parse_chart(chart)?, &search, &current)
    })
    .py()
}

/// Run the state chart `chart` again with the inputs of a `report` of
/// `_explore_chart` (`hilspy_core::ecu::replay`).
#[pyfunction(name = "_replay_chart")]
pub(crate) fn replay_chart(
    py: Python<'_>,
    chart: &str,
    report: &str,
    current: PathBuf,
) -> PyResult<String> {
    py.detach(|| ecu::replay(&ecu::parse_chart(chart)?, report, &current))
        .py()
}

/// Look for inputs with which an ECU of the system file `system` is not as
/// its reference (`hilspy_core::ecu::contrast`).
#[pyfunction(name = "_explore_system")]
pub(crate) fn explore_system(
    py: Python<'_>,
    system: PathBuf,
    ecu: Option<&str>,
    search: &str,
    current: PathBuf,
) -> PyResult<String> {
    py.detach(|| ecu::contrast(&system, ecu, &ecu::Search::parse(search)?, &current))
        .py()
}

/// Run them again with the inputs of a `report` of `_explore_system`
/// (`hilspy_core::ecu::replay_contrast`).
#[pyfunction(name = "_replay_system")]
pub(crate) fn replay_system(
    py: Python<'_>,
    system: PathBuf,
    ecu: Option<&str>,
    report: &str,
    current: PathBuf,
    trace: Option<PathBuf>,
) -> PyResult<String> {
    py.detach(|| ecu::replay_contrast(&system, ecu, report, &current, trace.as_deref()))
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

/// The C compiler that charts are built with, as a command.
#[pyfunction(name = "_compiler")]
pub(crate) fn compiler(py: Python<'_>) -> PyResult<Vec<OsString>> {
    let (program, args) = py.detach(ecu::compiler).py()?;
    let args = args.into_iter().map(OsString::from);
    Ok(std::iter::once(program.into()).chain(args).collect())
}
