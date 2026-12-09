//! Test doubles for the Swift shim.

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::bridge::{EventCallback, RawHandle, Shim};

/// How a [`FakeShim`] answers `start`.
pub(crate) enum Script {
    /// Emit these event JSON strings right away (the last one should be terminal).
    Events(Vec<String>),
    /// Emit these events, then wait for `cancel`, which emits a `cancelled` error.
    UntilCancelled(Vec<String>),
}

pub(crate) struct FakeShim {
    pub availability: Mutex<String>,
    pub script: Mutex<Script>,
    pub requests: Mutex<Vec<String>>,
    pub availability_requests: Mutex<Vec<String>>,
    pub cancels: AtomicUsize,
    pub releases: AtomicUsize,
    pending: Mutex<Option<(usize, EventCallback)>>,
}

impl FakeShim {
    pub fn new(availability: &str, script: Script) -> Arc<Self> {
        Arc::new(Self {
            availability: Mutex::new(availability.to_owned()),
            script: Mutex::new(script),
            requests: Mutex::new(Vec::new()),
            availability_requests: Mutex::new(Vec::new()),
            cancels: AtomicUsize::new(0),
            releases: AtomicUsize::new(0),
            pending: Mutex::new(None),
        })
    }

    pub fn with_events(events: &[&str]) -> Arc<Self> {
        Self::new(
            r#"{"state":"ready","spotlight":false}"#,
            Script::Events(events.iter().map(|e| (*e).to_owned()).collect()),
        )
    }

    pub fn last_request(&self) -> serde_json::Value {
        let requests = self.requests.lock().unwrap();
        serde_json::from_str(requests.last().expect("no request was started")).unwrap()
    }
}

fn emit(callback: EventCallback, ctx: usize, json: &str) {
    // SAFETY: `ctx` is the live context handed to `start`; the JSON outlives the call.
    unsafe { callback(ctx as *mut c_void, json.as_ptr(), json.len()) }
}

impl Shim for FakeShim {
    fn availability(&self, request: &str) -> String {
        self.availability_requests
            .lock()
            .unwrap()
            .push(request.to_owned());
        self.availability.lock().unwrap().clone()
    }

    fn start(&self, request: &[u8], ctx: *mut c_void, callback: EventCallback) -> RawHandle {
        self.requests
            .lock()
            .unwrap()
            .push(String::from_utf8_lossy(request).into_owned());
        match &*self.script.lock().unwrap() {
            Script::Events(events) => {
                for event in events {
                    emit(callback, ctx as usize, event);
                }
            }
            Script::UntilCancelled(events) => {
                for event in events {
                    emit(callback, ctx as usize, event);
                }
                *self.pending.lock().unwrap() = Some((ctx as usize, callback));
            }
        }
        1
    }

    fn cancel(&self, _handle: RawHandle) {
        self.cancels.fetch_add(1, Ordering::SeqCst);
        if let Some((ctx, callback)) = self.pending.lock().unwrap().take() {
            emit(
                callback,
                ctx,
                r#"{"type":"error","kind":"cancelled","message":"request cancelled"}"#,
            );
        }
    }

    fn release(&self, _handle: RawHandle) {
        self.releases.fetch_add(1, Ordering::SeqCst);
    }
}
