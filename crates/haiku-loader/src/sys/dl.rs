//! runtime_loader: opened with the host's dynamic loader, entered once,
//! and its `test_executable` hook (boundary B3, ARCHITECTURE.md §5.5).

use std::ffi::{CStr, CString, c_char, c_int, c_void};

/// runtime_loader's entry: `runtime_loader(args, commpage)`.
type Entry = unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;
/// `rld_export::test_executable`.
pub type TestExecutable = unsafe extern "C" fn(*const c_char, *mut c_char) -> i32;

/// The opened runtime_loader.
#[derive(Debug)]
pub struct Runtime {
    handle: *mut c_void,
    entry: Entry,
    /// `__gRuntimeLoader`: the address of runtime_loader's `rld_export*`.
    export: *mut *mut c_void,
    /// Where the image is mapped (its ELF header).
    pub base: usize,
    /// The host path the dynamic loader opened.
    pub path: Vec<u8>,
}

// SAFETY: the handle and the addresses inside runtime_loader stay valid
// until dlclose, which the loader never calls while threads run; they are
// plain addresses, usable from any thread.
unsafe impl Send for Runtime {}
// SAFETY: as above; nothing in `Runtime` is mutated after `open`.
unsafe impl Sync for Runtime {}

fn dlerror() -> String {
    // SAFETY: dlerror returns null or a string valid until the next dl call
    // on this thread; it is copied at once.
    unsafe {
        let message = libc::dlerror();
        if message.is_null() {
            String::new()
        } else {
            CStr::from_ptr(message).to_string_lossy().into_owned()
        }
    }
}

fn symbol(handle: *mut c_void, name: &CStr) -> Result<*mut c_void, String> {
    // SAFETY: `handle` is a live dlopen handle; `name` a C string.
    let address = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if address.is_null() {
        Err(format!(
            "failed to find {}: {}",
            name.to_string_lossy(),
            dlerror()
        ))
    } else {
        Ok(address)
    }
}

impl Runtime {
    /// Opens runtime_loader at `path` and finds its entry and export.
    ///
    /// # Errors
    ///
    /// The dynamic loader's message.
    pub fn open(path: &[u8]) -> Result<Self, String> {
        let cpath = CString::new(path).map_err(|_| "bad path".to_owned())?;
        // SAFETY: dlopen of HyClone's own runtime_loader, a shared object
        // linked with -nostartfiles: it has no initialisers that could run
        // guest code here.
        let handle = unsafe { libc::dlopen(cpath.as_ptr(), libc::RTLD_LAZY) };
        if handle.is_null() {
            return Err(format!("dlopen failed: {}", dlerror()));
        }
        let entry = symbol(handle, c"runtime_loader")?;
        let export = symbol(handle, c"__gRuntimeLoader")?;
        // SAFETY: a zeroed Dl_info is valid; dladdr fills it for an address
        // inside a loaded object.
        let (base, name) = unsafe {
            let mut info: libc::Dl_info = std::mem::zeroed();
            if libc::dladdr(entry, &raw mut info) == 0 || info.dli_fname.is_null() {
                return Err(format!("dladdr failed: {}", dlerror()));
            }
            (
                info.dli_fbase.addr(),
                CStr::from_ptr(info.dli_fname).to_bytes().to_vec(),
            )
        };
        Ok(Self {
            handle,
            // SAFETY: the `runtime_loader` symbol is the entry function with
            // this C signature (runtime_loader.cpp, built from the pinned
            // system tree).
            entry: unsafe { std::mem::transmute::<*mut c_void, Entry>(entry) },
            export: export.cast(),
            base,
            path: name,
        })
    }

    /// Replaces `rld_export::test_executable` with `hook`, keeping the
    /// original for [`original_test_executable`]. Cannot check
    /// runtime_loader's export layout beyond the pinned header
    /// (`runtime_loader.h`, the hook at offset 64).
    pub fn hook_test_executable(&self, hook: extern "C" fn(*const c_char, *mut c_char) -> i32) {
        // SAFETY: `export` is `__gRuntimeLoader`, a pointer to runtime_loader's
        // rld_export, set by its static initialisation; the slot at
        // RLD_TEST_EXECUTABLE holds a function of this type. Written before
        // any guest thread exists.
        let original = unsafe {
            let export = self.export.read();
            if export.is_null() {
                return;
            }
            let slot = export
                .cast::<u8>()
                .add(hyclone_loader_core::abi::RLD_TEST_EXECUTABLE)
                .cast::<Option<TestExecutable>>();
            let original = slot.read();
            slot.write(Some(hook));
            original
        };
        if let Some(original) = original {
            let _ = ORIGINAL_TEST_EXECUTABLE.set(original);
        }
    }

    /// monika's `_moni_clone_area(name, &address, spec, protection,
    /// source)`; `None` if runtime_loader has no such symbol.
    pub fn clone_area(
        &self,
        name: &CStr,
        address: &mut usize,
        spec: u32,
        protection: u32,
        source: i32,
    ) -> Option<i32> {
        type CloneArea =
            unsafe extern "C" fn(*const c_char, *mut *mut c_void, u32, u32, i32) -> i32;
        let f = symbol(self.handle, c"_moni_clone_area").ok()?;
        let mut ptr: *mut c_void = std::ptr::with_exposed_provenance_mut(*address);
        // SAFETY: `f` is runtime_loader's `_moni_clone_area`, found by name
        // just now (not null), which has this signature; the name and the
        // address slot are live locals for the call.
        let status = unsafe {
            let f = std::mem::transmute::<*mut c_void, CloneArea>(f);
            f(name.as_ptr(), &raw mut ptr, spec, protection, source)
        };
        *address = ptr.addr();
        Some(status)
    }

    /// monika's `_moni_set_area_protection(area, protection)`; `None` if
    /// runtime_loader has no such symbol.
    pub fn set_area_protection(&self, area: i32, protection: u32) -> Option<i32> {
        type SetProtection = unsafe extern "C" fn(i32, u32) -> i32;
        let f = symbol(self.handle, c"_moni_set_area_protection").ok()?;
        // SAFETY: `f` is runtime_loader's `_moni_set_area_protection`,
        // found by name just now (not null), with this signature.
        Some(unsafe { std::mem::transmute::<*mut c_void, SetProtection>(f)(area, protection) })
    }

    /// Runs the guest program: runtime_loader's entry with the program's
    /// arguments and the commpage. Returns its exit status.
    pub fn run(&self, args: *mut c_void, commpage: *mut c_void) -> i32 {
        // SAFETY: the entry of runtime_loader, given the arguments block and
        // commpage it expects (both live until the process ends); from here
        // on guest code runs on this thread.
        unsafe { (self.entry)(args, commpage) }
    }
}

static ORIGINAL_TEST_EXECUTABLE: std::sync::OnceLock<TestExecutable> = std::sync::OnceLock::new();

/// runtime_loader's own `test_executable` (what the hook replaced), on the
/// guest's arguments; `None` before the hook is installed. The pointers
/// are the guest's, passed through as runtime_loader received them: it
/// checks them as it always does.
pub fn original_test_executable(name: *const c_char, invoker: *mut c_char) -> Option<i32> {
    let f = ORIGINAL_TEST_EXECUTABLE.get()?;
    // SAFETY: `f` is the function runtime_loader's export held, with this
    // signature, and runtime_loader stays loaded.
    Some(unsafe { f(name, invoker) })
}
