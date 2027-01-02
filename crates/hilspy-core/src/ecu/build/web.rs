//! In a browser, with a clang that is WebAssembly itself and builds that.

use std::path::Path;

use hilspy_chart::{diagnostics, Chart, Problem};

use super::{write_sources, wrong, Output, COVER};
use crate::ecu::fmu::PLATFORM_TUPLE;
use crate::ecu::host;
use crate::error::{Error, Result};

/// Branches that one step of a chart can take; more are a loop without end,
/// which nobody could interrupt.
const FUEL: u32 = 300_000_000;

/// The FMU is a directory, not an archive: only this program sees it.
pub(super) fn build(chart: &Chart, fmu: &Path, output: Output) -> Result<()> {
    write_sources(chart, fmu).map_err(|problems| wrong(chart, &problems))??;
    let binaries = fmu.join("binaries").join(PLATFORM_TUPLE);
    std::fs::create_dir_all(&binaries)?;
    let library = binaries.join(format!("{}.wasm", chart.name));
    let problems = compile(fmu, &library, output, fmu)?;
    if problems.is_empty() {
        return Ok(());
    }
    Err(wrong(chart, &problems))
}

/// Compile the sources of the FMU in `root` into the file `output`; or what
/// is wrong with the code of the chart.
pub(super) fn compile(root: &Path, output: &Path, kind: Output, _: &Path) -> Result<Vec<Problem>> {
    let mut arguments = vec!["-std=c99", "-fwrapv", "-ffp-contract=off"];
    arguments.extend(["-Wall", "-Wfloat-conversion"]);
    if kind == Output::Object {
        arguments.push("-fsyntax-only");
    } else {
        arguments.extend(["-fPIC", "-fvisibility=hidden", "-shared", "-nostdlib"]);
        // In the memory of this program, with the C library of this program.
        arguments.push("-Wl,--no-entry,--import-memory,--import-undefined");
        // no-prune: an empty loop, too.
        arguments.push("-fsanitize-coverage=trace-pc-guard,no-prune");
        // As native: optimized, `a && b` can have no branch.
        let covered = kind == Output::Covered;
        arguments.push(if covered { "-O0" } else { "-O2" });
    }
    let mut arguments: Vec<String> = arguments.into_iter().map(Into::into).collect();
    if kind != Output::Object {
        arguments.push(format!("-DH_FUEL={FUEL}"));
        arguments.extend(["-o".into(), output.to_string_lossy().into_owned()]);
    }
    if kind == Output::Covered {
        arguments.push(format!("-DH_COVER={COVER}"));
    }
    let source = root.join("sources").join("chart.c");
    arguments.push(source.to_string_lossy().into_owned());
    let (done, text) = host::cc(&arguments, root)?;
    let problems = diagnostics(&text);
    if done || !problems.is_empty() {
        return Ok(problems);
    }
    let lines: Vec<_> = text.lines().take(20).collect();
    Err(Error::Config(format!("clang failed: {}", lines.join("\n"))))
}
