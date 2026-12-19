//! Captures WARN events of the current thread's tracing subscriber.

use std::collections::HashMap;
use std::sync::Arc;

/// Collects the fields of WARN events. Install with
/// [`WarnEvents::install`] and keep the returned guard alive.
#[derive(Clone, Default)]
pub struct WarnEvents(Arc<parking_lot::Mutex<Vec<HashMap<String, String>>>>);

impl WarnEvents {
    /// Makes this collector the thread's subscriber until the guard drops.
    pub fn install(&self) -> tracing::subscriber::DefaultGuard {
        use tracing_subscriber::layer::SubscriberExt;
        tracing::subscriber::set_default(tracing_subscriber::registry().with(self.clone()))
    }

    /// The fields of every WARN event seen so far.
    pub fn events(&self) -> Vec<HashMap<String, String>> {
        self.0.lock().clone()
    }

    /// Whether a WARN event carries field `var` equal to `name`.
    pub fn warned_about_var(&self, name: &str) -> bool {
        self.0
            .lock()
            .iter()
            .any(|fields| fields.get("var").map(String::as_str) == Some(name))
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for WarnEvents {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        struct Fields(HashMap<String, String>);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0
                    .insert(field.name().to_string(), format!("{value:?}"));
            }
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0.insert(field.name().to_string(), value.to_string());
            }
        }
        if *event.metadata().level() != tracing::Level::WARN {
            return;
        }
        let mut fields = Fields(HashMap::new());
        event.record(&mut fields);
        self.0.lock().push(fields.0);
    }
}
