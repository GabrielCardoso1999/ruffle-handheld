use libloading::Library;
use std::ffi::{c_void, CStr, CString};
use std::ptr;

/// Owns the GLES driver handle for as long as its cached GL pointers are used.
pub struct GlFunctionLoader {
    library: Library,
}

impl GlFunctionLoader {
    /// Load the GLES implementation after making its EGL context current.
    ///
    /// # Safety
    /// The library search path must point to the trusted driver for this context.
    pub unsafe fn new() -> Result<Self, String> {
        let mut errors = Vec::new();
        // Prefer the driver's SONAME, also used by the old helper's dependency.
        for name in ["libGLESv2.so.2", "libGLESv2.so"] {
            match unsafe { Library::new(name) } {
                Ok(library) => return Ok(Self { library }),
                Err(error) => errors.push(format!("{name}: {error}")),
            }
        }
        Err(format!("Could not load GLES driver: {}", errors.join("; ")))
    }

    /// Core GLES symbols come from the driver; EGL resolves extension-only names.
    pub fn get_proc_address(
        &self,
        name: &str,
        egl_fallback: impl FnOnce(&CStr) -> *const c_void,
    ) -> *const c_void {
        let Ok(name) = CString::new(name) else {
            return ptr::null();
        };
        // Read the dlsym result as an opaque address, without calling it through
        // an invented function signature. glow supplies the actual GL signatures.
        let address = unsafe { self.library.get::<*const c_void>(name.as_bytes_with_nul()) }
            .map(|symbol| *symbol)
            .unwrap_or(ptr::null());
        if address.is_null() {
            egl_fallback(&name)
        } else {
            address
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::cell::Cell;

    // Exercise the real native symbol lookup without requiring a GPU or EGL.
    fn loader() -> GlFunctionLoader {
        GlFunctionLoader {
            library: unsafe { Library::new("libc.so.6") }.unwrap(),
        }
    }

    #[test]
    fn exported_symbols_take_precedence_and_keep_working_after_lookup() {
        let loader = loader();
        let address = loader.get_proc_address("strlen", |_| panic!("Unexpected EGL fallback"));
        let strlen: unsafe extern "C" fn(*const std::ffi::c_char) -> usize =
            unsafe { std::mem::transmute(address) };
        assert_eq!(unsafe { strlen(b"Trimui\0".as_ptr().cast()) }, 6);
        assert_eq!(
            address,
            loader.get_proc_address("strlen", |_| panic!("Unexpected EGL fallback"))
        );
    }

    #[test]
    fn missing_symbol_passes_the_exact_name_to_egl_once() {
        let calls = Cell::new(0);
        let expected = b"extension marker".as_ptr().cast::<c_void>();
        let address = loader().get_proc_address("glTrimuiMissingExtension", |name| {
            assert_eq!(name.to_bytes(), b"glTrimuiMissingExtension");
            calls.set(calls.get() + 1);
            expected
        });
        assert_eq!(address, expected);
        assert_eq!(calls.get(), 1);
        assert!(loader()
            .get_proc_address("glTrimuiMissingExtension", |_| ptr::null())
            .is_null());
    }

    #[test]
    fn interior_nul_does_not_query_a_truncated_name() {
        assert!(loader()
            .get_proc_address("strlen\0suffix", |_| panic!("Unexpected EGL fallback"))
            .is_null());
    }
}
