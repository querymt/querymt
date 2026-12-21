//! Where each OTLP signal goes, and whether it is scrubbed on the way.
//!
//! The scrub decision is only as good as the endpoint it is made for: if the
//! exporter is allowed to pick another collector than the one that was
//! checked (an empty endpoint makes it read `OTEL_EXPORTER_OTLP_*` itself),
//! a QueryMT collector can receive full detail. [`Routes::resolve`] therefore
//! resolves every signal's endpoint up front, as the OTLP exporters would, and
//! always to a non-empty value that the caller hands to the exporter
//! explicitly (`with_endpoint`), so no exporter reads a variable on its own.

use std::fmt;

use crate::is_querymt_endpoint;

/// The general OTLP endpoint variable, read when a signal has none of its own.
pub const GENERAL_ENDPOINT_VAR: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";

/// One OTLP signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Traces,
    Logs,
    Metrics,
}

impl Signal {
    pub const ALL: [Self; 3] = [Self::Traces, Self::Logs, Self::Metrics];

    /// The signal's own endpoint variable, which wins over
    /// [`GENERAL_ENDPOINT_VAR`] for that signal.
    pub const fn endpoint_var(self) -> &'static str {
        match self {
            Self::Traces => "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
            Self::Logs => "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT",
            Self::Metrics => "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT",
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Traces => "traces",
            Self::Logs => "logs",
            Self::Metrics => "metrics",
        }
    }
}

/// The collector one signal is sent to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub endpoint: String,
    /// The collector is QueryMT's own (`otel.query.mt`): the signal is
    /// scrubbed, and a usage data choice governs it.
    pub scrub: bool,
}

impl Route {
    /// A route to `endpoint`, scrubbed when it is QueryMT's own collector.
    pub fn to(endpoint: impl Into<String>) -> Self {
        let endpoint = endpoint.into();
        let scrub = is_querymt_endpoint(&endpoint);
        Self { endpoint, scrub }
    }
}

/// The routes of traces, logs and metrics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Routes {
    pub traces: Route,
    pub logs: Route,
    pub metrics: Route,
}

/// A configured value, unless it is empty or blank: the exporters skip an
/// empty value too and go on to the next source.
fn configured(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

impl Routes {
    /// Every signal to `endpoint`.
    pub fn all(endpoint: &str) -> Self {
        let route = Route::to(endpoint);
        Self {
            traces: route.clone(),
            logs: route.clone(),
            metrics: route,
        }
    }

    /// Resolve each signal's collector as the OTLP exporters do: `explicit`
    /// (a programmatic override) for every signal; else the signal's own
    /// variable ([`Signal::endpoint_var`]); else [`GENERAL_ENDPOINT_VAR`];
    /// else `default`. Empty or blank values count as unset. `var` reads one
    /// environment variable.
    ///
    /// Each resolved endpoint is non-empty (given a non-empty `default`), so
    /// the caller passes it to the exporter explicitly and the exporter sends
    /// where the scrub decision was made.
    pub fn resolve(
        explicit: Option<&str>,
        var: impl Fn(&str) -> Option<String>,
        default: &str,
    ) -> Self {
        debug_assert!(!default.trim().is_empty(), "the default endpoint is set");
        if let Some(explicit) = configured(explicit.map(str::to_owned)) {
            return Self::all(&explicit);
        }
        let general = configured(var(GENERAL_ENDPOINT_VAR));
        let route = |signal: Signal| {
            Route::to(
                configured(var(signal.endpoint_var()))
                    .or_else(|| general.clone())
                    .unwrap_or_else(|| default.trim().to_owned()),
            )
        };
        Self {
            traces: route(Signal::Traces),
            logs: route(Signal::Logs),
            metrics: route(Signal::Metrics),
        }
    }

    pub fn get(&self, signal: Signal) -> &Route {
        match signal {
            Signal::Traces => &self.traces,
            Signal::Logs => &self.logs,
            Signal::Metrics => &self.metrics,
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (Signal, &Route)> {
        Signal::ALL
            .into_iter()
            .map(|signal| (signal, self.get(signal)))
    }
}

/// The one endpoint when every signal shares it, else
/// `traces=… logs=… metrics=…`.
impl fmt::Display for Routes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.logs.endpoint == self.traces.endpoint
            && self.metrics.endpoint == self.traces.endpoint
        {
            return f.write_str(&self.traces.endpoint);
        }
        for (i, (signal, route)) in self.iter().enumerate() {
            if i > 0 {
                f.write_str(" ")?;
            }
            write!(f, "{}={}", signal.name(), route.endpoint)?;
        }
        Ok(())
    }
}
