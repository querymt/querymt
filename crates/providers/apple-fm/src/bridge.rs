//! The Rust half of the C interface (design D1, D3): events, the shim abstraction,
//! the callback trampoline and the RAII request handle.
//!
//! `Shim` has two implementations: `ffi::RealShim` (calls the Swift library) and
//! `unavailable::UnavailableShim`. Tests use fakes.

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::slice;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use serde::Deserialize;

/// Version of the C interface this crate was written against (`afm_shim_version`).
pub const SHIM_VERSION: u32 = 1;

/// One event from the Swift shim. Exactly one terminal event (`Done` or `Error`)
/// ends every request.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Delta {
        text: String,
    },
    ToolCall {
        id: String,
        name: String,
        /// Arguments as a JSON object string.
        arguments: String,
    },
    Done {
        /// `stop`, `length`, `content_filter` or `tool_calls`.
        finish: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        sources: Vec<String>,
    },
    Error {
        /// `context_window`, `rate_limited`, `invalid_request`, `not_ready`,
        /// `unavailable`, `cancelled` or `provider`.
        kind: String,
        message: String,
    },
}

impl Event {
    pub fn is_terminal(&self) -> bool {
        matches!(self, Event::Done { .. } | Event::Error { .. })
    }
}

/// Model availability as reported by `afm_availability`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Availability {
    /// `ready`, `not_ready` or `unavailable`.
    pub state: String,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    /// Whether this build and OS can run the Spotlight search tool.
    #[serde(default)]
    pub spotlight: bool,
    /// The model's context window in tokens, when the SDK reports it.
    #[serde(default)]
    pub context_size: Option<u64>,
}

impl Availability {
    pub fn unavailable(reason: &str, message: &str) -> Self {
        Self {
            state: "unavailable".into(),
            reason: Some(reason.into()),
            message: Some(message.into()),
            spotlight: false,
            context_size: None,
        }
    }

    pub fn is_ready(&self) -> bool {
        self.state == "ready"
    }

    pub fn parse(json: &str) -> Self {
        serde_json::from_str(json).unwrap_or_else(|e| {
            Self::unavailable(
                "bad_report",
                &format!("the Apple Foundation Models shim returned an unreadable report: {e}"),
            )
        })
    }
}

/// Callback the shim invokes for each event. The JSON is borrowed for the call.
pub type EventCallback = unsafe extern "C" fn(*mut c_void, *const u8, usize);

/// An opaque handle value returned by `afm_start`.
pub type RawHandle = usize;

/// The calls into the Swift shim. Implemented by `ffi::RealShim`,
/// `unavailable::UnavailableShim` and test fakes.
pub trait Shim: Send + Sync {
    /// `afm_availability`: request JSON in, report JSON out.
    fn availability(&self, request: &str) -> String;
    /// `afm_start`: events arrive on `callback(ctx, ..)`, possibly before this returns.
    fn start(&self, request: &[u8], ctx: *mut c_void, callback: EventCallback) -> RawHandle;
    /// `afm_cancel`: idempotent.
    fn cancel(&self, handle: RawHandle);
    /// `afm_release`.
    fn release(&self, handle: RawHandle);
}

/// State shared between the callback and the Rust owner of a request.
pub(crate) struct CtxInner {
    sender: Mutex<Option<UnboundedSender<Event>>>,
    terminated: AtomicBool,
}

/// The `extern "C"` callback. It never unwinds into Swift: panics are caught.
///
/// # Safety
/// `ctx` must be the pointer made by [`start`] and not yet released by a terminal
/// event; `json` must be valid for `len` bytes for the duration of the call.
pub(crate) unsafe extern "C" fn trampoline(ctx: *mut c_void, json: *const u8, len: usize) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: forwarded from this function's contract.
        unsafe { handle_event(ctx, json, len) }
    }));
}

/// # Safety
/// Same as [`trampoline`].
unsafe fn handle_event(ctx: *mut c_void, json: *const u8, len: usize) {
    if ctx.is_null() {
        return;
    }
    let ptr = ctx as *const CtxInner;
    // SAFETY: `ctx` came from `Arc::into_raw`. The reference owned by the Swift side
    // stays alive until the terminal event below, so borrowing it here is sound.
    let inner = ManuallyDrop::new(unsafe { Arc::from_raw(ptr) });
    if inner.terminated.load(Ordering::Acquire) {
        return;
    }
    let bytes: &[u8] = if json.is_null() {
        &[]
    } else {
        // SAFETY: the shim guarantees `json` is valid for `len` bytes during the call.
        unsafe { slice::from_raw_parts(json, len) }
    };
    let event: Event = match serde_json::from_slice(bytes) {
        Ok(event) => event,
        Err(err) => {
            log::warn!("apple_fm: ignoring malformed shim event: {err}");
            return;
        }
    };
    let terminal = event.is_terminal();
    if terminal && inner.terminated.swap(true, Ordering::AcqRel) {
        return;
    }
    {
        let mut guard = inner.sender.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(tx) = guard.as_ref() {
            // A closed receiver (dropped stream) is fine: the shim is being cancelled.
            let _ = tx.unbounded_send(event);
        }
        if terminal {
            *guard = None;
        }
    }
    if terminal {
        // SAFETY: releases the reference the Swift side owned. Nothing touches `inner`
        // after this, and the shim sends no more events after the terminal one.
        drop(unsafe { Arc::from_raw(ptr) });
    }
}

/// One running request. Dropping it cancels the Swift task (if still running) and
/// releases the shim handle.
pub struct Handle {
    shim: Arc<dyn Shim>,
    raw: RawHandle,
    inner: Arc<CtxInner>,
}

impl Handle {
    /// Whether the terminal event has been delivered.
    pub fn is_finished(&self) -> bool {
        self.inner.terminated.load(Ordering::Acquire)
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.is_finished() {
            self.shim.cancel(self.raw);
        }
        self.shim.release(self.raw);
    }
}

/// Starts a request. The receiver yields the events, ending with the terminal one.
pub fn start(shim: &Arc<dyn Shim>, request: &[u8]) -> (Handle, UnboundedReceiver<Event>) {
    let (tx, rx) = unbounded();
    let inner = Arc::new(CtxInner {
        sender: Mutex::new(Some(tx)),
        terminated: AtomicBool::new(false),
    });
    // One reference travels to the shim as `ctx` and is dropped on the terminal event.
    let ctx = Arc::into_raw(Arc::clone(&inner)) as *mut c_void;
    let raw = shim.start(request, ctx, trampoline);
    (
        Handle {
            shim: Arc::clone(shim),
            raw,
            inner,
        },
        rx,
    )
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// Creates a context the way [`start`] does, for tests that act as the C caller.
    pub(crate) fn make_ctx() -> (*mut c_void, Arc<CtxInner>, UnboundedReceiver<Event>) {
        let (tx, rx) = unbounded();
        let inner = Arc::new(CtxInner {
            sender: Mutex::new(Some(tx)),
            terminated: AtomicBool::new(false),
        });
        let ctx = Arc::into_raw(Arc::clone(&inner)) as *mut c_void;
        (ctx, inner, rx)
    }

    pub(crate) fn call(ctx: *mut c_void, json: &str) {
        // SAFETY: `ctx` is live (tests keep a second reference) and `json` outlives the call.
        unsafe { trampoline(ctx, json.as_ptr(), json.len()) }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use futures::channel::mpsc::TryRecvError;

    #[test]
    fn trampoline_frees_context_after_terminal() {
        let (ctx, inner, mut rx) = make_ctx();
        assert_eq!(Arc::strong_count(&inner), 2);
        call(ctx, r#"{"type":"delta","text":"hi"}"#);
        assert_eq!(Arc::strong_count(&inner), 2);
        call(ctx, r#"{"type":"done","finish":"stop","text":"hi"}"#);
        // The Swift-side reference is gone and the channel is closed.
        assert_eq!(Arc::strong_count(&inner), 1);
        assert_eq!(rx.try_recv(), Ok(Event::Delta { text: "hi".into() }));
        assert!(matches!(rx.try_recv(), Ok(Event::Done { .. })));
        assert_eq!(rx.try_recv(), Err(TryRecvError::Closed));
    }

    #[test]
    fn trampoline_ignores_events_after_terminal() {
        let (ctx, inner, mut rx) = make_ctx();
        // Keep one extra reference so the late calls below touch live memory.
        let _keep = Arc::clone(&inner);
        call(ctx, r#"{"type":"error","kind":"cancelled","message":"x"}"#);
        // A misbehaving shim sends more events: they are dropped, not double-freed.
        call(ctx, r#"{"type":"delta","text":"late"}"#);
        call(ctx, r#"{"type":"done","finish":"stop"}"#);
        assert!(matches!(rx.try_recv(), Ok(Event::Error { .. })));
        assert_eq!(rx.try_recv(), Err(TryRecvError::Closed));
        assert_eq!(Arc::strong_count(&inner), 2);
    }

    #[test]
    fn trampoline_survives_malformed_json() {
        let (ctx, inner, mut rx) = make_ctx();
        call(ctx, "{not json");
        call(ctx, r#"{"type":"unknown_kind"}"#);
        // SAFETY: a null buffer with length 0 is the documented empty input.
        unsafe { trampoline(ctx, std::ptr::null(), 0) };
        // SAFETY: a null ctx must be ignored.
        unsafe { trampoline(std::ptr::null_mut(), std::ptr::null(), 0) };
        assert_eq!(
            rx.try_recv(),
            Err(TryRecvError::Empty),
            "no event and the channel is still open"
        );
        assert_eq!(Arc::strong_count(&inner), 2);
        call(ctx, r#"{"type":"done","finish":"stop"}"#);
        assert!(matches!(rx.try_recv(), Ok(Event::Done { .. })));
    }
}
