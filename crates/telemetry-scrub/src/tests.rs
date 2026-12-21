use super::*;

use opentelemetry::trace::TracerProvider as _;
use opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge;
use opentelemetry_sdk::logs::InMemoryLogExporter;
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
use tracing_subscriber::prelude::*;

/// Values that must never appear in anything exported.
const PRIVATE: &[&str] = &[
    "alice",
    "secret-project",
    "private.gguf",
    "git-secret-cmd",
    "my-company-mcp",
    "do-not-leak",
    "alice-mbp",
];

/// The QueryMT tool names these tests expect to be kept. The registry is
/// process-wide and only grows, so registering in every test is harmless.
fn register_tools() {
    register_tool_names(["read_tool", "shell", "skill"]);
}

fn assert_clean(dump: &str) {
    for marker in PRIVATE {
        assert!(!dump.contains(marker), "`{marker}` leaked into: {dump}");
    }
}

#[test]
fn only_the_query_mt_collector_is_scrubbed() {
    for endpoint in [
        "https://otel.query.mt",
        "https://otel.query.mt/",
        "https://otel.query.mt:4317/v1/traces",
        "HTTPS://OTEL.QUERY.MT",
        "https://user:pw@otel.query.mt",
        "otel.query.mt",
        "https://query.mt",
        // Schemeless with `://` later on: the exporter adds a scheme in front
        // of all of it and connects to `otel.query.mt`.
        "otel.query.mt:4317/x://y",
        "otel.query.mt/?a=b://c",
        "otel.query.mt#frag://x",
    ] {
        assert!(is_querymt_endpoint(endpoint), "{endpoint}");
    }
    for endpoint in [
        "http://localhost:4317",
        "http://127.0.0.1:4317",
        "https://otel.example.com",
        "https://otel.query.mt.example.com",
        "https://notquery.mt",
        "http://localhost:4317/otel.query.mt",
        "https://example.com/?host=otel.query.mt",
        "localhost:4317/x://otel.query.mt",
    ] {
        assert!(!is_querymt_endpoint(endpoint), "{endpoint}");
    }
}

fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    move |name| {
        vars.iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_owned())
    }
}

const HOSTED: &str = "https://otel.query.mt";
const LOCAL: &str = "http://localhost:4317";

#[test]
fn routes_resolve_like_the_otlp_exporters() {
    let local = Route::to(LOCAL);
    let hosted = Route::to(HOSTED);
    assert!(hosted.scrub && !local.scrub);

    // Nothing set: the default for every signal.
    assert_eq!(Routes::resolve(None, env(&[]), HOSTED), Routes::all(HOSTED));

    // The general variable, then a signal's own variable for that signal.
    let vars = [
        (GENERAL_ENDPOINT_VAR, LOCAL),
        ("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT", HOSTED),
    ];
    let routes = Routes::resolve(None, env(&vars), HOSTED);
    assert_eq!(routes.traces, local);
    assert_eq!(routes.logs, local);
    assert_eq!(routes.metrics, hosted);

    // An explicit endpoint wins over every variable.
    assert_eq!(
        Routes::resolve(Some(LOCAL), env(&vars), HOSTED),
        Routes::all(LOCAL)
    );
}

#[test]
fn an_empty_endpoint_is_unset_so_a_hosted_signal_is_still_scrubbed() {
    // The exporters skip an empty endpoint and read the signal's variable:
    // the route must be that collector, scrubbed.
    let vars = [
        (GENERAL_ENDPOINT_VAR, ""),
        ("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", HOSTED),
        ("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT", "  "),
    ];
    for explicit in [None, Some(""), Some("  ")] {
        let routes = Routes::resolve(explicit, env(&vars), LOCAL);
        assert_eq!(routes.traces, Route::to(HOSTED), "{explicit:?}");
        assert_eq!(routes.logs, Route::to(LOCAL), "{explicit:?}");
        assert_eq!(routes.metrics, Route::to(LOCAL), "{explicit:?}");
        assert!(routes.iter().all(|(_, route)| !route.endpoint.is_empty()));
    }
}

#[test]
fn routes_describe_one_endpoint_or_each_signal() {
    assert_eq!(Routes::all(LOCAL).to_string(), LOCAL);
    let vars = [("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT", HOSTED)];
    assert_eq!(
        Routes::resolve(None, env(&vars), LOCAL).to_string(),
        format!("traces={LOCAL} logs={HOSTED} metrics={LOCAL}")
    );
}

#[test]
fn string_policy() {
    // Identifiers and vocabulary pass; free text and unknown keys do not.
    assert_eq!(
        scrub_str("session_id", "0191-abc_1"),
        Some("0191-abc_1".into())
    );
    assert_eq!(scrub_str("session.id", "/Users/alice"), None);
    assert_eq!(scrub_str("outcome", "injected"), Some("injected".into()));
    assert_eq!(scrub_str("outcome", "it failed badly"), None);
    assert_eq!(
        scrub_str("rpc.method", "session/prompt"),
        Some("session/prompt".into())
    );
    assert_eq!(scrub_str("reason", "/Users/alice/x"), None);
    assert_eq!(scrub_str("cwd", "/Users/alice"), None);
    assert_eq!(scrub_str("hostname", "alice-mbp"), None);
    assert_eq!(scrub_str("error", "disk full at /home/alice"), None);
    assert_eq!(scrub_str("rpc.error", "boom"), None);

    // Models: registry names stay, local files do not.
    assert_eq!(
        scrub_str("gen_ai.request.model", "gpt-5"),
        Some("gpt-5".into())
    );
    assert_eq!(
        scrub_str("gen_ai.request.model", "openai/gpt-5"),
        Some("openai/gpt-5".into())
    );
    for path in [
        "/models/private.gguf",
        "~/models/x",
        "C:\\models\\x",
        "hf:alice/repo:private.gguf",
        "file:///x",
    ] {
        assert_eq!(scrub_str("model", path), Some("local".into()), "{path}");
    }

    // Tools: registered names stay, everything else is `other`.
    register_tools();
    assert_eq!(
        scrub_str("tool_name", "read_tool"),
        Some("read_tool".into())
    );
    assert_eq!(
        scrub_str("gen_ai.tool.name", "my-company-mcp__query"),
        Some("other".into())
    );

    // Providers: an MCP login is reduced to its kind.
    assert_eq!(
        scrub_str("provider_id", "mcp:my-company-mcp"),
        Some("mcp".into())
    );
    assert_eq!(scrub_str("provider", "anthropic"), Some("anthropic".into()));

    // Source locations: relative stays, absolute shrinks to the file name.
    assert_eq!(
        scrub_str("code.file.path", "crates/agent/src/lib.rs"),
        Some("crates/agent/src/lib.rs".into())
    );
    assert_eq!(
        scrub_str("code.filepath", "/Users/alice/.cargo/registry/src/x/lib.rs"),
        Some("lib.rs".into())
    );
}

#[test]
fn tool_source_is_a_fixed_set_and_a_bare_source_is_dropped() {
    for kind in ["builtin", "mcp", "provider", "blocked"] {
        assert_eq!(scrub_str("tool_source", kind), Some(kind.into()));
    }
    assert_eq!(scrub_str("tool_source", "alice-mbp"), None);
    // `source` means different things at different call sites (the mesh logs a
    // peer's label under it), so it has no rule.
    assert_eq!(scrub_str("source", "builtin"), None);

    let mut attributes = vec![
        KeyValue::new("source", "alice-mbp"),
        KeyValue::new("tool_source", "mcp"),
    ];
    assert_eq!(scrub_attributes(&mut attributes), 1);
    assert_eq!(attributes, [KeyValue::new("tool_source", "mcp")]);
}

#[test]
fn only_registered_tool_names_are_kept() {
    assert!(!is_registered_tool("route_delegation_to_peer_test_only"));
    assert_eq!(
        scrub_str("tool", "route_delegation_to_peer_test_only"),
        Some("other".into())
    );
    register_tool_names(["route_delegation_to_peer_test_only"]);
    assert!(is_registered_tool("route_delegation_to_peer_test_only"));
    assert_eq!(
        scrub_str("tool", "route_delegation_to_peer_test_only"),
        Some("route_delegation_to_peer_test_only".into())
    );
}

#[test]
fn every_lost_value_is_counted_and_kept_values_are_not() {
    register_tools();
    let mut untouched = vec![
        KeyValue::new("mode", "build"),
        KeyValue::new("tool", "shell"),
        KeyValue::new("count", 3_i64),
    ];
    assert_eq!(scrub_attributes(&mut untouched), 0);
    assert_eq!(untouched.len(), 3);

    let mut changed = vec![
        // Replaced by `other`: one.
        KeyValue::new("tool", "my-company-mcp__query"),
        // One element of two dropped: one, and the array stays.
        KeyValue::new(
            "mode",
            Value::Array(Array::String(vec!["build".into(), "two words".into()])),
        ),
    ];
    assert_eq!(scrub_attributes(&mut changed), 2);
    assert_eq!(changed.len(), 2);

    // Nested log lists count each dropped element.
    let mut removed = 0;
    let list = AnyValue::ListAny(Box::new(vec![
        AnyValue::String("build".into()),
        AnyValue::ListAny(Box::new(vec![AnyValue::String("/Users/alice".into())])),
        AnyValue::Bytes(Box::new(vec![1])),
    ]));
    assert!(scrub_any("mode", &list, &mut removed).is_some());
    assert_eq!(removed, 2);
}

#[test]
fn span_names_are_rebuilt_from_safe_parts() {
    register_tools();
    assert_eq!(scrub_span_name("agent.tool.invoke"), "agent.tool.invoke");
    assert_eq!(scrub_span_name("invoke_agent"), "invoke_agent");
    assert_eq!(scrub_span_name("chat gpt-5"), "chat gpt-5");
    assert_eq!(scrub_span_name("chat /models/private.gguf"), "chat local");
    assert_eq!(
        scrub_span_name("execute_tool read_tool"),
        "execute_tool read_tool"
    );
    assert_eq!(
        scrub_span_name("execute_tool shell git-secret-cmd"),
        "execute_tool shell"
    );
    assert_eq!(
        scrub_span_name("execute_tool skill do-not-leak"),
        "execute_tool skill"
    );
    assert_eq!(
        scrub_span_name("execute_tool my-company-mcp__q"),
        "execute_tool other"
    );
    assert_eq!(scrub_span_name("reading /Users/alice/x"), "span");
    assert_eq!(
        scrub_event_name("gen_ai.request.attempt"),
        "gen_ai.request.attempt"
    );
    assert_eq!(scrub_event_name("failed to read /Users/alice"), "log");
    assert_eq!(scrub_event_name("event crates/x/src/lib.rs:12"), "log");
}

#[test]
fn resource_keeps_only_the_fields_querymt_sets() {
    let resource = Resource::builder_empty()
        .with_attributes([
            KeyValue::new("service.name", "qmtcode"),
            KeyValue::new("service.version", "0.4.1"),
            KeyValue::new("telemetry.sdk.name", "opentelemetry"),
            KeyValue::new("telemetry.sdk.language", "rust"),
            KeyValue::new("telemetry.sdk.version", "0.33.1"),
            // What `OTEL_RESOURCE_ATTRIBUTES` can add, in the same namespaces.
            KeyValue::new("service.namespace", "alice-mbp"),
            KeyValue::new("telemetry.sdk.deployment", "secret-project"),
            KeyValue::new("deployment.environment", "secret-project"),
        ])
        .build();
    let scrubbed = scrub_resource(&resource);
    let mut keys: Vec<String> = scrubbed
        .iter()
        .map(|(k, _)| k.as_str().to_owned())
        .collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "service.name",
            "service.version",
            "telemetry.sdk.language",
            "telemetry.sdk.name",
            "telemetry.sdk.version",
        ]
    );
    assert_clean(&format!("{scrubbed:?}"));

    // A known key with a value QueryMT never sets is dropped too.
    let overridden = Resource::builder_empty()
        .with_attributes([
            KeyValue::new("telemetry.sdk.name", "alice-mbp"),
            KeyValue::new("service.version", "secret-project"),
        ])
        .build();
    assert_eq!(scrub_resource(&overridden).len(), 0);
}

#[test]
fn resource_drops_the_host_name() {
    let resource = Resource::builder_empty()
        .with_attributes([
            KeyValue::new("host.name", "alice-mbp"),
            KeyValue::new("service.name", "qmtcode"),
            KeyValue::new("service.instance.id", "abc123"),
            KeyValue::new("process.pid", 42_i64),
            KeyValue::new("user.name", "alice"),
        ])
        .build();
    let scrubbed = scrub_resource(&resource);
    let keys: Vec<String> = scrubbed
        .iter()
        .map(|(k, _)| k.as_str().to_owned())
        .collect();
    assert!(keys.contains(&"service.name".to_owned()));
    assert!(keys.contains(&"service.instance.id".to_owned()));
    assert!(keys.contains(&"process.pid".to_owned()));
    assert!(!keys.contains(&"host.name".to_owned()));
    assert!(!keys.contains(&"user.name".to_owned()));
    assert_clean(&format!("{scrubbed:?}"));
}

#[test]
fn exported_spans_carry_no_private_text() {
    register_tools();
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(ScrubbingSpanExporter::new(exporter.clone()))
        .build();
    let subscriber = tracing_subscriber::registry()
        .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("test")));

    tracing::subscriber::with_default(subscriber, || {
        let prompt = tracing::info_span!(
            "agent.prompt.execute",
            session_id = "sess-1",
            cwd = "/Users/alice/secret-project",
            worktree = "/Users/alice/secret-project/.wt",
            hostname = "alice-mbp",
            mode = "build",
            message_count = 7_i64,
            cached = true,
            otel.status_code = "error",
            otel.status_description = "failed reading /Users/alice/secret-project",
        );
        let entered = prompt.enter();

        let chat = tracing::info_span!(
            "agent.transition.call_llm",
            otel.name = "chat /models/private.gguf",
            gen_ai.request.model = "/models/private.gguf",
            provider = "mcp:my-company-mcp",
        );
        drop(chat.enter());

        let tool = tracing::info_span!(
            "agent.tool.execute",
            otel.name = "execute_tool shell git-secret-cmd",
            tool_name = "my-company-mcp__query",
            process.executable.name = "git-secret-cmd",
            gen_ai.skill.name = "do-not-leak",
            gen_ai.tool.call.id = "call_1",
        );
        drop(tool.enter());

        tracing::info!(
            path = "/Users/alice/x",
            "reading /Users/alice/secret-project"
        );
        tracing::error!(error = "do-not-leak", "request failed for alice");
        drop(entered);

        // Untouched: no marker. Only the name rewritten: marked.
        drop(tracing::info_span!("agent.clean", session_id = "sess-1").entered());
        drop(tracing::info_span!("agent.renamed", otel.name = "reading /Users/alice").entered());
    });
    provider.force_flush().unwrap();

    let spans = exporter.get_finished_spans().unwrap();
    let marker = |name: &str| {
        let span = spans.iter().find(|s| s.name == name).unwrap();
        span.attributes
            .iter()
            .find(|kv| kv.key.as_str() == SCRUBBED_ATTRIBUTE)
            .map(|kv| kv.value.clone())
    };
    assert_eq!(marker("agent.clean"), None);
    assert_eq!(marker("span"), Some(Value::I64(1)));
    let spans: Vec<_> = spans
        .iter()
        .filter(|s| s.name != "agent.clean" && s.name != "span")
        .cloned()
        .collect();
    assert_eq!(spans.len(), 3);
    let dump = format!("{spans:?}");
    assert_clean(&dump);

    let names: Vec<&str> = spans.iter().map(|s| s.name.as_ref()).collect();
    assert!(names.contains(&"chat local"), "{names:?}");
    assert!(names.contains(&"execute_tool shell"), "{names:?}");
    assert!(names.contains(&"agent.prompt.execute"), "{names:?}");

    // What is useful survives.
    let prompt = spans
        .iter()
        .find(|s| s.name == "agent.prompt.execute")
        .unwrap();
    let get = |key: &str| prompt.attributes.iter().find(|kv| kv.key.as_str() == key);
    assert_eq!(
        get("session_id").unwrap().value,
        Value::String("sess-1".into())
    );
    assert_eq!(get("mode").unwrap().value, Value::String("build".into()));
    assert_eq!(get("message_count").unwrap().value, Value::I64(7));
    assert_eq!(get("cached").unwrap().value, Value::Bool(true));
    assert!(get("cwd").is_none());
    assert!(matches!(get(SCRUBBED_ATTRIBUTE).unwrap().value, Value::I64(n) if n >= 3));
    // The error is still an error; only its text is gone.
    assert!(matches!(&prompt.status, Status::Error { description } if description.is_empty()));
    // Event text is replaced.
    assert!(prompt.events.events.iter().all(|e| e.name == "log"));
}

#[test]
fn exported_logs_carry_no_private_text() {
    let exporter = InMemoryLogExporter::default();
    let provider = SdkLoggerProvider::builder()
        .with_log_processor(ScrubbingLogProcessor::new())
        .with_simple_exporter(exporter.clone())
        .build();
    let subscriber =
        tracing_subscriber::registry().with(OpenTelemetryTracingBridge::new(&provider));

    tracing::subscriber::with_default(subscriber, || {
        tracing::warn!(
            session_id = "sess-1",
            cwd = "/Users/alice/secret-project",
            count = 3_i64,
            "reading /Users/alice/secret-project as alice"
        );
    });
    provider.force_flush().unwrap();

    let logs = exporter.get_emitted_logs().unwrap();
    assert_eq!(logs.len(), 1);
    let record = &logs[0].record;
    assert_clean(&format!("{record:?}"));
    assert!(record.body().is_none());
    assert!(record.event_name().is_none());
    assert_eq!(record.severity_text(), Some("WARN"));
    assert!(record.timestamp().is_some() || record.observed_timestamp().is_some());
    let attrs: Vec<_> = record.attributes_iter().collect();
    let find = |key: &str| {
        attrs
            .iter()
            .find(|(k, _)| k.as_str() == key)
            .map(|(_, v)| v)
    };
    assert!(matches!(find("session_id"), Some(AnyValue::String(s)) if s.as_str() == "sess-1"));
    assert!(matches!(find("count"), Some(AnyValue::Int(3))));
    assert!(find("cwd").is_none());
    assert!(matches!(find(SCRUBBED_ATTRIBUTE), Some(AnyValue::Int(n)) if *n >= 2));
}
