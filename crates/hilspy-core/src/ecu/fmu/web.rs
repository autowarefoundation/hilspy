//! In a browser: the FMU of a chart, its library a WebAssembly module in the
//! memory of this program. One of another tool is native code.

use std::ffi::{c_char, c_void, CStr, CString};
use std::path::Path;

use hilspy_chart::{Causality, Item, Logging};
use roxmltree::{Document, Node};

use super::{Entry, Kind, Log, Variable};
use crate::ecu::build::COVER;
use crate::ecu::config;
use crate::ecu::host::Library;
use crate::error::{Error, Result};
use crate::value::Value;

/// As FMI names a platform: architecture and system.
pub(in crate::ecu) const PLATFORM_TUPLE: &str = "wasm32-browser";

type Instance = *mut c_void;
type Logger = extern "C" fn(*const Log, i32, *const c_char, *const c_char);
type OfInstance = extern "C" fn(Instance) -> i32;
type Access<T> = extern "C" fn(Instance, *const u32, usize, T, usize) -> i32;
type Instantiate = extern "C" fn(
    name: *const c_char,
    token: *const c_char,
    resources: *const c_char,
    visible: bool,
    logging: bool,
    event_mode: bool,
    early_return: bool,
    required: *const u32,
    required_count: usize,
    environment: *const Log,
    log: Logger,
    update: *const c_void,
) -> Instance;
type DoStep = extern "C" fn(
    Instance,
    time: f64,
    step: f64,
    no_rollback: bool,
    event: &mut bool,
    end: &mut bool,
    early: &mut bool,
    last: &mut f64,
) -> i32;

/// Those of FMI's functions that are used.
struct Functions {
    free: extern "C" fn(Instance),
    enter_initialization: extern "C" fn(Instance, bool, f64, f64, bool, f64) -> i32,
    exit_initialization: OfInstance,
    terminate: OfInstance,
    reset: OfInstance,
    step: DoStep,
    get_float: Access<*mut f64>,
    set_float: Access<*const f64>,
    get_int: Access<*mut i32>,
    set_int: Access<*const i32>,
    get_enumeration: Access<*mut i64>,
    set_enumeration: Access<*const i64>,
    get_boolean: Access<*mut bool>,
    set_boolean: Access<*const bool>,
}

extern "C" fn log_message(
    log: *const Log,
    status: i32,
    category: *const c_char,
    message: *const c_char,
) {
    let text = |t: *const c_char| match t.is_null() {
        true => String::new(),
        // SAFETY: FMI's texts end with a null.
        false => unsafe { CStr::from_ptr(t) }.to_string_lossy().into_owned(),
    };
    // SAFETY: the FMU has the address of the log of its `Fmu`, and logs only
    // within the calls of that.
    let log = unsafe { &*log };
    log.add(status_name(status), &text(category), &text(message));
}

fn status_name(status: i32) -> &'static str {
    match status {
        0 => "OK",
        1 => "Warning",
        2 => "Discard",
        3 => "Error",
        _ => "Fatal",
    }
}

/// Where the code of a chart has been: a place is 1 once it was there.
pub(in crate::ecu) struct Cover(*mut [u8; COVER]);

impl Cover {
    /// Take the map, and begin with an empty one. Not while the FMU runs, nor
    /// when it is gone.
    pub fn take(&mut self) -> [u8; COVER] {
        // SAFETY: only the FMU's code writes to it, and it does not run now.
        unsafe { std::ptr::replace(self.0, [0; COVER]) }
    }
}

/// An instance of an FMU.
pub(in crate::ecu) struct Fmu {
    pub name: String,
    pub variables: Vec<Variable>,
    pub step: Option<f64>,
    initialized: bool,
    log: Box<Log>,
    instance: Instance,
    call: Functions,
    library: Library,
}

// SAFETY: there is one thread.
unsafe impl Send for Fmu {}

impl Fmu {
    /// Load what [`build_fmu`](crate::ecu::build_fmu) made at `path` as an
    /// instance called `name`.
    pub fn load(path: &Path, name: &str, logging: &Logging) -> Result<Self> {
        let wrong = |e: &str| config(path.display(), e);
        if path.is_file() {
            return Err(wrong(
                "the FMU is native code, which a browser cannot run: use its chart",
            ));
        }
        let text = std::fs::read_to_string(path.join("modelDescription.xml"))
            .map_err(|_| wrong("no such FMU"))?;
        let description = Document::parse(&text).map_err(|e| wrong(&e.to_string()))?;
        let root = description.root_element();
        let attribute = |tag: &str, name: &str| {
            let node = root.children().find(|n| n.has_tag_name(tag))?;
            node.attribute(name).map(str::to_owned)
        };
        let model = attribute("CoSimulation", "modelIdentifier").unwrap_or_default();
        let file = path.join("binaries").join(PLATFORM_TUPLE);
        let library = Library::load(&file.join(format!("{model}.wasm")))?;
        let call = functions(&library).ok_or_else(|| wrong("the FMU lacks a function"))?;
        let (on, only) = match logging {
            Logging::All(on) => (*on, None),
            Logging::Categories(c) => (!c.is_empty(), Some(c.clone())),
        };
        let log = Box::new(Log {
            only,
            ..Log::default()
        });
        let token = root.attribute("instantiationToken").unwrap_or_default();
        let text = |t: &str| CString::new(t).map_err(|e| wrong(&e.to_string()));
        let (c_name, c_token) = (text(name)?, text(token)?);
        let symbol = library.symbol("fmi3InstantiateCoSimulation");
        let symbol = symbol.ok_or_else(|| wrong("the FMU does not support co-simulation"))?;
        // SAFETY: FMI says that the function of this name is of this type.
        let instantiate: Instantiate = unsafe { std::mem::transmute(symbol) };
        let instance = instantiate(
            c_name.as_ptr(),
            c_token.as_ptr(),
            std::ptr::null(),
            false,
            on,
            false,
            false,
            std::ptr::null(),
            0,
            &*log,
            log_message,
            std::ptr::null(),
        );
        if instance.is_null() {
            return Err(wrong(&log.complaints()));
        }
        Ok(Self {
            name: name.to_owned(),
            variables: variables(root),
            step: attribute("DefaultExperiment", "stepSize").and_then(|s| s.parse().ok()),
            initialized: false,
            log,
            instance,
            call,
            library,
        })
    }

    /// What it logged since the last call.
    pub fn take_log(&self) -> Vec<Entry> {
        std::mem::take(&mut *self.log.entries.lock().unwrap())
    }

    fn check(&self, call: &str, status: i32) -> Result<()> {
        if status <= 1 {
            return Ok(());
        }
        let said = self.log.complaints();
        let colon = if said.is_empty() { "" } else { ": " };
        Err(Error::Decode(format!(
            "ECU {}: {call} returned {}{colon}{said}",
            self.name,
            status_name(status)
        )))
    }

    /// Set the start values and initialize at time 0.
    pub fn initialize(&mut self, start: &[(usize, Value)]) -> Result<()> {
        for (i, v) in start {
            self.set(*i, v)?;
        }
        let entered = (self.call.enter_initialization)(self.instance, false, 0.0, 0.0, false, 0.0);
        self.check("enterInitializationMode", entered)?;
        let left = (self.call.exit_initialization)(self.instance);
        self.check("exitInitializationMode", left)?;
        self.initialized = true;
        Ok(())
    }

    /// The map of where the code of a chart has been, if it was built with
    /// one ([`build_covered`](crate::ecu::build::build_covered)). It is the
    /// FMU's: not for longer than that.
    pub fn cover(&self) -> Option<Cover> {
        let map = self.library.symbol("h_cover")?;
        Some(Cover(map.cast()))
    }

    /// Back to what it was when it was loaded.
    pub fn reset(&mut self) -> Result<()> {
        self.initialized = false;
        self.check("reset", (self.call.reset)(self.instance))
    }

    /// Compute from `time` to `time + step`.
    pub fn step(&mut self, time: f64, step: f64) -> Result<()> {
        let (mut event, mut end, mut early, mut last) = (false, false, false, time);
        let status = (self.call.step)(
            self.instance,
            time,
            step,
            true,
            &mut event,
            &mut end,
            &mut early,
            &mut last,
        );
        self.check("doStep", status)
    }

    /// Set variable `i` to a value [`Variable::convert`] gave.
    pub fn set(&mut self, i: usize, value: &Value) -> Result<()> {
        let v = &self.variables[i];
        let (at, vr) = (self.instance, &raw const v.reference);
        let float = value.as_f64().unwrap_or(0.0);
        let int = value.as_i64().unwrap_or(0);
        let status = match v.kind {
            Kind::Boolean => (self.call.set_boolean)(at, vr, 1, &(float != 0.0), 1),
            Kind::Enumeration => (self.call.set_enumeration)(at, vr, 1, &int, 1),
            Kind::Int32 => (self.call.set_int)(at, vr, 1, &(int as i32), 1),
            _ => (self.call.set_float)(at, vr, 1, &float, 1),
        };
        self.check(&format!("set {}", v.name), status)
    }

    /// The value of variable `i` (an enumeration's as a number).
    pub fn get(&self, i: usize) -> Result<Value> {
        let v = &self.variables[i];
        let (at, vr) = (self.instance, &raw const v.reference);
        let (status, value) = match v.kind {
            Kind::Boolean => {
                let mut x = false;
                let status = (self.call.get_boolean)(at, vr, 1, &mut x, 1);
                (status, Value::Bool(x))
            }
            Kind::Enumeration => {
                let mut x = 0;
                let status = (self.call.get_enumeration)(at, vr, 1, &mut x, 1);
                (status, Value::Int(x))
            }
            Kind::Int32 => {
                let mut x = 0;
                let status = (self.call.get_int)(at, vr, 1, &mut x, 1);
                (status, Value::Int(x.into()))
            }
            _ => {
                let mut x = 0.0;
                let status = (self.call.get_float)(at, vr, 1, &mut x, 1);
                (status, Value::Float(x))
            }
        };
        if status > 1 {
            self.check(&format!("get {}", v.name), status)?;
        }
        Ok(value)
    }
}

impl Drop for Fmu {
    fn drop(&mut self) {
        if self.initialized {
            (self.call.terminate)(self.instance);
        }
        (self.call.free)(self.instance);
    }
}

fn functions(library: &Library) -> Option<Functions> {
    macro_rules! function {
        ($name:literal) => {{
            let symbol = library.symbol($name)?;
            // SAFETY: FMI says that the function of this name is of the type
            // that the field has.
            unsafe { std::mem::transmute(symbol) }
        }};
    }
    #[allow(clippy::missing_transmute_annotations)]
    Some(Functions {
        free: function!("fmi3FreeInstance"),
        enter_initialization: function!("fmi3EnterInitializationMode"),
        exit_initialization: function!("fmi3ExitInitializationMode"),
        terminate: function!("fmi3Terminate"),
        reset: function!("fmi3Reset"),
        step: function!("fmi3DoStep"),
        get_float: function!("fmi3GetFloat64"),
        set_float: function!("fmi3SetFloat64"),
        get_int: function!("fmi3GetInt32"),
        set_int: function!("fmi3SetInt32"),
        get_enumeration: function!("fmi3GetInt64"),
        set_enumeration: function!("fmi3SetInt64"),
        get_boolean: function!("fmi3GetBoolean"),
        set_boolean: function!("fmi3SetBoolean"),
    })
}

/// The variables that a chart's `modelDescription.xml` has, all of the types
/// of [`hilspy_chart::Type`].
fn variables(root: Node) -> Vec<Variable> {
    let below = |tag: &'static str| {
        let node = root.children().find(move |n| n.has_tag_name(tag));
        node.into_iter()
            .flat_map(|n| n.children().filter(Node::is_element))
    };
    let items = |name: &str| {
        let declared = below("TypeDefinitions").find(|t| t.attribute("name") == Some(name));
        let items = declared.into_iter().flat_map(|t| t.children());
        items
            .filter(|i| i.has_tag_name("Item"))
            .map(|i| Item {
                name: i.attribute("name").unwrap_or_default().into(),
                value: i
                    .attribute("value")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0),
            })
            .collect()
    };
    below("ModelVariables")
        .filter_map(|v| {
            let causality = v.attribute("causality")?;
            let causality = Causality::ALL.into_iter().find(|c| c.name() == causality)?;
            let kind = match v.tag_name().name() {
                "Float64" => Kind::Float64,
                "Int32" => Kind::Int32,
                "Boolean" => Kind::Boolean,
                "Enumeration" => Kind::Enumeration,
                _ => return None,
            };
            Some(Variable {
                name: v.attribute("name")?.into(),
                reference: v.attribute("valueReference")?.parse().ok()?,
                kind,
                causality,
                fixed: causality == Causality::Parameter
                    && v.attribute("variability") != Some("tunable"),
                items: v.attribute("declaredType").map(items).unwrap_or_default(),
                unit: v.attribute("unit").map(str::to_owned),
            })
        })
        .collect()
}
