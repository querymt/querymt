//! `qmt://` invite links that reach a running or starting app.
//!
//! A link comes from the OS (macOS hands URLs to the running process, other
//! systems start a second launch that forwards over the instance socket) and
//! ends in [`Signal::Join`], which opens the Join dialog filled in. Links
//! that arrive before the host exists wait here; none is ever joined by
//! itself, and none is logged beyond its scheme and path prefix.

use std::sync::{Mutex, OnceLock};

use async_channel::Sender;

use super::Signal;

static SENDER: OnceLock<Sender<Signal>> = OnceLock::new();
static HELD: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Hand a link to the app: now when the host runs, else once it does.
pub(crate) fn submit(link: String) {
    // Checked under the lock `attach` takes: a link is never held after
    // the held ones were delivered.
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    match SENDER.get() {
        Some(signals) => {
            let _ = signals.try_send(Signal::Join(link));
        }
        None => held.push(link),
    }
}

/// The host exists: deliver what waited.
pub(crate) fn attach(signals: Sender<Signal>) {
    let held: Vec<String> = {
        let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
        let _ = SENDER.set(signals.clone());
        std::mem::take(&mut *held)
    };
    for link in held {
        let _ = signals.try_send(Signal::Join(link));
    }
}

/// `link` as it may be logged: scheme and path prefix, never the token.
pub(crate) fn redacted(link: &str) -> String {
    // A query or fragment may carry the token too: never log past them.
    let link = link.trim();
    let link = link.split(['?', '#']).next().unwrap_or("");
    match link.strip_prefix("qmt://") {
        Some(rest) => {
            let mut parts = rest.splitn(3, '/');
            let (host, action) = (parts.next().unwrap_or(""), parts.next());
            match action {
                Some(action) if !action.is_empty() => format!("qmt://{host}/{action}/…"),
                _ => format!("qmt://{host}"),
            }
        }
        None => "<not a qmt link>".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::redacted;

    #[test]
    fn logs_never_carry_the_token() {
        assert_eq!(
            redacted("qmt://mesh/join/SECRETTOKEN123"),
            "qmt://mesh/join/…"
        );
        assert_eq!(redacted("qmt://something/else"), "qmt://something/else/…");
        assert_eq!(redacted("https://example.com/x?t=1"), "<not a qmt link>");
        assert!(!redacted("qmt://mesh/join/SECRETTOKEN123").contains("SECRET"));
        assert!(!redacted("qmt://mesh/join?t=SECRETTOKEN123").contains("SECRET"));
        assert!(!redacted("qmt://mesh#SECRETTOKEN123").contains("SECRET"));
    }
}
