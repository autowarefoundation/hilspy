//! Build the FMU of a state chart: its sources, compiled for this machine
//! ([`native`]), or for the page of a browser that it is in (`web`).

#[cfg(not(target_family = "wasm"))]
mod native;
#[cfg(target_family = "wasm")]
mod web;

use std::path::Path;

use hilspy_chart::{Chart, Problem};

use crate::error::{Error, Result};

#[cfg(all(test, not(target_family = "wasm")))]
pub(super) use native::find_compiler;
#[cfg(not(target_family = "wasm"))]
use native::{build, compile};
#[cfg(not(target_family = "wasm"))]
pub use native::{compiler, set_fallback_compiler};
#[cfg(target_family = "wasm")]
use web::{build, compile};

/// Parse the text of a `*.chart.json`.
pub fn parse_chart(text: &str) -> Result<Chart> {
    Chart::parse(text).map_err(Error::Config)
}

/// Build the FMI 3.0 co-simulation FMU of `chart` into the file `fmu`. It
/// holds the C sources too, so that it can be built for other platforms.
pub fn build_fmu(chart: &Chart, fmu: &Path) -> Result<()> {
    build(chart, fmu, Output::Library)
}

/// The same, with the map of where its code has been ([`COVER`]) if the
/// compiler can make one.
pub(super) fn build_covered(chart: &Chart, fmu: &Path) -> Result<()> {
    build(chart, fmu, Output::Covered).or_else(|_| build(chart, fmu, Output::Library))
}

/// Everything wrong with a chart, its code included, which the C compiler
/// checks, as a JSON list; nothing is run.
pub fn check_chart(chart: &Chart) -> Result<String> {
    let problems = check(chart)?;
    serde_json::to_string(&problems).map_err(|e| Error::Config(e.to_string()))
}

pub(super) fn check(chart: &Chart) -> Result<Vec<Problem>> {
    let dir = tempfile::tempdir()?;
    match write_sources(chart, dir.path()) {
        Err(problems) => return Ok(problems),
        Ok(written) => written?,
    }
    compile(
        dir.path(),
        &dir.path().join("chart.o"),
        Output::Object,
        dir.path(),
    )
}

fn wrong(chart: &Chart, problems: &[Problem]) -> Error {
    let all: Vec<_> = problems.iter().map(|p| p.describe(chart)).collect();
    Error::Config(format!("chart {}: {}", chart.name, all.join("; ")))
}

/// The files of the FMU, less the library, into `root`; or what is wrong.
fn write_sources(
    chart: &Chart,
    root: &Path,
) -> std::result::Result<std::io::Result<()>, Vec<Problem>> {
    let files = chart.sources()?;
    Ok(files.iter().try_for_each(|f| {
        let path = root.join(f.path);
        std::fs::create_dir_all(path.parent().unwrap_or(root))?;
        std::fs::write(path, &f.text)
    }))
}

/// The places in the map `h_cover` of a library that has one.
pub(super) const COVER: usize = 4096;

#[derive(Clone, Copy, PartialEq)]
enum Output {
    Object,
    Library,
    Covered,
}
