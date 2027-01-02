//! What the page of a browser does for the core there (`web/engine.js`): it
//! compiles C and loads the result, a WebAssembly module in the memory of
//! this one, as a system does a shared library.

use std::ffi::c_void;
use std::path::Path;

use crate::error::{Error, Result};

#[link(wasm_import_module = "hilspy")]
unsafe extern "C" {
    /// Run clang with `arguments` (a JSON list), the files below the
    /// directory `root` being there; what it says goes to the file `said`.
    /// Its exit status.
    fn compile(
        arguments: *const u8,
        arguments_size: usize,
        root: *const u8,
        root_size: usize,
        said: *const u8,
        said_size: usize,
    ) -> i32;
    /// Load a module from a file: a number for it, or 0.
    fn load(path: *const u8, size: usize) -> usize;
    /// Where a function (its place in the table) or variable of it is, or 0.
    fn symbol(library: usize, name: *const u8, size: usize) -> usize;
    fn unload(library: usize);
}

/// Whether clang did it, and what it said.
pub(super) fn cc(arguments: &[String], root: &Path) -> Result<(bool, String)> {
    let arguments = serde_json::to_string(arguments).unwrap_or_default();
    let root_name = root.to_string_lossy();
    let said = root.join("said");
    let said_name = said.to_string_lossy();
    // SAFETY: the page only reads these texts.
    let status = unsafe {
        compile(
            arguments.as_ptr(),
            arguments.len(),
            root_name.as_ptr(),
            root_name.len(),
            said_name.as_ptr(),
            said_name.len(),
        )
    };
    let text = std::fs::read_to_string(&said)?;
    std::fs::remove_file(said)?;
    Ok((status == 0, text))
}

/// A loaded module.
pub(super) struct Library(usize);

impl Library {
    pub fn load(path: &Path) -> Result<Self> {
        let name = path.to_string_lossy();
        // SAFETY: the page only reads the name.
        match unsafe { load(name.as_ptr(), name.len()) } {
            0 => Err(Error::Config(format!("cannot load {name}"))),
            library => Ok(Self(library)),
        }
    }

    pub fn symbol(&self, name: &str) -> Option<*mut c_void> {
        // SAFETY: the page only reads the name.
        let at = unsafe { symbol(self.0, name.as_ptr(), name.len()) };
        (at != 0).then_some(at as *mut c_void)
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: who has its symbols has the library, too.
        unsafe { unload(self.0) }
    }
}

/// LibAFL's clock where it has no standard library.
#[no_mangle]
pub extern "C" fn external_current_millis() -> u64 {
    let now = std::time::UNIX_EPOCH.elapsed().unwrap_or_default();
    now.as_millis() as u64
}
