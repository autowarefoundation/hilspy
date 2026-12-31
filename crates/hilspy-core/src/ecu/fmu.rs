//! A co-simulation FMU, FMI 2.0 or 3.0, behind one interface.

use std::ffi::CString;
use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use fmi_rs::fmi2::types::fmi2Status;
use fmi_rs::fmi2::{CS, FMU2};
use fmi_rs::fmi3::native::{NativeLibrary, PLATFORM_TUPLE};
use fmi_rs::fmi3::types::fmi3Status;
use fmi_rs::fmi3::FMU3;
use fmi_rs::model_description::{self as md, FMIMajorVersion};
use hilspy_chart::{Causality, Item, Logging};
use tempfile::TempDir;

use super::build::COVER;
use super::config;
use crate::error::{Error, Result};
use crate::value::Value;

/// The type of a variable, which chooses the functions that access it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Float32,
    Float64,
    Int8,
    UInt8,
    Int16,
    UInt16,
    Int32,
    UInt32,
    Int64,
    UInt64,
    Boolean,
    String,
    Enumeration,
}

#[derive(Clone, Debug)]
pub(super) struct Variable {
    pub name: String,
    pub reference: u32,
    pub kind: Kind,
    pub causality: Causality,
    /// Whether it is set only before the first step.
    pub fixed: bool,
    pub items: Vec<Item>,
    pub unit: Option<String>,
}

impl Variable {
    /// `value` as this variable takes it.
    pub fn convert(&self, value: &Value) -> Result<Value> {
        let bad = || Error::Encode(format!("{} cannot be {value}", self.name));
        let int = |low: i64, high: i64| {
            value
                .as_i64()
                .filter(|i| (low..=high).contains(i))
                .map(Value::Int)
                .ok_or_else(bad)
        };
        match self.kind {
            Kind::Float32 | Kind::Float64 => value.as_f64().map(Value::Float).ok_or_else(bad),
            Kind::Boolean => value
                .as_f64()
                .map(|x| Value::Bool(x != 0.0))
                .ok_or_else(bad),
            Kind::String => match value {
                Value::Str(_) => Ok(value.clone()),
                _ => Err(bad()),
            },
            Kind::Enumeration => match value {
                Value::Str(name) => self
                    .items
                    .iter()
                    .find(|i| i.name == *name)
                    .map(|i| Value::Int(i.value))
                    .ok_or_else(bad),
                _ => int(i64::MIN, i64::MAX),
            },
            Kind::Int8 => int(i8::MIN.into(), i8::MAX.into()),
            Kind::UInt8 => int(0, u8::MAX.into()),
            Kind::Int16 => int(i16::MIN.into(), i16::MAX.into()),
            Kind::UInt16 => int(0, u16::MAX.into()),
            Kind::Int32 => int(i32::MIN.into(), i32::MAX.into()),
            Kind::UInt32 => int(0, u32::MAX.into()),
            Kind::Int64 => int(i64::MIN, i64::MAX),
            Kind::UInt64 => match value {
                Value::UInt(_) => Ok(value.clone()),
                _ => int(0, i64::MAX),
            },
        }
    }

    /// A value as a person reads it: an enumeration's item by name.
    pub fn show(&self, value: &Value) -> Value {
        match value {
            Value::Int(i) if self.kind == Kind::Enumeration => self
                .items
                .iter()
                .find(|item| item.value == *i)
                .map_or_else(|| value.clone(), |item| Value::Str(item.name.clone())),
            _ => value.clone(),
        }
    }
}

/// Where the code of a chart has been: a place is 1 once it was there.
pub(super) struct Cover {
    map: *mut [u8; COVER],
    /// Keeps the map where it is.
    _library: libloading::Library,
}

impl Cover {
    /// Take the map, and begin with an empty one. Not while the FMU runs.
    pub fn take(&mut self) -> [u8; COVER] {
        // SAFETY: only the FMU's code writes to it, and it does not run now.
        unsafe { std::ptr::replace(self.map, [0; COVER]) }
    }
}

enum Instance {
    V2(Arc<FMU2<CS>>),
    V3(Arc<FMU3>),
}

/// Something an FMU logged through FMI's `logMessage` callback.
pub(super) struct Entry {
    /// `OK`, `Warning`, `Discard`, `Error` or `Fatal`.
    pub status: &'static str,
    pub category: String,
    pub message: String,
}

/// What an FMU logged since it was last asked.
#[derive(Default)]
struct Log {
    entries: Mutex<Vec<Entry>>,
    /// The categories kept of what is not a problem; all if `None`.
    only: Option<Vec<String>>,
}

impl Log {
    fn add(&self, status: &'static str, category: &str, message: &str) {
        if let (Some(only), "OK") = (&self.only, status) {
            if !only.iter().any(|c| c == category) {
                return;
            }
        }
        let mut log = self.entries.lock().unwrap();
        // More in one step is not a log anyone reads.
        if log.len() < 1000 {
            log.push(Entry {
                status,
                category: category.to_owned(),
                message: message.trim().to_owned(),
            });
        }
    }

    /// The warnings and errors so far, in one line.
    fn complaints(&self) -> String {
        let log = self.entries.lock().unwrap();
        let said: Vec<_> = log
            .iter()
            .filter(|e| e.status != "OK")
            .map(|e| e.message.as_str())
            .collect();
        said.join("; ")
    }
}

impl fmi_rs::fmi2::log::Logger for Log {
    fn log_call(&self, _: fmi2Status, _: &str) {}
    fn log_message(&self, status: fmi2Status, category: &str, message: &str) {
        let status = match status {
            fmi2Status::Ok | fmi2Status::Pending => "OK",
            fmi2Status::Warning => "Warning",
            fmi2Status::Discard => "Discard",
            fmi2Status::Error => "Error",
            fmi2Status::Fatal => "Fatal",
        };
        self.add(status, category, message);
    }
}

impl fmi_rs::fmi3::log::Logger for Log {
    fn log_call(&self, _: fmi3Status, _: &str) {}
    fn log_message(&self, status: fmi3Status, category: &str, message: &str) {
        let status = match status {
            fmi3Status::Ok => "OK",
            fmi3Status::Warning => "Warning",
            fmi3Status::Discard => "Discard",
            fmi3Status::Error => "Error",
            fmi3Status::Fatal => "Fatal",
        };
        self.add(status, category, message);
    }
}

/// An instance of an FMU. Its code runs in this process: load only an FMU
/// you trust.
pub(super) struct Fmu {
    pub name: String,
    pub variables: Vec<Variable>,
    pub step: Option<f64>,
    initialized: bool,
    log: Arc<Log>,
    /// Its shared library, if this is FMI 3.0.
    library: PathBuf,
    // Dropped in this order: the instance and its library, then its files.
    instance: Instance,
    _files: TempDir,
}

// SAFETY: the instance is a pointer to the FMU's own state, which FMI lets
// any thread use as long as only one does at a time; `Fmu` is not `Sync` and
// shares its `Arc`s with nobody, so that is what the borrow checker ensures.
// The logger is only called from within those calls and is `Sync`.
unsafe impl Send for Fmu {}

impl Fmu {
    /// Load the FMU file `path` as an instance called `name`.
    pub fn load(path: &Path, name: &str, logging: &Logging) -> Result<Self> {
        if !path.is_file() {
            return Err(config(path.display(), "no such FMU"));
        }
        let files = tempfile::tempdir()?;
        fmi_rs::zip::extract_zip_archive(path, files.path())
            .map_err(|e| config(path.display(), format!("not an FMU: {e}")))?;
        let text =
            std::fs::read_to_string(files.path().join("modelDescription.xml")).map_err(|e| {
                config(
                    path.display(),
                    format!("not an FMU: modelDescription.xml: {e}"),
                )
            })?;
        let version = md::peek_fmi_major_version(&text).map_err(|e| config(path.display(), e))?;
        let log = Arc::new(Log {
            entries: Mutex::default(),
            only: match logging {
                Logging::All(_) => None,
                Logging::Categories(c) => Some(c.clone()),
            },
        });
        let resources = files.path().join("resources");
        // fmi-rs has no fmi2SetDebugLogging, so an FMI 2.0 FMU logs
        // everything and the categories are chosen here.
        let (all2, all) = match logging {
            Logging::All(on) => (*on, *on),
            Logging::Categories(c) => (!c.is_empty(), false),
        };
        let no_cs = || config(path.display(), "the FMU does not support co-simulation");
        let mut shared = PathBuf::new();
        let (instance, variables, step) = match version {
            FMIMajorVersion::V2 => {
                let d = md::fmi2::ModelDescription::from_string(&text)
                    .map_err(|e| config(path.display(), e))?;
                let cs = d.coSimulation.as_ref().ok_or_else(no_cs)?;
                let fmu = FMU2::<CS>::new(
                    files.path(),
                    &cs.modelIdentifier,
                    name,
                    &d.guid,
                    false,
                    all2,
                    false,
                    log.clone(),
                    !cs.canNotUseMemoryManagementFunctions,
                );
                (
                    fmu.map(Instance::V2),
                    variables2(&d),
                    step(d.defaultExperiment.as_ref()),
                )
            }
            FMIMajorVersion::V3 => {
                let d = md::fmi3::ModelDescription::from_string(&text)
                    .map_err(|e| config(path.display(), e))?;
                let cs = d.coSimulation.as_ref().ok_or_else(no_cs)?;
                let file: PathBuf =
                    files
                        .path()
                        .join("binaries")
                        .join(PLATFORM_TUPLE)
                        .join(format!(
                            "{}{}",
                            cs.modelIdentifier,
                            std::env::consts::DLL_SUFFIX
                        ));
                if !file.is_file() {
                    return Err(config(
                        path.display(),
                        format!("the FMU has no binary for {PLATFORM_TUPLE}"),
                    ));
                }
                shared.clone_from(&file);
                let library = NativeLibrary::load(file).map_err(|e| config(path.display(), e))?;
                let fmu = FMU3::instantiateCoSimulation(
                    Box::new(library),
                    resources.is_dir().then_some(resources.as_path()),
                    name,
                    &d.instantiationToken,
                    false,
                    all,
                    false,
                    false,
                    log.clone(),
                    false,
                    None,
                );
                (
                    fmu.map(Instance::V3),
                    variables3(&d),
                    step(d.defaultExperiment.as_ref()),
                )
            }
        };
        let instance = instance.map_err(|e| {
            let said = log.complaints();
            config(
                path.display(),
                if said.is_empty() {
                    e.to_string()
                } else {
                    format!("{e}: {said}")
                },
            )
        })?;
        let fmu = Self {
            name: name.to_owned(),
            variables,
            step,
            initialized: false,
            log,
            library: shared,
            instance,
            _files: files,
        };
        if let (Logging::Categories(c), Instance::V3(f)) = (logging, &fmu.instance) {
            let names: Vec<CString> = c
                .iter()
                .map(|c| CString::new(c.as_str()))
                .collect::<std::result::Result<_, _>>()
                .map_err(|e| Error::Config(format!("log: {e}")))?;
            let pointers: Vec<_> = names.iter().map(|c| c.as_ptr()).collect();
            if !pointers.is_empty() {
                fmu.check3("setDebugLogging", f.setDebugLogging(true, &pointers))?;
            }
        }
        Ok(fmu)
    }

    /// What it logged since the last call.
    pub fn take_log(&self) -> Vec<Entry> {
        std::mem::take(&mut *self.log.entries.lock().unwrap())
    }

    fn check2(&self, call: impl Display, status: fmi2Status) -> Result<()> {
        if status <= fmi2Status::Warning {
            return Ok(());
        }
        Err(self.failed(call, format!("{status:?}")))
    }

    fn check3(&self, call: impl Display, status: fmi3Status) -> Result<()> {
        if status <= fmi3Status::Warning {
            return Ok(());
        }
        Err(self.failed(call, format!("{status:?}")))
    }

    fn failed(&self, call: impl Display, status: String) -> Error {
        let said = self.log.complaints();
        let colon = if said.is_empty() { "" } else { ": " };
        Error::Decode(format!(
            "ECU {}: {call} returned {status}{colon}{said}",
            self.name
        ))
    }

    /// Set the start values and initialize at time 0.
    pub fn initialize(&mut self, start: &[(usize, Value)]) -> Result<()> {
        for (i, v) in start {
            self.set(*i, v)?;
        }
        match &self.instance {
            Instance::V2(f) => {
                self.check2("setupExperiment", f.setupExperiment(None, 0.0, None))?;
                self.check2("enterInitializationMode", f.enterInitializationMode())?;
                self.check2("exitInitializationMode", f.exitInitializationMode())?;
            }
            Instance::V3(f) => {
                self.check3(
                    "enterInitializationMode",
                    f.enterInitializationMode(None, 0.0, None),
                )?;
                self.check3("exitInitializationMode", f.exitInitializationMode())?;
            }
        }
        self.initialized = true;
        Ok(())
    }

    /// The map of where the code of a chart has been, if it was built with
    /// one ([`build_covered`](super::build::build_covered)).
    pub fn cover(&self) -> Option<Cover> {
        // SAFETY: the library is loaded already, so no code of it runs; the
        // symbol, if it is there, is the array hilspy's own runtime declares.
        unsafe {
            let library = libloading::Library::new(&self.library).ok()?;
            let map = *library.get::<*mut [u8; COVER]>(b"h_cover").ok()?;
            Some(Cover {
                map,
                _library: library,
            })
        }
    }

    /// Back to what it was when it was loaded.
    pub fn reset(&mut self) -> Result<()> {
        self.initialized = false;
        match &self.instance {
            Instance::V2(f) => self.check2("reset", f.reset()),
            Instance::V3(f) => self.check3("reset", f.reset()),
        }
    }

    /// Compute from `time` to `time + step`.
    pub fn step(&mut self, time: f64, step: f64) -> Result<()> {
        match &self.instance {
            Instance::V2(f) => self.check2("doStep", f.doStep(time, step, 1)),
            Instance::V3(f) => {
                let (mut event, mut end, mut early, mut last) = (false, false, false, time);
                let status = f.doStep(
                    time, step, true, &mut event, &mut end, &mut early, &mut last,
                );
                self.check3("doStep", status)?;
                if end {
                    return Err(Error::Decode(format!("ECU {} ended itself", self.name)));
                }
                Ok(())
            }
        }
    }

    /// Set variable `i` to a value [`Variable::convert`] gave.
    pub fn set(&mut self, i: usize, value: &Value) -> Result<()> {
        let v = &self.variables[i];
        let vr = [v.reference];
        let float = value.as_f64().unwrap_or(0.0);
        let int = value.as_i64().unwrap_or(0);
        let text = match value {
            Value::Str(s) => s.as_str(),
            _ => "",
        };
        match &self.instance {
            Instance::V2(f) => {
                let status = match v.kind {
                    Kind::Boolean => f.setBoolean(&vr, &[i32::from(float != 0.0)]),
                    Kind::String => f.setString(&vr, &[text]),
                    Kind::Float32 | Kind::Float64 => f.setReal(&vr, &[float]),
                    _ => f.setInteger(&vr, &[int as i32]),
                };
                self.check2(format_args!("set {}", v.name), status)
            }
            Instance::V3(f) => {
                let status = match v.kind {
                    Kind::Float32 => f.setFloat32(&vr, &[float as f32]),
                    Kind::Float64 => f.setFloat64(&vr, &[float]),
                    Kind::Int8 => f.setInt8(&vr, &[int as i8]),
                    Kind::UInt8 => f.setUInt8(&vr, &[int as u8]),
                    Kind::Int16 => f.setInt16(&vr, &[int as i16]),
                    Kind::UInt16 => f.setUInt16(&vr, &[int as u16]),
                    Kind::Int32 => f.setInt32(&vr, &[int as i32]),
                    Kind::UInt32 => f.setUInt32(&vr, &[int as u32]),
                    Kind::Int64 | Kind::Enumeration => f.setInt64(&vr, &[int]),
                    Kind::UInt64 => f.setUInt64(
                        &vr,
                        &[match value {
                            Value::UInt(u) => *u,
                            _ => int as u64,
                        }],
                    ),
                    Kind::Boolean => f.setBoolean(&vr, &[float != 0.0]),
                    Kind::String => f.setString(&vr, &[text]),
                };
                self.check3(format_args!("set {}", v.name), status)
            }
        }
    }

    /// The value of variable `i` (an enumeration's as a number).
    pub fn get(&self, i: usize) -> Result<Value> {
        let v = &self.variables[i];
        let vr = [v.reference];
        match &self.instance {
            Instance::V2(f) => {
                let (status, value) = match v.kind {
                    Kind::Float32 | Kind::Float64 => {
                        let mut x = [0.0];
                        (f.getReal(&vr, &mut x), Value::Float(x[0]))
                    }
                    Kind::Boolean => {
                        let mut x = [0];
                        (f.getBoolean(&vr, &mut x), Value::Bool(x[0] != 0))
                    }
                    Kind::String => {
                        let mut x = [String::new()];
                        let status = f.getString(&vr, &mut x);
                        (status, Value::Str(std::mem::take(&mut x[0])))
                    }
                    _ => {
                        let mut x = [0];
                        (f.getInteger(&vr, &mut x), Value::Int(x[0].into()))
                    }
                };
                self.check2(format_args!("get {}", v.name), status)?;
                Ok(value)
            }
            Instance::V3(f) => {
                macro_rules! get {
                    ($get:ident, $zero:expr, $value:expr) => {{
                        let mut x = [$zero];
                        let status = f.$get(&vr, &mut x);
                        let [x] = x;
                        #[allow(clippy::redundant_closure_call)]
                        (status, $value(x))
                    }};
                }
                let (status, value) = match v.kind {
                    Kind::Float32 => get!(getFloat32, 0.0, |x: f32| Value::Float(x.into())),
                    Kind::Float64 => get!(getFloat64, 0.0, Value::Float),
                    Kind::Int8 => get!(getInt8, 0, |x: i8| Value::Int(x.into())),
                    Kind::UInt8 => get!(getUInt8, 0, |x: u8| Value::Int(x.into())),
                    Kind::Int16 => get!(getInt16, 0, |x: i16| Value::Int(x.into())),
                    Kind::UInt16 => get!(getUInt16, 0, |x: u16| Value::Int(x.into())),
                    Kind::Int32 => get!(getInt32, 0, |x: i32| Value::Int(x.into())),
                    Kind::UInt32 => get!(getUInt32, 0, |x: u32| Value::Int(x.into())),
                    Kind::Int64 | Kind::Enumeration => get!(getInt64, 0, Value::Int),
                    Kind::UInt64 => get!(getUInt64, 0, |x: u64| i64::try_from(x)
                        .map_or(Value::UInt(x), Value::Int)),
                    Kind::Boolean => get!(getBoolean, false, Value::Bool),
                    Kind::String => get!(getString, String::new(), Value::Str),
                };
                self.check3(format_args!("get {}", v.name), status)?;
                Ok(value)
            }
        }
    }
}

impl Drop for Fmu {
    fn drop(&mut self) {
        if self.initialized {
            match &self.instance {
                Instance::V2(f) => {
                    let _ = f.terminate();
                }
                Instance::V3(f) => {
                    let _ = f.terminate();
                }
            }
        }
    }
}

fn step(e: Option<&md::DefaultExperiment>) -> Option<f64> {
    e?.stepSize
        .as_deref()?
        .trim()
        .parse()
        .ok()
        .filter(|s: &f64| *s > 0.0)
}

fn variables2(d: &md::fmi2::ModelDescription) -> Vec<Variable> {
    use md::fmi2::{Causality as C, SimpleType, Variability, VariableType as T};
    let mut out = Vec::new();
    for v in &d.modelVariables {
        let causality = match v.causality {
            C::Input => Causality::Input,
            C::Output => Causality::Output,
            C::Parameter => Causality::Parameter,
            C::Local | C::CalculatedParameter => Causality::Local,
            C::Independent => continue,
        };
        let mut items = Vec::new();
        let kind = match &v.variableType {
            T::Real { .. } => Kind::Float64,
            T::Integer { .. } => Kind::Int32,
            T::Boolean { .. } => Kind::Boolean,
            T::String { .. } => Kind::String,
            T::Enumeration { declaredType, .. } => {
                for t in &d.typeDefinitions {
                    if let SimpleType::Enumeration { name, items: i, .. } = t {
                        if name == declaredType {
                            items = i
                                .iter()
                                .map(|i| Item {
                                    name: i.name.clone(),
                                    value: i.value.into(),
                                })
                                .collect();
                        }
                    }
                }
                Kind::Enumeration
            }
        };
        out.push(Variable {
            name: v.name.clone(),
            reference: v.valueReference,
            kind,
            causality,
            fixed: v.causality == C::Parameter && v.variability != Variability::Tunable,
            items,
            unit: d.get_unit(v).map(str::to_owned),
        });
    }
    out
}

fn variables3(d: &md::fmi3::ModelDescription) -> Vec<Variable> {
    use md::fmi3::{Causality as C, TypeDefinition, Variability, VariableType as T};
    let mut out = Vec::new();
    for v in &d.modelVariables {
        let causality = match v.causality {
            C::Input => Causality::Input,
            C::Output => Causality::Output,
            C::Parameter => Causality::Parameter,
            C::Local | C::CalculatedParameter => Causality::Local,
            C::Independent | C::StructuralParameter => continue,
        };
        let mut items = Vec::new();
        let kind = match &v.variableType {
            // Arrays and raw binaries have no signal to go with.
            _ if !v.dimensions.is_empty() => continue,
            T::Binary { .. } | T::Clock { .. } => continue,
            // A clocked variable only has a value in event mode.
            _ if !v.clocks.is_empty() => continue,
            T::Float32 { .. } => Kind::Float32,
            T::Float64 { .. } => Kind::Float64,
            T::Int8 { .. } => Kind::Int8,
            T::UInt8 { .. } => Kind::UInt8,
            T::Int16 { .. } => Kind::Int16,
            T::UInt16 { .. } => Kind::UInt16,
            T::Int32 { .. } => Kind::Int32,
            T::UInt32 { .. } => Kind::UInt32,
            T::Int64 { .. } => Kind::Int64,
            T::UInt64 { .. } => Kind::UInt64,
            T::Boolean { .. } => Kind::Boolean,
            T::String { .. } => Kind::String,
            T::Enumeration { declaredType, .. } => {
                if let Some(TypeDefinition::Enumeration { items: i, .. }) =
                    d.get_type_definition(declaredType)
                {
                    items = i
                        .iter()
                        .map(|i| Item {
                            name: i.name.clone(),
                            value: i.value,
                        })
                        .collect();
                }
                Kind::Enumeration
            }
        };
        out.push(Variable {
            name: v.name.clone(),
            reference: v.valueReference,
            kind,
            causality,
            fixed: v.causality == C::Parameter && v.variability != Variability::Tunable,
            items,
            unit: d.get_unit(v).map(str::to_owned),
        });
    }
    out
}
