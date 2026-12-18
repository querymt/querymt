//! Declarations of the Swift shim's C interface (design D1). Only built with `apple_fm_shim`.

use std::ffi::{CStr, c_char, c_void};
use std::sync::Arc;

use crate::bridge::{EventCallback, RawHandle, SHIM_VERSION, Shim};

unsafe extern "C" {
    fn afm_shim_version() -> u32;
    fn afm_availability(req: *const u8, len: usize) -> *mut c_char;
    fn afm_free(s: *mut c_char);
    fn afm_start(
        req: *const u8,
        len: usize,
        ctx: *mut c_void,
        on_event: Option<EventCallback>,
    ) -> *mut c_void;
    fn afm_cancel(handle: *mut c_void);
    fn afm_release(handle: *mut c_void);
}

/// The real Swift shim.
pub struct RealShim;

/// Loads the shim, checking that its interface version matches this crate.
pub fn load() -> Result<Arc<dyn Shim>, String> {
    // SAFETY: plain call into the linked Swift library.
    let version = unsafe { afm_shim_version() };
    if version != SHIM_VERSION {
        return Err(format!(
            "the Apple Foundation Models shim has interface version {version}, expected {SHIM_VERSION}"
        ));
    }
    Ok(Arc::new(RealShim))
}

impl Shim for RealShim {
    fn availability(&self, request: &str) -> String {
        // SAFETY: the buffer is valid for the call; the result is a malloc'ed C string
        // that `afm_free` releases.
        unsafe {
            let ptr = afm_availability(request.as_ptr(), request.len());
            if ptr.is_null() {
                return String::new();
            }
            let text = CStr::from_ptr(ptr).to_string_lossy().into_owned();
            afm_free(ptr);
            text
        }
    }

    fn start(&self, request: &[u8], ctx: *mut c_void, callback: EventCallback) -> RawHandle {
        // SAFETY: the request is borrowed for the call; `ctx` stays valid until the
        // terminal event (see `bridge::trampoline`).
        unsafe { afm_start(request.as_ptr(), request.len(), ctx, Some(callback)) as RawHandle }
    }

    fn cancel(&self, handle: RawHandle) {
        // SAFETY: `handle` came from `afm_start` and is released only once, in `Handle::drop`.
        unsafe { afm_cancel(handle as *mut c_void) }
    }

    fn release(&self, handle: RawHandle) {
        // SAFETY: as for `cancel`; this is the single release.
        unsafe { afm_release(handle as *mut c_void) }
    }
}
