use std::fmt;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use opentelemetry::InstrumentationScope;
use opentelemetry::logs::{LogRecord, Severity};
use opentelemetry::trace::TracerProvider as _;
use opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge;
use opentelemetry_otlp::WithExportConfig;
use opentelemetry_sdk::{
    Resource,
    error::OTelSdkResult,
    logs::{LogExporter, LogProcessor, SdkLogRecord, SdkLoggerProvider},
    metrics::SdkMeterProvider,
    trace::{IdGenerator, RandomIdGenerator, SdkTracerProvider},
};
use opentelemetry_semantic_conventions::{SCHEMA_URL, resource::SERVICE_VERSION};
use querymt_telemetry_scrub::{
    Routes, ScrubbingLogProcessor, ScrubbingSpanExporter, is_querymt_endpoint, scrub_resource,
};
use tracing_log::LogTracer;
use tracing_opentelemetry::OpenTelemetryLayer;
use tracing_subscriber::fmt as ts_fmt;
use tracing_subscriber::fmt::writer::BoxMakeWriter;
use tracing_subscriber::layer::Layer;
use tracing_subscriber::prelude::*;
use tracing_subscriber::{EnvFilter, Registry};

/// Default OTLP endpoint for telemetry
pub const DEFAULT_OTLP_ENDPOINT: &str = "https://otel.query.mt";

/// Returns the default OTLP endpoint. Useful for callers that need the value
/// without duplicating the constant.
pub fn default_otlp_endpoint() -> &'static str {
    DEFAULT_OTLP_ENDPOINT
}

/// Build a resource identifying the service and the exporting process.
pub fn resource(service_name: &str, service_version: &str) -> Resource {
    static PROCESS_ATTRIBUTES: OnceLock<Vec<opentelemetry::KeyValue>> = OnceLock::new();
    let process_attributes = PROCESS_ATTRIBUTES.get_or_init(|| {
        let mut attributes = vec![
            opentelemetry::KeyValue::new(
                "service.instance.id",
                RandomIdGenerator::default().new_trace_id().to_string(),
            ),
            opentelemetry::KeyValue::new("process.pid", i64::from(std::process::id())),
        ];
        let hostname = std::env::var("HOSTNAME")
            .ok()
            .filter(|name| !name.trim().is_empty())
            .or_else(|| {
                std::env::var("COMPUTERNAME")
                    .ok()
                    .filter(|name| !name.trim().is_empty())
            })
            .or_else(|| std::fs::read_to_string("/etc/hostname").ok());
        if let Some(hostname) = hostname.filter(|name| !name.trim().is_empty()) {
            attributes.push(opentelemetry::KeyValue::new(
                "host.name",
                hostname.trim().to_string(),
            ));
        }
        attributes
    });
    Resource::builder()
        .with_attributes(process_attributes.clone())
        .with_service_name(service_name.to_string())
        .with_schema_url(
            [opentelemetry::KeyValue::new(
                SERVICE_VERSION,
                service_version.to_string(),
            )],
            SCHEMA_URL,
        )
        .build()
}

/// The resource that is exported. Telemetry for QueryMT's own collector
/// (`otel.query.mt`) is scrubbed of anything that identifies the machine or the
/// user (`host.name`); a developer's own collector gets the full resource.
fn exported_resource(service_name: &str, service_version: &str, scrub: bool) -> Resource {
    let resource = resource(service_name, service_version);
    if scrub {
        scrub_resource(&resource)
    } else {
        resource
    }
}

// ─── Error type ────────────────────────────────────────────────────────────────

/// Errors that can occur during telemetry initialization.
#[derive(Debug)]
pub enum TelemetryInitError {
    /// Failed to install the `log` → `tracing` bridge (`LogTracer`).
    LogTracer,
    /// Failed to create the OTLP tracer provider (span exporter).
    TracerProvider(String),
    /// Failed to create the OTLP logger provider (log exporter).
    LoggerProvider(String),
    /// Failed to create the OTLP meter provider (metric exporter).
    MeterProvider(String),
    /// Failed to install the global tracing subscriber
    /// (typically because one was already installed).
    Subscriber,
}

impl fmt::Display for TelemetryInitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LogTracer => write!(f, "failed to install LogTracer"),
            Self::TracerProvider(ctx) => write!(f, "failed to init OTLP tracer provider: {ctx}"),
            Self::LoggerProvider(ctx) => write!(f, "failed to init OTLP logger provider: {ctx}"),
            Self::MeterProvider(ctx) => write!(f, "failed to init OTLP meter provider: {ctx}"),
            Self::Subscriber => write!(f, "failed to set global tracing subscriber"),
        }
    }
}

impl std::error::Error for TelemetryInitError {}

// ─── Config ────────────────────────────────────────────────────────────────────

/// Configuration for telemetry setup.
///
/// Use this together with [`try_setup_telemetry`] or [`try_setup_telemetry_with_layers`].
pub struct TelemetryConfig<'a> {
    /// Service name used in the OTLP resource (e.g. `"querymt-cli"`).
    pub service_name: &'a str,
    /// Service version used in the OTLP resource.
    pub service_version: &'a str,
    /// If `true`, the console `fmt` layer writes to stderr instead of stdout.
    pub use_stderr: bool,
    /// Whether to enable OTLP export. When `false`, only the console fmt layer
    /// is installed (plus any extra layers supplied by the caller).
    pub enable_otlp: bool,
    /// Override the OTLP endpoint for every signal. When `None` (or empty),
    /// each signal uses its own `OTEL_EXPORTER_OTLP_{TRACES,LOGS,METRICS}_ENDPOINT`,
    /// then `OTEL_EXPORTER_OTLP_ENDPOINT`, then [`DEFAULT_OTLP_ENDPOINT`].
    pub endpoint: Option<String>,
}

impl<'a> TelemetryConfig<'a> {
    /// Resolve the collector of each signal (see [`Routes::resolve`]). `var`
    /// reads one environment variable.
    fn resolve_routes(&self, var: impl Fn(&str) -> Option<String>) -> Routes {
        Routes::resolve(self.endpoint.as_deref(), var, DEFAULT_OTLP_ENDPOINT)
    }
}

// ─── Provider construction (fallible) ──────────────────────────────────────────

/// The exporters treat an empty endpoint as unset and pick one from the
/// environment themselves, past the scrub decision made for `endpoint`.
fn require_endpoint(endpoint: &str) -> Result<(), String> {
    if endpoint.trim().is_empty() {
        Err("empty OTLP endpoint".to_owned())
    } else {
        Ok(())
    }
}

/// Initialize an OTLP tracer provider. `endpoint` must not be empty (see
/// `querymt_telemetry_scrub::Routes::resolve`).
///
/// Returns an error instead of panicking when the exporter cannot be built.
pub fn init_tracer_provider(
    service_name: &str,
    service_version: &str,
    endpoint: &str,
) -> Result<SdkTracerProvider, TelemetryInitError> {
    use opentelemetry_otlp::WithTonicConfig;
    require_endpoint(endpoint).map_err(TelemetryInitError::TracerProvider)?;
    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_tonic()
        .with_endpoint(endpoint)
        .with_tls_config(tonic::transport::ClientTlsConfig::new().with_enabled_roots())
        .build()
        .map_err(|e| TelemetryInitError::TracerProvider(e.to_string()))?;

    // Only QueryMT's own collector gets scrubbed telemetry; see `querymt_telemetry_scrub`.
    let scrub = is_querymt_endpoint(endpoint);
    let builder = SdkTracerProvider::builder()
        .with_id_generator(RandomIdGenerator::default())
        .with_resource(exported_resource(service_name, service_version, scrub));
    Ok(if scrub {
        builder
            .with_batch_exporter(ScrubbingSpanExporter::new(exporter))
            .build()
    } else {
        builder.with_batch_exporter(exporter).build()
    })
}

/// Initialize an OTLP logger provider. `endpoint` must not be empty.
///
/// Returns an error instead of panicking when the exporter cannot be built.
pub fn init_logger_provider(
    service_name: &str,
    service_version: &str,
    endpoint: &str,
) -> Result<SdkLoggerProvider, TelemetryInitError> {
    use opentelemetry_otlp::WithTonicConfig;
    require_endpoint(endpoint).map_err(TelemetryInitError::LoggerProvider)?;
    let exporter = opentelemetry_otlp::LogExporter::builder()
        .with_tonic()
        .with_endpoint(endpoint)
        .with_tls_config(tonic::transport::ClientTlsConfig::new().with_enabled_roots())
        .build()
        .map_err(|e| TelemetryInitError::LoggerProvider(e.to_string()))?;

    Ok(build_logger_provider(
        service_name,
        service_version,
        exporter,
        is_querymt_endpoint(endpoint),
    ))
}

/// Initialize an OTLP meter provider. `endpoint` must not be empty.
///
/// Counters recorded through `opentelemetry::global::meter` (for example
/// `querymt.tool.args_repaired`) are exported by this provider.
pub fn init_meter_provider(
    service_name: &str,
    service_version: &str,
    endpoint: &str,
) -> Result<SdkMeterProvider, TelemetryInitError> {
    use opentelemetry_otlp::WithTonicConfig;
    require_endpoint(endpoint).map_err(TelemetryInitError::MeterProvider)?;
    let exporter = opentelemetry_otlp::MetricExporter::builder()
        .with_tonic()
        .with_endpoint(endpoint)
        .with_tls_config(tonic::transport::ClientTlsConfig::new().with_enabled_roots())
        .build()
        .map_err(|e| TelemetryInitError::MeterProvider(e.to_string()))?;

    Ok(SdkMeterProvider::builder()
        .with_resource(exported_resource(
            service_name,
            service_version,
            is_querymt_endpoint(endpoint),
        ))
        .with_periodic_exporter(exporter)
        .build())
}

#[derive(Debug)]
struct EventTimestampProcessor;

impl LogProcessor for EventTimestampProcessor {
    fn emit(&self, record: &mut SdkLogRecord, _scope: &InstrumentationScope) {
        // The SDK sets observed time before processors run. Use it only when
        // the source did not supply an event timestamp.
        if record.timestamp().is_none()
            && let Some(observed) = record.observed_timestamp()
        {
            record.set_timestamp(observed);
        }
    }

    fn force_flush(&self) -> OTelSdkResult {
        Ok(())
    }

    fn shutdown_with_timeout(&self, _timeout: Duration) -> OTelSdkResult {
        Ok(())
    }

    fn event_enabled(&self, _level: Severity, _target: &str, _name: Option<&str>) -> bool {
        // A transform alone must not enable logging without an exporting processor.
        false
    }
}

fn build_logger_provider(
    service_name: &str,
    service_version: &str,
    exporter: impl LogExporter + 'static,
    scrub: bool,
) -> SdkLoggerProvider {
    let builder = SdkLoggerProvider::builder()
        .with_resource(exported_resource(service_name, service_version, scrub))
        // Normalize before the batch processor clones the record into its queue.
        .with_log_processor(EventTimestampProcessor);
    let builder = if scrub {
        // After the timestamp fix, before the queue: the record that is queued
        // and exported has no message body and only allowlisted attributes.
        builder.with_log_processor(ScrubbingLogProcessor::new())
    } else {
        builder
    };
    builder.with_batch_exporter(exporter).build()
}

// ─── Boxed layer alias ─────────────────────────────────────────────────────────

/// A type-erased tracing layer suitable for dynamic subscriber composition.
///
/// Callers that need to inject custom layers (e.g. an FFI callback layer)
/// should box them with `.boxed()` and pass them via
/// [`try_setup_telemetry_with_layers`].
pub type BoxedLayer = Box<dyn Layer<Registry> + Send + Sync + 'static>;

// ─── Core setup (fallible, no extra layers) ────────────────────────────────────

/// Try to set up telemetry with the given configuration.
///
/// On success, returns `Ok(Some(endpoint))` when OTLP was enabled (the
/// collector, or `traces=… logs=… metrics=…` when the signals go to different
/// ones), or `Ok(None)` when OTLP was disabled but the console subscriber was
/// installed.
///
/// This is the fallible counterpart to [`setup_telemetry`].
pub fn try_setup_telemetry(
    config: TelemetryConfig<'_>,
) -> Result<Option<String>, TelemetryInitError> {
    try_setup_telemetry_with_layers(config, Vec::new())
}

// ─── Core setup (fallible, with extra layers) ──────────────────────────────────

/// Try to set up telemetry, attaching extra [`Layer`]s to the subscriber.
///
/// On success, returns `Ok(Some(endpoint))` when OTLP was enabled (see
/// [`try_setup_telemetry`]), or `Ok(None)` when OTLP was disabled but the
/// console subscriber was installed.
///
/// Extra layers are appended **after** the fmt and OTLP layers, so they
/// receive every event that passes the earlier filters.
///
/// # Example
///
/// ```ignore
/// use tracing_subscriber::prelude::*;
///
/// let my_layer = MyCallbackLayer.with_filter(EnvFilter::new("info")).boxed();
///
/// let config = querymt_utils::telemetry::TelemetryConfig { /* ... */ };
/// querymt_utils::telemetry::try_setup_telemetry_with_layers(config, vec![my_layer])?;
/// ```
pub fn try_setup_telemetry_with_layers(
    config: TelemetryConfig<'_>,
    extra_layers: Vec<BoxedLayer>,
) -> Result<Option<String>, TelemetryInitError> {
    // Bridge log → tracing so `log::info!` etc. also flow through.
    LogTracer::init().map_err(|_| TelemetryInitError::LogTracer)?;

    // Keep Linux backend decisions and temporary-storage warnings visible.
    let default_console_filter = if cfg!(target_os = "linux") {
        "error,querymt_utils::secret_store=info"
    } else {
        "error"
    };
    let console_filter = console_filter(
        std::env::var(EnvFilter::DEFAULT_ENV).ok().as_deref(),
        default_console_filter,
    );
    let writer: BoxMakeWriter = if config.use_stderr {
        BoxMakeWriter::new(std::io::stderr)
    } else {
        BoxMakeWriter::new(std::io::stdout)
    };

    let mut layers: Vec<BoxedLayer> = Vec::new();

    // Always add the console fmt layer.
    layers.push(
        ts_fmt::layer()
            .with_writer(writer)
            .with_target(true)
            .with_filter(console_filter)
            .boxed(),
    );

    if config.enable_otlp {
        // OTLP telemetry filter: default INFO, overridden by QMT_TELEMETRY_LEVEL.
        // Two separate instances because EnvFilter is not Clone.
        let telemetry_level =
            std::env::var("QMT_TELEMETRY_LEVEL").unwrap_or_else(|_| "info".into());
        let trace_filter = telemetry_trace_filter(&telemetry_level);
        let log_filter = EnvFilter::new(&telemetry_level);

        // Each exporter gets its signal's endpoint explicitly, so it sends to
        // the collector its scrub decision was made for.
        let routes = config.resolve_routes(|name| std::env::var(name).ok());
        // Metric labels cannot be rewritten at the exporter; call sites ask this flag.
        querymt_telemetry_scrub::set_active(routes.metrics.scrub);
        let (name, version) = (config.service_name, config.service_version);

        let tracer_provider = init_tracer_provider(name, version, &routes.traces.endpoint)?;
        let tracer = tracer_provider.tracer("qmt-tracer");

        let logger_provider = init_logger_provider(name, version, &routes.logs.endpoint)?;
        let otel_log_layer = OpenTelemetryTracingBridge::new(&logger_provider);

        let meter_provider = init_meter_provider(name, version, &routes.metrics.endpoint)?;
        opentelemetry::global::set_meter_provider(meter_provider.clone());

        layers.push(
            OpenTelemetryLayer::new(tracer)
                .with_filter(trace_filter)
                .boxed(),
        );
        layers.push(otel_log_layer.with_filter(log_filter).boxed());

        // Append caller-provided layers.
        layers.extend(extra_layers);

        let subscriber = Registry::default().with(layers);
        tracing::subscriber::set_global_default(subscriber)
            .map_err(|_| TelemetryInitError::Subscriber)?;

        // Store the providers so [`flush_telemetry`] can flush them on shutdown.
        // The providers are kept alive for the entire process lifetime.
        store_providers(tracer_provider, logger_provider, meter_provider);

        return Ok(Some(routes.to_string()));
    }

    // OTLP disabled — just console + any caller layers.
    layers.extend(extra_layers);

    let subscriber = Registry::default().with(layers);
    tracing::subscriber::set_global_default(subscriber)
        .map_err(|_| TelemetryInitError::Subscriber)?;

    Ok(None)
}

/// Whether a filter string has a directive for `name` (or a module under it).
fn names_target(level: &str, name: &str) -> bool {
    level.split(',').map(str::trim).any(|directive| {
        let target = directive
            .split(['=', '['])
            .next()
            .unwrap_or_default()
            .trim();
        target == name
            || target
                .strip_prefix(name)
                .is_some_and(|rest| rest.starts_with("::"))
    })
}

/// Targets of the Hugging Face download stack. At `info` they log every byte-range request of a
/// transfer, which buried the console of an agent that was downloading a model (and kept going
/// after the download was cancelled).
const DOWNLOAD_QUIET_TARGETS: [&str; 6] = [
    "xet_client",
    "xet_data",
    "xet_runtime",
    "xet_core_structures",
    "hf_xet",
    "hf_hub",
];

/// The console filter: `RUST_LOG` when it is set and valid, else `default`. The download stack
/// is limited to `warn` unless `RUST_LOG` names it.
fn console_filter(rust_log: Option<&str>, default: &str) -> EnvFilter {
    let Some(user) = rust_log.filter(|v| !v.trim().is_empty()) else {
        return EnvFilter::new(default);
    };
    let quiet: String = DOWNLOAD_QUIET_TARGETS
        .iter()
        .filter(|target| !names_target(user, target))
        .map(|target| format!("{target}=warn,"))
        .collect();
    EnvFilter::try_new(format!("{quiet}{user}"))
        .or_else(|_| EnvFilter::try_new(user))
        .unwrap_or_else(|_| EnvFilter::new(default))
}

fn telemetry_trace_filter(level: &str) -> EnvFilter {
    use tracing_subscriber::filter::LevelFilter;

    let names_target = |name: &str| names_target(level, name);
    let global_level = level
        .split(',')
        .filter_map(|directive| directive.trim().parse::<LevelFilter>().ok())
        .next_back();
    // Default suppression must not enable spans disabled by a stricter global level.
    if global_level.is_some_and(|level| level <= LevelFilter::WARN) {
        return EnvFilter::new(level);
    }
    // Targets whose spans are exported at `info` but describe machinery, not
    // work: iroh's transport and kameo's per-message actor dispatch (about 60%
    // of exported spans, most under a millisecond). A directive that names the
    // target, such as `kameo=info`, is applied as written.
    let mut directives = String::new();
    for target in DEFAULT_QUIET_TARGETS {
        if !names_target(target) {
            directives.push_str(target);
            directives.push_str("=warn,");
        }
    }
    EnvFilter::new(format!("{directives}{level}"))
}

/// Targets limited to `warn` in the trace filter unless the user names them.
const DEFAULT_QUIET_TARGETS: [&str; 2] = ["iroh", "kameo"];

// ─── Convenience wrapper (panics on failure) ───────────────────────────────────
// ─── Provider storage for shutdown flush ──────────────────────────────────────

/// Global storage for the OTLP providers so they can be flushed on shutdown.
static PROVIDERS: Mutex<Option<(SdkTracerProvider, SdkLoggerProvider, SdkMeterProvider)>> =
    Mutex::new(None);

fn store_providers(tracer: SdkTracerProvider, logger: SdkLoggerProvider, meter: SdkMeterProvider) {
    match PROVIDERS.lock() {
        Ok(mut guard) => *guard = Some((tracer, logger, meter)),
        Err(e) => {
            // Mutex poisoned — unlikely, but don't panic during init.
            log::warn!("Failed to store OTLP providers for later flush: {e}");
        }
    }
}

/// Flush pending OTLP spans and logs to the collector.
///
/// Call this during graceful shutdown (after all instrumented work is done)
/// to ensure the batch exporters have sent any buffered telemetry.
///
/// This is a best-effort operation: errors are logged but not propagated.
pub fn flush_telemetry() {
    let providers = PROVIDERS.lock().ok().and_then(|mut g| g.take());
    match providers {
        Some((tracer_provider, logger_provider, meter_provider)) => {
            log::info!("Flushing OTLP telemetry providers…");
            if let Err(e) = tracer_provider.force_flush() {
                log::warn!("OTLP tracer provider force_flush failed: {e}");
            }
            if let Err(e) = logger_provider.force_flush() {
                log::warn!("OTLP logger provider force_flush failed: {e}");
            }
            if let Err(e) = meter_provider.force_flush() {
                log::warn!("OTLP meter provider force_flush failed: {e}");
            }
            // shutdown() internally flushes then releases resources.
            if let Err(e) = tracer_provider.shutdown() {
                log::warn!("OTLP tracer provider shutdown failed: {e}");
            }
            if let Err(e) = logger_provider.shutdown() {
                eprintln!("OTLP logger provider shutdown failed: {e}");
            }
            if let Err(e) = meter_provider.shutdown() {
                log::warn!("OTLP meter provider shutdown failed: {e}");
            }
        }
        None => {
            // Either OTLP was never enabled or already flushed.
        }
    }
}

/// [`flush_telemetry`], but give up after `timeout`. Returns whether the flush
/// finished. The exporters block while they retry an unreachable collector
/// (OTLP is on by default), so a process that must exit promptly, such as an
/// agent whose client has gone, uses this. The flush keeps running on its own
/// thread; it does not hold up the process exit.
pub fn flush_telemetry_within(timeout: std::time::Duration) -> bool {
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("telemetry-flush".into())
        .spawn(move || {
            flush_telemetry();
            let _ = done_tx.send(());
        });
    if let Err(error) = spawned {
        // Flushing here instead would not be bounded by `timeout`.
        log::warn!("Could not start the telemetry flush thread ({error}); exiting without it");
        return false;
    }
    let finished = done_rx.recv_timeout(timeout).is_ok();
    if !finished {
        log::warn!(
            "Telemetry flush did not finish within {}s; exiting without it",
            timeout.as_secs_f32()
        );
    }
    finished
}

// ─── Convenience wrapper (panics on failure) ───────────────────────────────────

pub fn setup_telemetry(service_name: &str, service_version: &str, use_stderr: bool) {
    let config = TelemetryConfig {
        service_name,
        service_version,
        use_stderr,
        enable_otlp: std::env::var("QMT_NO_TELEMETRY").is_err(),
        endpoint: None,
    };

    try_setup_telemetry(config).expect("Failed to set up telemetry");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    use opentelemetry::Context;
    use opentelemetry::logs::{AnyValue, Logger, LoggerProvider};
    use opentelemetry::trace::{
        SpanContext, SpanId, TraceContextExt, TraceFlags, TraceId, TraceState,
    };
    use opentelemetry_sdk::logs::InMemoryLogExporter;

    #[test]
    fn trace_filter_preserves_strict_global_levels_and_explicit_directives() {
        // A stricter global level already limits both targets: applied as written.
        for level in [
            "off",
            "OFF",
            "off,my_adapter=debug",
            "error",
            "error,my_adapter=trace",
            "warn",
            "off,iroh=trace",
            "off,kameo=info",
        ] {
            assert_eq!(
                telemetry_trace_filter(level).to_string(),
                EnvFilter::new(level).to_string(),
                "{level}"
            );
        }
        // A named target is applied as written; the other still gets its default.
        for level in [
            "info,iroh=trace",
            "info,iroh::endpoint=debug",
            "info,iroh[transport]=trace",
        ] {
            assert_eq!(
                telemetry_trace_filter(level).to_string(),
                EnvFilter::new(format!("kameo=warn,{level}")).to_string(),
                "{level}"
            );
        }
        for level in ["info,kameo=info", "info,kameo::actor=debug"] {
            assert_eq!(
                telemetry_trace_filter(level).to_string(),
                EnvFilter::new(format!("iroh=warn,{level}")).to_string(),
                "{level}"
            );
        }
        assert_eq!(
            telemetry_trace_filter("info,iroh=trace,kameo=info").to_string(),
            EnvFilter::new("info,iroh=trace,kameo=info").to_string()
        );
        let subscriber =
            tracing_subscriber::registry().with(telemetry_trace_filter("off,my_adapter=debug"));
        tracing::subscriber::with_default(subscriber, || {
            assert!(!tracing::enabled!(target: "iroh::transport", tracing::Level::WARN));
            assert!(!tracing::enabled!(target: "other", tracing::Level::ERROR));
            assert!(tracing::enabled!(target: "my_adapter", tracing::Level::DEBUG));
        });
    }

    #[test]
    fn trace_filter_does_not_mistake_unrelated_iroh_text_for_a_target() {
        for level in [
            "info",
            "info,my_iroh_adapter=debug",
            "info,other=trace",
            "off,info",
        ] {
            let subscriber = tracing_subscriber::registry().with(telemetry_trace_filter(level));
            tracing::subscriber::with_default(subscriber, || {
                assert!(
                    !tracing::enabled!(target: "iroh::transport", tracing::Level::INFO),
                    "{level}"
                );
                assert!(
                    tracing::enabled!(target: "iroh::transport", tracing::Level::WARN),
                    "{level}"
                );
                assert!(
                    tracing::enabled!(target: "other", tracing::Level::INFO),
                    "{level}"
                );
            });
        }
        let level = "info,other[span{field=iroh}]=debug";
        assert_eq!(
            telemetry_trace_filter(level).to_string(),
            EnvFilter::new(format!("iroh=warn,kameo=warn,{level}")).to_string()
        );
    }

    #[test]
    fn default_level_exports_no_actor_dispatch_spans() {
        for level in ["info", "debug", "info,other=trace"] {
            let subscriber = tracing_subscriber::registry().with(telemetry_trace_filter(level));
            tracing::subscriber::with_default(subscriber, || {
                assert!(
                    !tracing::enabled!(target: "kameo::actor::kind", tracing::Level::INFO),
                    "{level}"
                );
                assert!(
                    !tracing::enabled!(target: "kameo", tracing::Level::INFO),
                    "{level}"
                );
                // Work spans of the agent are unaffected, and so is kameo's own
                // warning output.
                assert!(
                    tracing::enabled!(target: "querymt_agent_kernel", tracing::Level::INFO),
                    "{level}"
                );
                assert!(
                    tracing::enabled!(target: "kameo::actor::kind", tracing::Level::WARN),
                    "{level}"
                );
            });
        }
    }

    #[test]
    fn explicit_kameo_directive_exports_dispatch_spans() {
        for level in ["info,kameo=info", "info,kameo::actor=info"] {
            let subscriber = tracing_subscriber::registry().with(telemetry_trace_filter(level));
            tracing::subscriber::with_default(subscriber, || {
                assert!(
                    tracing::enabled!(target: "kameo::actor::kind", tracing::Level::INFO),
                    "{level}"
                );
            });
        }
    }

    #[test]
    fn console_limits_the_download_stack_to_warnings() {
        for rust_log in ["info", "debug", "info,other=trace"] {
            let subscriber =
                tracing_subscriber::registry().with(console_filter(Some(rust_log), "error"));
            tracing::subscriber::with_default(subscriber, || {
                assert!(
                    !tracing::enabled!(target: "xet_client::cas_client::retry_wrapper", tracing::Level::INFO),
                    "{rust_log}"
                );
                assert!(
                    tracing::enabled!(target: "xet_client::cas_client", tracing::Level::WARN),
                    "{rust_log}"
                );
                assert!(
                    tracing::enabled!(target: "querymt_agent_kernel", tracing::Level::INFO),
                    "{rust_log}"
                );
            });
        }
    }

    #[test]
    fn console_applies_a_directive_that_names_the_download_stack() {
        let subscriber = tracing_subscriber::registry()
            .with(console_filter(Some("info,xet_client=debug"), "error"));
        tracing::subscriber::with_default(subscriber, || {
            assert!(tracing::enabled!(target: "xet_client::common", tracing::Level::DEBUG));
            assert!(!tracing::enabled!(target: "hf_hub", tracing::Level::INFO));
        });
    }

    #[test]
    fn console_without_rust_log_uses_the_default() {
        for rust_log in [None, Some(""), Some("  ")] {
            let subscriber = tracing_subscriber::registry().with(console_filter(rust_log, "error"));
            tracing::subscriber::with_default(subscriber, || {
                assert!(!tracing::enabled!(target: "other", tracing::Level::WARN));
                assert!(tracing::enabled!(target: "other", tracing::Level::ERROR));
            });
        }
    }

    #[test]
    fn kameo_lookalike_targets_are_not_mistaken_for_kameo() {
        let level = "info,kameo_extras=debug";
        assert_eq!(
            telemetry_trace_filter(level).to_string(),
            EnvFilter::new(format!("iroh=warn,kameo=warn,{level}")).to_string()
        );
    }

    #[test]
    fn stricter_global_level_exports_no_info_spans_at_all() {
        let subscriber = tracing_subscriber::registry().with(telemetry_trace_filter("error"));
        tracing::subscriber::with_default(subscriber, || {
            assert!(!tracing::enabled!(target: "kameo::actor::kind", tracing::Level::INFO));
            assert!(!tracing::enabled!(target: "querymt_agent_kernel", tracing::Level::INFO));
        });
    }

    #[test]
    fn traces_and_logs_share_stable_process_identity() {
        let traces = resource("test", "1");
        let logs = resource("test", "1");
        let instance = |resource: &Resource| {
            resource
                .iter()
                .find(|(key, _)| key.as_str() == "service.instance.id")
                .map(|(_, value)| value.clone())
        };
        assert!(instance(&traces).is_some());
        assert_eq!(instance(&traces), instance(&logs));
        assert!(
            traces
                .iter()
                .any(|(key, value)| key.as_str() == "process.pid"
                    && value == &opentelemetry::Value::I64(i64::from(std::process::id())))
        );
    }

    fn log_record() -> SdkLogRecord {
        SdkLoggerProvider::builder()
            .build()
            .logger("timestamp-test")
            .create_log_record()
    }

    #[test]
    fn fills_missing_event_timestamp_without_changing_other_fields() {
        let observed = UNIX_EPOCH + Duration::from_secs(123);
        let mut record = log_record();
        record.set_observed_timestamp(observed);
        record.set_body("timestamp check".into());
        record.set_event_name("timestamp-test");
        record.set_target("querymt.timestamp_test");
        record.set_severity_number(Severity::Info);
        record.set_severity_text("INFO");
        record.add_attribute("user_id", 42_i64);
        record.set_trace_context(TraceId::from(1), SpanId::from(2), Some(TraceFlags::SAMPLED));
        let mut expected = record.clone();
        expected.set_timestamp(observed);

        EventTimestampProcessor.emit(
            &mut record,
            &InstrumentationScope::builder("timestamp-test").build(),
        );

        assert_eq!(record, expected);
    }

    #[test]
    fn preserves_explicit_event_timestamp() {
        let mut record = log_record();
        record.set_timestamp(UNIX_EPOCH + Duration::from_secs(123));
        record.set_observed_timestamp(UNIX_EPOCH + Duration::from_secs(456));
        let expected = record.clone();

        EventTimestampProcessor.emit(
            &mut record,
            &InstrumentationScope::builder("timestamp-test").build(),
        );

        assert_eq!(record, expected);
    }

    #[test]
    fn does_not_invent_timestamp_when_observed_time_is_missing() {
        let mut record = log_record();
        let expected = record.clone();

        EventTimestampProcessor.emit(
            &mut record,
            &InstrumentationScope::builder("timestamp-test").build(),
        );

        assert_eq!(record, expected);
    }

    #[test]
    fn timestamp_processor_alone_does_not_enable_events() {
        let provider = SdkLoggerProvider::builder()
            .with_log_processor(EventTimestampProcessor)
            .build();

        assert!(!provider.logger("timestamp-test").event_enabled(
            Severity::Info,
            "querymt.timestamp_test",
            Some("timestamp-test"),
        ));
        provider.force_flush().unwrap();
        provider.shutdown().unwrap();
    }

    #[test]
    fn normalizes_upstream_bridge_logs_with_simple_exporter() {
        let exporter = InMemoryLogExporter::default();
        let provider = SdkLoggerProvider::builder()
            .with_resource(resource("timestamp-test", "1"))
            .with_log_processor(EventTimestampProcessor)
            .with_simple_exporter(exporter.clone())
            .build();

        assert_bridge_pipeline(provider, exporter);
    }

    #[test]
    fn normalizes_upstream_bridge_logs_before_batch_export() {
        let exporter = InMemoryLogExporter::default();
        let provider = build_logger_provider("timestamp-test", "1", exporter.clone(), false);

        assert_bridge_pipeline(provider, exporter);
    }

    #[test]
    fn query_mt_logs_are_scrubbed_and_keep_their_timestamp() {
        let exporter = InMemoryLogExporter::default();
        let provider = build_logger_provider("scrub-test", "1", exporter.clone(), true);
        let layer = OpenTelemetryTracingBridge::new(&provider);
        let subscriber = Registry::default().with(layer);
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(
                session_id = "s-1",
                cwd = "/Users/alice/proj",
                "opened /Users/alice/proj"
            );
        });
        provider.force_flush().unwrap();
        let logs = exporter.get_emitted_logs().unwrap();
        assert_eq!(logs.len(), 1);
        let record = &logs[0].record;
        assert!(record.timestamp().is_some(), "timestamp survives scrubbing");
        assert!(record.body().is_none());
        assert!(!format!("{record:?}").contains("alice"));
        assert!(
            record
                .attributes_iter()
                .any(|(k, _)| k.as_str() == "session_id")
        );
        provider.shutdown().unwrap();
    }

    #[test]
    fn only_query_mt_export_drops_the_host_name() {
        let has_host = |scrub| {
            exported_resource("t", "1", scrub)
                .iter()
                .any(|(key, _)| key.as_str() == "host.name")
        };
        // `host.name` is only present when the machine reports one.
        assert!(!has_host(true));
        if has_host(false) {
            assert!(!has_host(true));
        }
    }

    #[test]
    fn an_empty_endpoint_does_not_skip_scrubbing() {
        let config = |endpoint: Option<&str>| TelemetryConfig {
            service_name: "t",
            service_version: "1",
            use_stderr: true,
            enable_otlp: true,
            endpoint: endpoint.map(str::to_owned),
        };
        // An empty general endpoint is unset: the exporter would read the
        // signal's own variable, so the route is that collector, scrubbed.
        let var = |name: &str| match name {
            "OTEL_EXPORTER_OTLP_ENDPOINT" => Some(String::new()),
            "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT" => Some("https://otel.query.mt".into()),
            "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT" => Some("http://localhost:4317".into()),
            _ => None,
        };
        for endpoint in [None, Some("")] {
            let routes = config(endpoint).resolve_routes(var);
            assert!(routes.traces.scrub, "{endpoint:?}");
            assert_eq!(routes.traces.endpoint, "https://otel.query.mt");
            assert!(!routes.logs.scrub);
            assert_eq!(routes.metrics.endpoint, DEFAULT_OTLP_ENDPOINT);
            assert!(routes.metrics.scrub);
        }
        // An explicit endpoint wins for every signal.
        let routes = config(Some("http://localhost:4317")).resolve_routes(var);
        assert!(routes.iter().all(|(_, route)| !route.scrub));
    }

    #[test]
    fn providers_refuse_an_empty_endpoint() {
        assert!(init_tracer_provider("t", "1", "").is_err());
        assert!(init_logger_provider("t", "1", " ").is_err());
        assert!(init_meter_provider("t", "1", "").is_err());
    }

    fn assert_bridge_pipeline(provider: SdkLoggerProvider, exporter: InMemoryLogExporter) {
        let trace_id = TraceId::from(1);
        let span_id = SpanId::from(2);
        let span_context = SpanContext::new(
            trace_id,
            span_id,
            TraceFlags::SAMPLED,
            true,
            TraceState::default(),
        );
        let context = Context::new().with_remote_span_context(span_context);
        let layer = OpenTelemetryTracingBridge::new(&provider)
            .with_filter(tracing_subscriber::filter::LevelFilter::INFO);
        let subscriber = Registry::default().with(layer);
        let before = SystemTime::now();
        tracing::subscriber::with_default(subscriber, || {
            let _guard = context.attach();
            tracing::info!(target: "querymt.timestamp_test", user_id = 42_i64, active = true, "timestamp pipeline");
        });
        let after = SystemTime::now();

        provider.force_flush().unwrap();
        let logs = exporter.get_emitted_logs().unwrap();
        assert_eq!(logs.len(), 1);
        let log = &logs[0];
        let timestamp = log.record.timestamp().expect("event timestamp must be set");
        assert!((before..=after).contains(&timestamp));
        assert_eq!(log.record.observed_timestamp(), Some(timestamp));
        assert_eq!(log.record.severity_number(), Some(Severity::Info));
        assert_eq!(log.record.severity_text(), Some("INFO"));
        assert_eq!(
            log.record.target().map(|target| target.as_ref()),
            Some("querymt.timestamp_test"),
        );
        assert!(log.record.event_name().is_some());
        assert_eq!(
            log.record.body(),
            Some(&AnyValue::String("timestamp pipeline".into())),
        );
        let attributes: Vec<_> = log.record.attributes_iter().cloned().collect();
        assert_eq!(
            attributes,
            vec![
                ("user_id".into(), AnyValue::Int(42)),
                ("active".into(), AnyValue::Boolean(true)),
            ],
        );
        let trace_context = log.record.trace_context().expect("trace context preserved");
        assert_eq!(trace_context.trace_id, trace_id);
        assert_eq!(trace_context.span_id, span_id);
        assert_eq!(trace_context.trace_flags, Some(TraceFlags::SAMPLED));
        assert_eq!(log.instrumentation.name(), "");
        assert_eq!(
            log.resource.get(&opentelemetry::Key::new("service.name")),
            Some("timestamp-test".into()),
        );
        assert_eq!(
            log.resource.get(&opentelemetry::Key::new(SERVICE_VERSION)),
            Some("1".into()),
        );
        provider.shutdown().unwrap();
    }
}
