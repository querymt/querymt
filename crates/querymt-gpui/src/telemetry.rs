//! OpenTelemetry export, modelled on QueryMT's `querymt-utils::telemetry`:
//! the same crates and versions, the same resource attributes, the same
//! environment variables and the same subscriber shape (console `fmt` layer,
//! then OTLP traces, logs and metrics).
//!
//! Where it goes (see [`Destination`]), as QueryMT does it:
//! - **Usage data on** (the user's choice, `crate::usage_data`): to
//!   `https://otel.query.mt`, the collector `qmtcode` reports to, scrubbed by
//!   `querymt-telemetry-scrub` (no paths, host name, error text or log
//!   messages; see `docs/docs/telemetry.md`). The choice is
//!   read when the app starts; turning it off later closes the export at once,
//!   turning it on later applies at the next start.
//! - **`OTEL_EXPORTER_OTLP_ENDPOINT` set**: to that collector instead, in full
//!   detail, whatever the usage data choice says (a developer's own collector).
//!   A signal's own variable (`OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`, ...) wins
//!   for that signal, as in the OTLP exporters. Each signal is scrubbed by where
//!   it actually goes: one that resolves to `otel.query.mt` is scrubbed and
//!   governed by the usage data choice like the default (see [`routes`]);
//!   the signals sent to the developer's collector are not.
//! - **`QMT_NO_TELEMETRY` set**, or the choice off or not made yet: nowhere.
//!
//! Difference from QueryMT: **a dedicated one-thread Tokio runtime** hosts the
//! gRPC (tonic) channels, since the UI does not run on Tokio. Export is
//! OTLP/gRPC as in QueryMT.
//!
//! | Variable | Default | Meaning |
//! |---|---|---|
//! | `OTEL_EXPORTER_OTLP_ENDPOINT` | *(unset)* | Own collector base URL, e.g. `http://localhost:4317` (OTLP/gRPC); replaces `otel.query.mt`. |
//! | `QMT_NO_TELEMETRY` | *(unset)* | Any value disables export. |
//! | `QMT_TELEMETRY_LEVEL` | `info` | Filter for exported spans and logs; `info,querymt_gpui=debug` adds per-frame scroll samples. |
//! | `OTEL_METRIC_EXPORT_INTERVAL` | `60000` | Metric export interval in ms (SDK standard). |
//! | `RUST_LOG` | `error` | Console filter, independent of export. |

#![cfg_attr(
    target_family = "wasm",
    allow(dead_code, reason = "not used by the web build")
)]

#[cfg(not(target_family = "wasm"))]
pub use native::*;

/// The browser build has no exporter: instrumentation compiles to no-ops.
#[cfg(target_family = "wasm")]
mod web {
    pub fn enabled() -> bool {
        false
    }
    pub fn set_user_choice(_: bool) {}
    pub fn record_step(_: f64) {}
    pub fn record_shift(_: f64) {}
    pub fn record_jump(_: &'static str) {}
    pub fn record_follow_engaged() {}
    pub fn record_remeasure() {}
    pub fn record_history_load(_: &'static str) {}
    pub fn record_frame(_: f64, _: usize) {}
    pub fn record_row(_: f64, _: &'static str, _: usize) {}
}
#[cfg(target_family = "wasm")]
pub use web::*;

/// Session open in flight: id and start time (ms since epoch).
static SESSION_OPEN: std::sync::Mutex<Option<(String, f64)>> = std::sync::Mutex::new(None);

/// A session open started (click → `session/load`).
pub fn mark_session_open(session_id: &str) {
    if let Ok(mut open) = SESSION_OPEN.lock() {
        *open = Some((session_id.to_string(), crate::util::now_ms()));
    }
}

/// The transcript of `session_id` rendered with `items` rows after loading:
/// logs time from the open once per open.
pub fn session_rendered(session_id: &str, items: usize) {
    let Ok(mut open) = SESSION_OPEN.lock() else {
        return;
    };
    if let Some((id, started)) = open.as_ref()
        && id == session_id
    {
        let elapsed = crate::util::now_ms() - started;
        tracing::info!(
            session.open_to_render_ms = elapsed,
            session.items = items,
            "session first render"
        );
        *open = None;
    }
}

#[cfg(not(target_family = "wasm"))]
mod native {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

    use opentelemetry::KeyValue;
    use opentelemetry::trace::TracerProvider as _;
    use opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge;
    use opentelemetry_sdk::Resource;
    use opentelemetry_sdk::logs::SdkLoggerProvider;
    use opentelemetry_sdk::metrics::SdkMeterProvider;
    use opentelemetry_sdk::trace::{IdGenerator, RandomIdGenerator, SdkTracerProvider};
    use opentelemetry_semantic_conventions::{SCHEMA_URL, resource::SERVICE_VERSION};
    pub use querymt_telemetry_scrub::{Route, Routes, Signal};
    use tracing_subscriber::filter::{FilterExt as _, dynamic_filter_fn};
    use tracing_subscriber::prelude::*;
    use tracing_subscriber::{EnvFilter, Layer, Registry};

    pub const SERVICE_NAME: &str = "querymt-gpui";

    /// Exporter internals must not feed their own spans and logs back into the
    /// exporter; QueryMT's `iroh=warn` default serves the same purpose.
    const EXPORTER_QUIET: &str = "hyper=off,hyper_util=off,h2=off,tonic=off,tower=off,opentelemetry=off,opentelemetry_sdk=off,opentelemetry_otlp=off,opentelemetry_http=off";

    /// Exporters are built and running.
    static ENABLED: AtomicBool = AtomicBool::new(false);
    /// The signals (one bit each, see [`bit`]) whose exporter sends to
    /// `otel.query.mt`: the usage data choice governs those, and only those
    /// (not a signal sent to a developer's own collector).
    static HOSTED: AtomicU8 = AtomicU8::new(0);
    /// The usage data choice: closed, nothing is exported to `otel.query.mt`.
    static CHOICE: AtomicBool = AtomicBool::new(true);

    /// Where export goes.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Destination {
        Off,
        /// `https://otel.query.mt`.
        QueryMt,
        /// The user's own collector (`OTEL_EXPORTER_OTLP_ENDPOINT`).
        Developer(String),
    }

    /// The routes of traces, logs and metrics for `destination`, resolved as
    /// QueryMT resolves them ([`Routes::resolve`], shared with
    /// `querymt-utils`): for a developer's collector, a signal's own variable
    /// (`OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`, ...) before the general one.
    /// `var` reads one environment variable. Each route is scrubbed by where it
    /// goes, so an own collector that is `otel.query.mt`, for every signal or
    /// one, is scrubbed like the default. `None` when nothing is exported.
    pub fn routes(
        destination: &Destination,
        var: impl Fn(&str) -> Option<String>,
    ) -> Option<Routes> {
        match destination {
            Destination::Off => None,
            // Every signal to `otel.query.mt`, whatever the variables say.
            Destination::QueryMt => Some(Routes::resolve(
                Some(crate::usage_data::OTLP_ENDPOINT),
                var,
                crate::usage_data::OTLP_ENDPOINT,
            )),
            Destination::Developer(general) => Some(Routes::resolve(None, var, general)),
        }
    }

    /// The bit of `signal` in [`HOSTED`].
    const fn bit(signal: Signal) -> u8 {
        match signal {
            Signal::Traces => 1,
            Signal::Logs => 2,
            Signal::Metrics => 4,
        }
    }

    /// The signals of `routes` that go to `otel.query.mt`, as [`HOSTED`] bits.
    fn hosted(routes: &Routes) -> u8 {
        routes
            .iter()
            .filter(|(_, route)| route.scrub)
            .fold(0, |bits, (signal, _)| bits | bit(signal))
    }

    /// `no_telemetry`: `QMT_NO_TELEMETRY` is set. `own_endpoint`:
    /// `OTEL_EXPORTER_OTLP_ENDPOINT`. `usage_data`: the effective usage data
    /// choice (already off when the environment forbids it).
    pub fn destination(
        no_telemetry: bool,
        own_endpoint: Option<String>,
        usage_data: bool,
    ) -> Destination {
        if no_telemetry {
            return Destination::Off;
        }
        match own_endpoint.filter(|e| !e.trim().is_empty()) {
            Some(endpoint) => Destination::Developer(endpoint),
            None if usage_data => Destination::QueryMt,
            None => Destination::Off,
        }
    }

    /// The usage data choice changed. Closing it stops export to
    /// `otel.query.mt` at once; opening it again resumes only when this run
    /// built the exporters.
    pub fn set_user_choice(on: bool) {
        CHOICE.store(on, Ordering::Relaxed);
    }

    /// Whether `signal` may be recorded: its collector is a developer's own,
    /// or the usage data choice is open.
    fn gate_open(signal: Signal) -> bool {
        HOSTED.load(Ordering::Relaxed) & bit(signal) == 0 || CHOICE.load(Ordering::Relaxed)
    }

    struct Providers {
        tracer: SdkTracerProvider,
        logger: SdkLoggerProvider,
        meter: SdkMeterProvider,
        // Keep the tonic channel workers alive through provider shutdown.
        _runtime: tokio::runtime::Runtime,
    }

    static PROVIDERS: Mutex<Option<Providers>> = Mutex::new(None);

    /// Whether OTLP export is on; instrumentation that does real work per frame
    /// checks this first, so the default build pays nothing.
    pub fn enabled() -> bool {
        ENABLED.load(Ordering::Relaxed) && Signal::ALL.into_iter().any(gate_open)
    }

    /// Same identity attributes as QueryMT's `resource()`.
    fn resource() -> Resource {
        Resource::builder()
            .with_attributes([
                KeyValue::new(
                    "service.instance.id",
                    RandomIdGenerator::default().new_trace_id().to_string(),
                ),
                KeyValue::new("process.pid", i64::from(std::process::id())),
            ])
            .with_service_name(SERVICE_NAME)
            .with_schema_url(
                [KeyValue::new(SERVICE_VERSION, crate::util::APP_VERSION)],
                SCHEMA_URL,
            )
            .build()
    }

    /// Install the global subscriber. `usage_data`: the effective usage data
    /// choice. Returns the collector endpoint when OTLP export started (or
    /// `traces=… logs=… metrics=…` when the signals go to different ones),
    /// `None` when only the console layer was installed. Failures leave the
    /// app running without export.
    pub fn init(usage_data: bool) -> Option<String> {
        let console = tracing_subscriber::fmt::layer()
            .with_writer(std::io::stderr)
            .with_target(true)
            .with_filter(
                EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("error")),
            )
            .boxed();
        let mut layers: Vec<Box<dyn Layer<Registry> + Send + Sync>> = vec![console];

        let destination = destination(
            std::env::var_os(crate::usage_data::ENV_OFF).is_some(),
            std::env::var(querymt_telemetry_scrub::GENERAL_ENDPOINT_VAR).ok(),
            usage_data,
        );
        let routes = routes(&destination, |name| std::env::var(name).ok());
        // A signal sent to `otel.query.mt` is under the usage data choice,
        // whichever variable named the collector; the others are not. Set
        // before the subscriber is installed: the export layers read it from
        // their first event on.
        HOSTED.store(routes.as_ref().map_or(0, hosted), Ordering::Relaxed);
        CHOICE.store(usage_data, Ordering::Relaxed);
        let endpoint = routes.as_ref().map(Routes::to_string);
        let providers = routes.as_ref().map(build_providers);
        if let Some(Ok(Providers { tracer, logger, .. })) = &providers {
            let level = std::env::var("QMT_TELEMETRY_LEVEL").unwrap_or_else(|_| "info".into());
            // The usage data choice is checked on every event, so turning it
            // off closes export without a restart.
            let filter = |signal: Signal| {
                dynamic_filter_fn(
                    move |_: &tracing::Metadata<'_>,
                          _: &tracing_subscriber::layer::Context<'_, Registry>| {
                        gate_open(signal)
                    },
                )
                .and(EnvFilter::new(format!("{level},{EXPORTER_QUIET}")))
            };
            layers.push(
                tracing_opentelemetry::layer()
                    .with_tracer(tracer.tracer("querymt-gpui"))
                    .with_filter(filter(Signal::Traces))
                    .boxed(),
            );
            layers.push(
                OpenTelemetryTracingBridge::new(logger)
                    .with_filter(filter(Signal::Logs))
                    .boxed(),
            );
        }
        if tracing::subscriber::set_global_default(Registry::default().with(layers)).is_err() {
            return None;
        }
        let (Some(endpoint), Some(providers)) = (endpoint, providers) else {
            return None;
        };
        let providers = match providers {
            Ok(providers) => providers,
            Err(error) => {
                tracing::error!(%error, "OTLP telemetry initialization failed");
                return None;
            }
        };
        let mut slot = PROVIDERS.lock().ok()?;
        opentelemetry::global::set_meter_provider(providers.meter.clone());
        *slot = Some(providers);
        ENABLED.store(true, Ordering::Relaxed);
        tracing::info!(endpoint = %endpoint, "OTLP telemetry initialized");
        Some(endpoint)
    }

    /// One exporter per signal, each sent to its route's collector. A route
    /// to `otel.query.mt` scrubs that signal and its resource (see
    /// `querymt_telemetry_scrub`); a developer's own collector gets full detail.
    fn build_providers(
        Routes {
            traces,
            logs,
            metrics,
        }: &Routes,
    ) -> Result<Providers, String> {
        // Metric labels cannot be rewritten at the exporter; call sites ask this flag.
        querymt_telemetry_scrub::set_active(metrics.scrub);
        use opentelemetry_otlp::{WithExportConfig as _, WithTonicConfig as _};
        // tonic spawns each channel's connection worker on the runtime that is
        // current when the exporter is built; the SDK's export threads then
        // only hand requests to that worker, so they need no runtime of their own.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("otlp-export")
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let guard = runtime.enter();
        let tls = || tonic::transport::ClientTlsConfig::new().with_enabled_roots();
        // The endpoint is always explicit, so no exporter reads another
        // variable than the route was resolved from.
        let spans = opentelemetry_otlp::SpanExporter::builder()
            .with_tonic()
            .with_endpoint(traces.endpoint.clone())
            .with_tls_config(tls())
            .build()
            .map_err(|e| e.to_string())?;
        let log_exporter = opentelemetry_otlp::LogExporter::builder()
            .with_tonic()
            .with_endpoint(logs.endpoint.clone())
            .with_tls_config(tls())
            .build()
            .map_err(|e| e.to_string())?;
        let metric_exporter = opentelemetry_otlp::MetricExporter::builder()
            .with_tonic()
            .with_endpoint(metrics.endpoint.clone())
            .with_tls_config(tls())
            .build()
            .map_err(|e| e.to_string())?;
        drop(guard);
        let full = resource();
        let resource = |route: &Route| {
            if route.scrub {
                querymt_telemetry_scrub::scrub_resource(&full)
            } else {
                full.clone()
            }
        };
        let tracer = SdkTracerProvider::builder().with_resource(resource(traces));
        let tracer = if traces.scrub {
            tracer
                .with_batch_exporter(querymt_telemetry_scrub::ScrubbingSpanExporter::new(spans))
                .build()
        } else {
            tracer.with_batch_exporter(spans).build()
        };
        let logger = SdkLoggerProvider::builder()
            .with_resource(resource(logs))
            // Normalize before the batch processor clones the record.
            .with_log_processor(EventTimestampProcessor);
        let logger = if logs.scrub {
            logger.with_log_processor(querymt_telemetry_scrub::ScrubbingLogProcessor::new())
        } else {
            logger
        };
        Ok(Providers {
            tracer,
            logger: logger.with_batch_exporter(log_exporter).build(),
            meter: SdkMeterProvider::builder()
                .with_resource(resource(metrics))
                .with_periodic_exporter(metric_exporter)
                .build(),
            _runtime: runtime,
        })
    }

    /// As in QueryMT: `tracing` events carry no event timestamp, so use the
    /// observed time (otherwise collectors show 1970).
    #[derive(Debug)]
    struct EventTimestampProcessor;

    impl opentelemetry_sdk::logs::LogProcessor for EventTimestampProcessor {
        fn emit(
            &self,
            record: &mut opentelemetry_sdk::logs::SdkLogRecord,
            _: &opentelemetry::InstrumentationScope,
        ) {
            use opentelemetry::logs::LogRecord as _;
            if record.timestamp().is_none()
                && let Some(observed) = record.observed_timestamp()
            {
                record.set_timestamp(observed);
            }
        }

        fn force_flush(&self) -> opentelemetry_sdk::error::OTelSdkResult {
            Ok(())
        }

        fn shutdown_with_timeout(
            &self,
            _: std::time::Duration,
        ) -> opentelemetry_sdk::error::OTelSdkResult {
            Ok(())
        }

        fn event_enabled(
            &self,
            _: opentelemetry::logs::Severity,
            _: &str,
            _: Option<&str>,
        ) -> bool {
            // A transform alone must not enable logging without an exporter.
            false
        }
    }

    /// Flush and shut the providers down; call once on exit. Best effort.
    pub fn shutdown() {
        let Some(providers) = PROVIDERS.lock().ok().and_then(|mut p| p.take()) else {
            return;
        };
        ENABLED.store(false, Ordering::Relaxed);
        let _ = providers.tracer.shutdown();
        let _ = providers.logger.shutdown();
        let _ = providers.meter.shutdown();
    }

    /// Scroll-path metric instruments (no-ops until a meter provider is set).
    pub mod scroll {
        use std::sync::OnceLock;

        use opentelemetry::metrics::{Counter, Histogram};

        pub struct Instruments {
            /// Distance of each injected smooth-scroll step, px (signed: + is up).
            pub step: Histogram<f64>,
            /// Visible content movement per frame, px.
            pub shift: Histogram<f64>,
            /// Frames where content moved against, or far past, the scroll input.
            pub jumps: Counter<u64>,
            /// Tail-follow turning back on while the user scrolls.
            pub follow_engaged: Counter<u64>,
            /// Transcript rows remeasured (height change, same identity).
            pub remeasure: Counter<u64>,
            /// Older-history page loads, by `outcome`.
            pub history_loads: Counter<u64>,
            /// Transcript build, layout and prepaint per frame, ms.
            pub frame_ms: Histogram<f64>,
            /// Transcript rows built per frame.
            pub frame_rows: Histogram<u64>,
            /// Time to build one transcript row, ms, by `kind` and `entries`.
            pub row_ms: Histogram<f64>,
        }

        pub fn instruments() -> &'static Instruments {
            static INSTRUMENTS: OnceLock<Instruments> = OnceLock::new();
            INSTRUMENTS.get_or_init(|| {
                let meter = opentelemetry::global::meter(super::SERVICE_NAME);
                Instruments {
                    step: meter
                        .f64_histogram("querymt_gpui.scroll.step")
                        .with_unit("px")
                        .with_description("Injected smooth-scroll step")
                        .build(),
                    shift: meter
                        .f64_histogram("querymt_gpui.transcript.frame_shift")
                        .with_unit("px")
                        .with_description("Visible transcript movement per frame")
                        .build(),
                    jumps: meter
                        .u64_counter("querymt_gpui.transcript.scroll_jump")
                        .with_description("Frames moving against or past the scroll input")
                        .build(),
                    follow_engaged: meter
                        .u64_counter("querymt_gpui.transcript.follow_tail_engaged")
                        .with_description("Tail-follow re-engaged")
                        .build(),
                    remeasure: meter
                        .u64_counter("querymt_gpui.transcript.remeasure")
                        .with_description("Rows remeasured after a height change")
                        .build(),
                    history_loads: meter
                        .u64_counter("querymt_gpui.transcript.history_load")
                        .with_description("Older history pages requested")
                        .build(),
                    frame_ms: meter
                        .f64_histogram("querymt_gpui.transcript.frame_ms")
                        .with_unit("ms")
                        .with_description("Transcript build, layout and prepaint per frame")
                        .with_boundaries(vec![
                            2., 4., 8., 12., 16., 24., 33., 50., 100., 200., 500.,
                        ])
                        .build(),
                    frame_rows: meter
                        .u64_histogram("querymt_gpui.transcript.frame_rows")
                        .with_description("Transcript rows built per frame")
                        .with_boundaries(vec![5., 10., 20., 40., 80., 160., 320.])
                        .build(),
                    row_ms: meter
                        .f64_histogram("querymt_gpui.transcript.row_ms")
                        .with_unit("ms")
                        .with_description("Time to build one transcript row")
                        .with_boundaries(vec![0.1, 0.25, 0.5, 1., 2., 4., 8., 16., 33., 100.])
                        .build(),
                }
            })
        }
    }

    fn record(f: impl FnOnce(&scroll::Instruments)) {
        if ENABLED.load(Ordering::Relaxed) && gate_open(Signal::Metrics) {
            f(scroll::instruments());
        }
    }
    pub fn record_step(px: f64) {
        record(|m| m.step.record(px, &[]));
    }
    pub fn record_shift(px: f64) {
        record(|m| m.shift.record(px, &[]));
    }
    pub fn record_jump(kind: &'static str) {
        record(|m| m.jumps.add(1, &[KeyValue::new("kind", kind)]));
    }
    pub fn record_follow_engaged() {
        record(|m| m.follow_engaged.add(1, &[]));
    }
    pub fn record_remeasure() {
        record(|m| m.remeasure.add(1, &[]));
    }
    pub fn record_history_load(outcome: &'static str) {
        record(|m| m.history_loads.add(1, &[KeyValue::new("outcome", outcome)]));
    }
    pub fn record_frame(ms: f64, rows: usize) {
        record(|m| {
            m.frame_ms.record(ms, &[]);
            m.frame_rows.record(rows as u64, &[]);
        });
    }
    /// `entries`: work entries the row holds (0 for other rows), bucketed so
    /// a slow kind of row stands out without unbounded attribute values.
    pub fn record_row(ms: f64, kind: &'static str, entries: usize) {
        let size = match entries {
            0 => "0",
            1..50 => "<50",
            50..500 => "<500",
            _ => "500+",
        };
        record(|m| {
            m.row_ms.record(
                ms,
                &[KeyValue::new("kind", kind), KeyValue::new("entries", size)],
            )
        });
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn own() -> Option<String> {
            Some("http://localhost:4317".into())
        }

        #[test]
        fn usage_data_sends_to_query_mt() {
            assert_eq!(destination(false, None, true), Destination::QueryMt);
            assert_eq!(
                destination(false, Some("  ".into()), true),
                Destination::QueryMt
            );
        }

        #[test]
        fn not_asked_or_off_sends_nowhere() {
            assert_eq!(destination(false, None, false), Destination::Off);
        }

        #[test]
        fn an_own_collector_wins_whatever_the_choice_says() {
            let developer = Destination::Developer("http://localhost:4317".into());
            assert_eq!(destination(false, own(), true), developer);
            assert_eq!(destination(false, own(), false), developer);
        }

        #[test]
        fn the_environment_switch_stops_everything() {
            assert_eq!(destination(true, own(), true), Destination::Off);
            assert_eq!(destination(true, None, true), Destination::Off);
        }

        fn route(endpoint: &str, scrub: bool) -> Route {
            Route {
                endpoint: endpoint.into(),
                scrub,
            }
        }

        fn same(route: Route) -> Routes {
            Routes {
                traces: route.clone(),
                logs: route.clone(),
                metrics: route,
            }
        }

        fn only_traces_hosted(name: &str) -> Option<String> {
            (name == Signal::Traces.endpoint_var()).then(|| "https://otel.query.mt".to_owned())
        }

        #[test]
        fn each_signal_is_scrubbed_by_the_collector_it_goes_to() {
            let none = |_: &str| None;
            assert_eq!(routes(&Destination::Off, none), None);
            let hosted = same(route(crate::usage_data::OTLP_ENDPOINT, true));
            assert_eq!(routes(&Destination::QueryMt, none), Some(hosted.clone()));
            // The default sends every signal to `otel.query.mt`, as before.
            let own_logs = |name: &str| {
                (name == Signal::Logs.endpoint_var()).then(|| "http://localhost:4317".to_owned())
            };
            assert_eq!(routes(&Destination::QueryMt, own_logs), Some(hosted));

            let local = route("http://localhost:4317", false);
            let developer = Destination::Developer("http://localhost:4317".into());
            assert_eq!(routes(&developer, none), Some(same(local.clone())));

            // An own collector that is `otel.query.mt` is scrubbed.
            let own_hosted = Destination::Developer("https://otel.query.mt".into());
            let scrubbed = route("https://otel.query.mt", true);
            assert_eq!(routes(&own_hosted, none), Some(same(scrubbed.clone())));

            // A signal's own variable wins for that signal only.
            assert_eq!(
                routes(&developer, only_traces_hosted),
                Some(Routes {
                    traces: scrubbed,
                    logs: local.clone(),
                    metrics: local,
                })
            );
        }

        #[test]
        fn closing_the_choice_stops_export_to_query_mt_only() {
            // Process-wide state: restored at the end.
            let developer = Destination::Developer("http://localhost:4317".into());
            let mixed = routes(&developer, only_traces_hosted).expect("routes");
            HOSTED.store(hosted(&mixed), Ordering::Relaxed);
            set_user_choice(false);
            assert!(!gate_open(Signal::Traces), "hosted traces stop");
            assert!(
                gate_open(Signal::Logs) && gate_open(Signal::Metrics),
                "signals to an own collector are not governed by the choice"
            );
            set_user_choice(true);
            assert!(Signal::ALL.into_iter().all(gate_open));

            HOSTED.store(
                hosted(&same(route("https://otel.query.mt", true))),
                Ordering::Relaxed,
            );
            set_user_choice(false);
            assert!(!Signal::ALL.into_iter().any(gate_open));

            HOSTED.store(0, Ordering::Relaxed);
            assert!(Signal::ALL.into_iter().all(gate_open));
            set_user_choice(true);
        }
    }
}
