//! Build the FMU of a state chart: its sources, compiled for this machine
//! with the C compiler installed on it, or one the program brings.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use fmi_rs::fmi3::native::PLATFORM_TUPLE;
use hilspy_chart::{diagnostics, Chart, Problem};

use crate::error::{Error, Result};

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

fn build(chart: &Chart, fmu: &Path, output: Output) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("fmu");
    write_sources(chart, &root).map_err(|problems| wrong(chart, &problems))??;
    let binaries = root.join("binaries").join(PLATFORM_TUPLE);
    std::fs::create_dir_all(&binaries)?;
    let library = format!("{}{}", chart.name, std::env::consts::DLL_SUFFIX);
    // Objects go here, not into the FMU.
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work)?;
    let problems = compile(&root, &work.join(&library), output, &work)?;
    if !problems.is_empty() {
        return Err(wrong(chart, &problems));
    }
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

/// A command: a program and its first arguments.
pub type Compiler = (PathBuf, Vec<String>);
type Find = Box<dyn Fn() -> Option<Compiler> + Send + Sync>;

static FALLBACK: OnceLock<Find> = OnceLock::new();

/// Where to look for a C compiler (gcc's arguments) when the machine has
/// none. The first call counts.
pub fn set_fallback_compiler(find: impl Fn() -> Option<Compiler> + Send + Sync + 'static) {
    let _ = FALLBACK.set(Box::new(find));
}

/// The C compiler: `$CC` (with its arguments), the first one installed, or
/// the fallback.
pub fn compiler() -> Result<Compiler> {
    find_compiler(
        &std::env::var("CC").unwrap_or_default(),
        &std::env::var_os("PATH").unwrap_or_default(),
        || FALLBACK.get()?(),
    )
}

pub(super) fn find_compiler(
    cc: &str,
    path: &OsStr,
    fallback: impl FnOnce() -> Option<Compiler>,
) -> Result<Compiler> {
    let mut words = cc.split_whitespace().map(str::to_owned);
    if let Some(program) = words.next() {
        return Ok((program.into(), words.collect()));
    }
    let names: &[&str] = if cfg!(windows) {
        &["cl", "clang", "gcc"]
    } else {
        &["cc", "gcc", "clang"]
    };
    std::env::split_paths(path)
        .flat_map(|dir| {
            names
                .iter()
                .map(move |n| dir.join(format!("{n}{}", std::env::consts::EXE_SUFFIX)))
        })
        .find(|p| p.is_file())
        .map(|p| (p, Vec::new()))
        .or_else(fallback)
        .ok_or_else(|| {
            Error::Config(format!(
                "building an ECU needs a C compiler: \
                 pip install \"hilspy[ecu]\" brings one, or install {} or set $CC",
                names.join(", ")
            ))
        })
}

/// The places in the map `h_cover` of a library that has one.
pub(super) const COVER: usize = 4096;

#[derive(Clone, Copy, PartialEq)]
enum Output {
    Object,
    Library,
    Covered,
}

/// Compile the sources of the FMU in `root` into the file `output`; or what
/// is wrong with the code of the chart.
fn compile(root: &Path, output: &Path, kind: Output, work: &Path) -> Result<Vec<Problem>> {
    let link = kind != Output::Object;
    let source = root.join("sources").join("chart.c");
    let (program, args) = compiler()?;
    let mut command = Command::new(&program);
    command.args(args).current_dir(work);
    let msvc = program
        .file_stem()
        .is_some_and(|n| n.eq_ignore_ascii_case("cl"));
    if msvc && kind == Output::Covered {
        return Err(Error::Config("cl cannot note where code has been".into()));
    }
    if msvc {
        command.args(["/nologo", "/O2", "/W3", "/utf-8"]);
        command.args([if link { "/LD" } else { "/c" }]).arg(source);
        let option = if link { "/Fe:" } else { "/Fo:" };
        command.arg(format!("{option}{}", output.display()));
    } else {
        // -fwrapv: an overflowing counter wraps instead of being undefined.
        command.args(["-std=c99", "-fwrapv", "-ffp-contract=off"]);
        if kind == Output::Covered {
            // Optimized, `a && b` can have no branch.
            command.args(["-O0", "-fsanitize-coverage=trace-pc"]);
            command.arg(format!("-DH_COVER={COVER}"));
        } else {
            command.arg("-O2");
        }
        // Of the warnings, only those about the chart's own code count.
        command.args(["-Wall", "-Wfloat-conversion"]);
        command.arg(if link { "-shared" } else { "-c" });
        if !cfg!(windows) {
            command.args(["-fPIC", "-fvisibility=hidden"]);
        }
        command.arg("-o").arg(output).arg(source);
        if link && !cfg!(windows) {
            command.arg("-lm");
        }
    }
    let done = command
        // Its messages are read, so not in the user's language.
        .env("LC_ALL", "C")
        .output()
        .map_err(|e| Error::Config(format!("cannot run {}: {e}", program.display())))?;
    // MSVC writes them to its standard output.
    let text = [done.stderr, done.stdout].concat();
    let text = String::from_utf8_lossy(&text);
    let problems = diagnostics(&text);
    if done.status.success() || !problems.is_empty() {
        return Ok(problems);
    }
    let lines: Vec<_> = text.lines().take(20).collect();
    Err(Error::Config(format!(
        "{} failed: {}",
        program.display(),
        lines.join("\n")
    )))
}
