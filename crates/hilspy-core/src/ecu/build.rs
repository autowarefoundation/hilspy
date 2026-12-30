//! Build the FMU of a state chart: its sources, compiled for this machine
//! with the C compiler installed on it.

use std::path::{Path, PathBuf};
use std::process::Command;

use fmi_rs::fmi3::native::PLATFORM_TUPLE;
use hilspy_chart::Chart;

use crate::error::{Error, Result};

/// Read a `*.chart.json`.
pub fn read_chart(path: &Path) -> Result<Chart> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| Error::Config(format!("cannot read {}: {e}", path.display())))?;
    Chart::parse(&text).map_err(|e| Error::Config(format!("{}: {e}", path.display())))
}

/// Parse the text of a `*.chart.json`.
pub fn parse_chart(text: &str) -> Result<Chart> {
    Chart::parse(text).map_err(Error::Config)
}

/// Build the FMI 3.0 co-simulation FMU of `chart` into the file `fmu`. It
/// holds the C sources too, so that it can be built for other platforms.
pub fn build_fmu(chart: &Chart, fmu: &Path) -> Result<()> {
    let files = chart.sources().map_err(|problems| {
        let all: Vec<_> = problems.iter().map(|p| p.describe(chart)).collect();
        Error::Config(format!("chart {}: {}", chart.name, all.join("; ")))
    })?;
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("fmu");
    for f in files {
        let path = root.join(f.path);
        std::fs::create_dir_all(path.parent().unwrap_or(&root))?;
        std::fs::write(path, f.text)?;
    }
    let binaries = root.join("binaries").join(PLATFORM_TUPLE);
    std::fs::create_dir_all(&binaries)?;
    let library = format!("{}{}", chart.name, std::env::consts::DLL_SUFFIX);
    // Objects go here, not into the FMU.
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work)?;
    compile(
        &root.join("sources").join("chart.c"),
        &work.join(&library),
        &work,
    )?;
    std::fs::rename(work.join(&library), binaries.join(&library))?;

    // Written beside its place and moved there, so that a reader never sees
    // half of it.
    let parent = match fmu.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let file = tempfile::Builder::new()
        .prefix(".hilspy-")
        .suffix(".fmu")
        .tempfile_in(parent)
        .map_err(|e| Error::Config(format!("cannot write {}: {e}", fmu.display())))?
        .into_temp_path();
    fmi_rs::zip::create_zip_archive(&root, &file)
        .map_err(|e| Error::Config(format!("cannot write {}: {e}", fmu.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644))?;
    }
    file.persist(fmu).map_err(|e| Error::Io(e.error))
}

/// The C compiler: `$CC` (with its arguments), or the first one installed.
fn compiler() -> Result<(PathBuf, Vec<String>)> {
    if let Ok(cc) = std::env::var("CC") {
        let mut words = cc.split_whitespace().map(str::to_owned);
        if let Some(program) = words.next() {
            return Ok((program.into(), words.collect()));
        }
    }
    let names: &[&str] = if cfg!(windows) {
        &["cl", "clang", "gcc"]
    } else {
        &["cc", "gcc", "clang"]
    };
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .flat_map(|dir| {
            names
                .iter()
                .map(move |n| dir.join(format!("{n}{}", std::env::consts::EXE_SUFFIX)))
        })
        .find(|p| p.is_file())
        .map(|p| (p, Vec::new()))
        .ok_or_else(|| {
            Error::Config(format!(
                "building an FMU from a state chart needs a C compiler ({}, or $CC): \
                 install one, or build the FMU on a machine that has one",
                names.join(", ")
            ))
        })
}

fn compile(source: &Path, library: &Path, work: &Path) -> Result<()> {
    let (program, args) = compiler()?;
    let mut command = Command::new(&program);
    command.args(args).current_dir(work);
    let msvc = program
        .file_stem()
        .is_some_and(|n| n.eq_ignore_ascii_case("cl"));
    if msvc {
        command
            .args(["/nologo", "/O2", "/LD", "/utf-8"])
            .arg(source)
            .arg(format!("/Fe:{}", library.display()));
    } else {
        // -fwrapv: an overflowing counter wraps instead of being undefined.
        command.args(["-std=c99", "-O2", "-fwrapv", "-ffp-contract=off", "-shared"]);
        if !cfg!(windows) {
            command.args(["-fPIC", "-fvisibility=hidden"]);
        }
        command.arg("-o").arg(library).arg(source);
        if !cfg!(windows) {
            command.arg("-lm");
        }
    }
    let output = command
        .output()
        .map_err(|e| Error::Config(format!("cannot run {}: {e}", program.display())))?;
    if output.status.success() {
        return Ok(());
    }
    let mut text = String::from_utf8_lossy(&output.stderr).into_owned();
    if text.trim().is_empty() {
        text = String::from_utf8_lossy(&output.stdout).into_owned();
    }
    let lines: Vec<_> = text.lines().take(20).collect();
    Err(Error::Config(format!(
        "{} failed: {}",
        program.display(),
        lines.join("\n")
    )))
}
