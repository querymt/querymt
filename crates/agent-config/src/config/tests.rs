use super::*;
use querymt_agent_core::protocol::{McpServer, McpServerHttp};

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

#[tokio::test]
async fn system_cache_hints_survive_file_resolution_and_inline_config() {
    use querymt::chat::CacheHint;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("base.md"),
        "Stable {{ model }} instructions",
    )
    .unwrap();
    let agent = parse_agent(
        r#"system = [
        { file = "base.md", cache = { ephemeral = { ttl_seconds = 1800 } } },
        { text = "changing {{ provider }}", cache = { ephemeral = {} } },
        "legacy"
    ]"#,
    );
    let resolved = resolve_system_parts(&agent.system, dir.path(), "test", &[])
        .await
        .unwrap();
    assert_eq!(resolved[0].text(), "Stable {{ model }} instructions");
    assert_eq!(
        resolved[0].cache(),
        Some(&CacheHint::Ephemeral {
            ttl_seconds: Some(1800)
        })
    );
    assert_eq!(
        resolved[1].cache(),
        Some(&CacheHint::Ephemeral { ttl_seconds: None })
    );
    assert!(resolved[2].cache().is_none());
    let source = r#"[agent]
provider = "openai"
model = "gpt-5.6"
system = [{ text = "stable", cache = { ephemeral = { ttl_seconds = 1800 } } }]
"#;
    let config = load_config(ConfigSource::Toml(source.into()))
        .await
        .unwrap();
    let Config::Single(config) = config else {
        panic!("single config");
    };
    assert_eq!(
        config.agent.system[0].resolved().unwrap().cache(),
        resolved[0].cache()
    );
    // Invalid metadata must not fall through the untagged enum to an unhinted file.
    assert!(
        serde_json::from_value::<SystemPart>(
            serde_json::json!({"file": "base.md", "cache": {"unknown": {}}})
        )
        .is_err()
    );
}

#[tokio::test]
async fn plain_file_and_inline_sections_receive_runtime_cache_defaults() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("base.md"), "stable instructions").unwrap();
    let agent = parse_agent(
        r#"system = [{ file = "base.md" }, "Dynamic instructions after the stable prefix."]"#,
    );
    let resolved = resolve_system_parts(&agent.system, dir.path(), "test", &[])
        .await
        .unwrap();
    let mut config = serde_json::json!({"system": resolved, "api_mode": "responses"});
    // What `qmt-openai` declares for Responses on a model with breakpoints.
    let declaration = querymt::chat::PromptCacheCapabilities::BREAKPOINTS.with_max_ttl_secs(1800);
    querymt_agent_services::model_heuristics::apply_system_cache_defaults(
        &mut config,
        &declaration,
        0,
    );
    assert_eq!(config["system"][0]["text"], "stable instructions");
    assert_eq!(
        config["system"][0]["cache"],
        serde_json::json!({"ephemeral": {}})
    );
    assert_eq!(
        config["system"][1]["cache"],
        serde_json::json!({"ephemeral": {}})
    );
}

#[test]
fn test_interpolate_env_vars() {
    unsafe {
        std::env::set_var("TEST_VAR", "test_value");
        std::env::set_var("TEST_VAR2", "value2");
    }

    let input = "provider = \"${TEST_VAR}\"\nmodel = \"${TEST_VAR2:-default}\"";
    let result = interpolate_env_vars(input).unwrap();
    assert_eq!(result, "provider = \"test_value\"\nmodel = \"value2\"");

    let with_default = "model = \"${MISSING_VAR:-gpt-4}\"";
    let result = interpolate_env_vars(with_default).unwrap();
    assert_eq!(result, "model = \"gpt-4\"");

    let missing = "model = \"${MISSING_REQUIRED}\"";
    assert!(interpolate_env_vars(missing).is_err());
}

/// Helper to deserialize an AgentSettings from a TOML fragment
fn parse_agent(toml: &str) -> AgentSettings {
    let full = format!(
        "[agent]\nprovider = \"test\"\nmodel = \"test-model\"\n{}",
        toml
    );
    #[derive(Deserialize)]
    struct Wrapper {
        agent: AgentSettings,
    }
    toml::from_str::<Wrapper>(&full)
        .expect("Failed to parse TOML")
        .agent
}

#[test]
fn strict_tools_defaults_to_off_and_parses() {
    assert!(!parse_agent("tools = [\"shell\"]").strict_tools);
    assert!(parse_agent("strict_tools = true").strict_tools);
}

fn make_temp_prompt(contents: &str) -> (PathBuf, PathBuf) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("System time before epoch")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("querymt-prompt-{nanos}"));
    std::fs::create_dir_all(&dir).expect("Failed to create temp prompt dir");
    let file = PathBuf::from("prompt.md");
    std::fs::write(dir.join(&file), contents).expect("Failed to write temp prompt");
    (dir, file)
}

fn temp_config_path(filename: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("System time before epoch")
        .as_nanos();
    std::env::temp_dir().join(format!("querymt-config-{filename}-{nanos}.toml"))
}

#[test]
fn test_system_absent() {
    let agent = parse_agent("");
    assert!(agent.system.is_empty());
    assert_eq!(agent.permissions, PermissionsConfig::default());
}

#[test]
fn test_permissions_section_parses() {
    let agent = parse_agent(
        "[agent.permissions]\nask = [\"shell\"]\nalways_ask = [\"ibkr.place_order\"]\ntimeout_sec = 120",
    );
    assert_eq!(agent.permissions.ask, vec!["shell".parse().unwrap()]);
    assert_eq!(
        agent.permissions.always_ask,
        vec!["ibkr.place_order".parse().unwrap()]
    );
    assert_eq!(agent.permissions.timeout_sec.map(|s| s.get()), Some(120));
}

#[test]
fn test_removed_permission_keys_fail_naming_the_key() {
    for (key, line) in [
        ("assume_mutating", "assume_mutating = false"),
        ("mutating_tools", "mutating_tools = [\"edit\"]"),
        ("confirm_tools", "confirm_tools = [\"shell\"]"),
        ("confirm_timeout_sec", "confirm_timeout_sec = 30"),
    ] {
        let err =
            toml::from_str::<AgentSettings>(&format!("provider = \"p\"\nmodel = \"m\"\n{line}"))
                .unwrap_err()
                .to_string();
        assert!(
            err.contains("unknown field") && err.contains(key),
            "{key}: {err}"
        );
    }
}

#[test]
fn run_objective_defaults_to_false_and_is_configurable() {
    let omitted = parse_agent("");
    assert!(!omitted.execution.run_objective);
    assert!(!RuntimeExecutionPolicy::from(&omitted.execution).run_objective);

    let enabled = parse_agent("[agent.execution]\nrun_objective = true");
    assert!(enabled.execution.run_objective);
    assert!(RuntimeExecutionPolicy::from(&enabled.execution).run_objective);
}

#[test]
fn invalid_run_objective_setting_is_rejected_naming_the_key() {
    let err = toml::from_str::<AgentSettings>(
        "provider = \"p\"\nmodel = \"m\"\n[execution]\nrun_objective = \"auto\"",
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("run_objective"), "{err}");
}

#[test]
fn prompt_cache_settings_default_when_omitted() {
    let omitted = parse_agent("");
    assert_eq!(omitted.execution.prompt_cache.ttl_secs, 0);
    assert_eq!(
        RuntimeExecutionPolicy::from(&omitted.execution)
            .prompt_cache
            .ttl_secs,
        0
    );

    // An empty table and an explicit value both load.
    let empty = parse_agent("[agent.execution.prompt_cache]");
    assert_eq!(empty.execution.prompt_cache.ttl_secs, 0);
    let set = parse_agent("[agent.execution.prompt_cache]\nttl_secs = 3600");
    assert_eq!(
        RuntimeExecutionPolicy::from(&set.execution)
            .prompt_cache
            .ttl_secs,
        3600
    );
    let boundary = parse_agent("[agent.execution.prompt_cache]\nttl_secs = 86400");
    assert_eq!(boundary.execution.prompt_cache.ttl_secs, 86_400);
}

#[test]
fn out_of_range_prompt_cache_lifetime_is_rejected_naming_the_key() {
    for value in ["100000", "-1", "\"1h\"", "1.5"] {
        let err = toml::from_str::<AgentSettings>(&format!(
            "provider = \"p\"\nmodel = \"m\"\n[execution.prompt_cache]\nttl_secs = {value}"
        ))
        .unwrap_err()
        .to_string();
        assert!(err.contains("ttl_secs"), "{value}: {err}");
    }
}

#[test]
fn unknown_prompt_cache_key_is_rejected_naming_the_key() {
    let err = toml::from_str::<AgentSettings>(
        "provider = \"p\"\nmodel = \"m\"\n[execution.prompt_cache]\nkeep_alive = true",
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("keep_alive"), "{err}");
}

#[test]
fn prompt_cache_schema_bounds_the_lifetime() {
    let schema = serde_json::to_value(schemars::schema_for!(
        querymt_agent_core::config::execution::PromptCacheConfig
    ))
    .unwrap();
    let ttl = &schema["properties"]["ttl_secs"];
    assert_eq!(ttl["minimum"], 0, "{schema}");
    assert_eq!(ttl["maximum"], 86_400, "{schema}");
}

#[test]
fn transport_wait_defaults_when_omitted_and_is_configurable() {
    let omitted = parse_agent("");
    assert_eq!(omitted.execution.rate_limit.transport_wait_secs, 10);
    assert_eq!(
        RuntimeExecutionPolicy::from(&omitted.execution)
            .rate_limit
            .transport_wait_secs,
        10
    );

    let set = parse_agent("[agent.execution.rate_limit]\ntransport_wait_secs = 30");
    assert_eq!(set.execution.rate_limit.transport_wait_secs, 30);
    assert_eq!(
        RuntimeExecutionPolicy::from(&set.execution)
            .rate_limit
            .transport_wait_secs,
        30
    );
}

#[test]
fn out_of_range_transport_wait_is_rejected_naming_the_key() {
    for value in ["900", "301", "-1", "\"soon\""] {
        let err = toml::from_str::<AgentSettings>(&format!(
            "provider = \"p\"\nmodel = \"m\"\n[execution.rate_limit]\ntransport_wait_secs = {value}"
        ))
        .unwrap_err()
        .to_string();
        assert!(err.contains("transport_wait_secs"), "{value}: {err}");
    }
}

#[test]
fn test_system_single_string() {
    let agent = parse_agent("system = \"hello\"");
    assert_eq!(agent.system.len(), 1);
    assert!(matches!(&agent.system[0], SystemPart::Inline(s) if s == "hello"));
}

#[test]
fn test_system_array_of_strings() {
    let agent = parse_agent("system = [\"part1\", \"part2\"]");
    assert_eq!(agent.system.len(), 2);
    assert!(matches!(&agent.system[0], SystemPart::Inline(s) if s == "part1"));
    assert!(matches!(&agent.system[1], SystemPart::Inline(s) if s == "part2"));
}

#[test]
fn test_system_file_reference() {
    let agent = parse_agent("system = [{ file = \"prompts/coder.md\" }]");
    assert_eq!(agent.system.len(), 1);
    assert!(
        matches!(&agent.system[0], SystemPart::File { file } if file == Path::new("prompts/coder.md"))
    );
}

#[test]
fn test_system_mixed_inline_and_file() {
    let agent = parse_agent(
        r#"system = ["You are helpful.", { file = "prompts/rules.md" }, "Be concise."]"#,
    );
    assert_eq!(agent.system.len(), 3);
    assert!(matches!(&agent.system[0], SystemPart::Inline(s) if s == "You are helpful."));
    assert!(
        matches!(&agent.system[1], SystemPart::File { file } if file == Path::new("prompts/rules.md"))
    );
    assert!(matches!(&agent.system[2], SystemPart::Inline(s) if s == "Be concise."));
}

#[test]
fn test_system_multiple_file_references() {
    let agent =
        parse_agent(r#"system = [{ file = "prompts/base.md" }, { file = "prompts/extra.md" }]"#);
    assert_eq!(agent.system.len(), 2);
    assert!(
        matches!(&agent.system[0], SystemPart::File { file } if file == Path::new("prompts/base.md"))
    );
    assert!(
        matches!(&agent.system[1], SystemPart::File { file } if file == Path::new("prompts/extra.md"))
    );
}

#[tokio::test]
async fn test_resolve_system_parts_inline_only() {
    let parts = vec![
        SystemPart::Inline("hello".into()),
        SystemPart::Inline("world".into()),
    ];
    let resolved = resolve_system_parts(&parts, Path::new("."), "test", &[])
        .await
        .unwrap();
    assert_eq!(resolved, vec!["hello", "world"]);
}

#[tokio::test]
async fn test_resolve_system_parts_file_not_found() {
    let parts = vec![SystemPart::File {
        file: PathBuf::from("nonexistent_prompt.md"),
    }];
    let result = resolve_system_parts(&parts, Path::new("."), "test", &[]).await;
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("Failed to load test prompt")
    );
}

#[tokio::test]
async fn test_resolve_system_parts_file_env_vars() {
    unsafe {
        std::env::set_var("TEST_PROMPT_VAR", "resolved");
    }

    let (dir, file) = make_temp_prompt("Hello ${TEST_PROMPT_VAR}!");
    let parts = vec![SystemPart::File { file }];
    let resolved = resolve_system_parts(&parts, &dir, "test", &[])
        .await
        .unwrap();
    assert_eq!(resolved, vec!["Hello resolved!"]);
}

#[tokio::test]
async fn test_resolve_system_parts_file_env_default() {
    let (dir, file) = make_temp_prompt("Model ${MISSING_PROMPT_VAR:-gpt-4}");
    let parts = vec![SystemPart::File { file }];
    let resolved = resolve_system_parts(&parts, &dir, "test", &[])
        .await
        .unwrap();
    assert_eq!(resolved, vec!["Model gpt-4"]);
}

#[tokio::test]
async fn test_resolve_system_parts_file_env_missing() {
    let (dir, file) = make_temp_prompt("${MISSING_PROMPT_REQUIRED}");
    let parts = vec![SystemPart::File { file }];
    let result = resolve_system_parts(&parts, &dir, "test", &[]).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_load_config_inline_rejects_file_references() {
    let inline = r#"
[agent]
provider = "test"
model = "test-model"
tools = []
system = [{ file = "prompts/agent.md" }]
"#;

    let err = load_config(ConfigSource::Toml(inline.to_string()))
        .await
        .expect_err("inline TOML with file references should fail");
    let msg = err.to_string();
    assert!(msg.contains("inline TOML config"));
    assert!(msg.contains("agent.system"));
}

#[tokio::test]
async fn test_load_config_rejects_agent_db_field() {
    let inline = r#"
[agent]
db = "./old-agent.db"
provider = "test"
model = "test-model"
"#;

    let err = load_config(ConfigSource::Toml(inline.to_string()))
        .await
        .expect_err("agent db config field should be rejected");
    assert!(
        err.to_string()
            .contains("Failed to deserialize single agent config")
    );
}

#[tokio::test]
async fn test_load_config_rejects_quorum_db_field() {
    let inline = r#"
[quorum]
db = "./old-quorum.db"

[planner]
provider = "test"
model = "test-model"
system = "plan"
"#;

    let err = load_config(ConfigSource::Toml(inline.to_string()))
        .await
        .expect_err("quorum db config field should be rejected");
    assert!(
        err.to_string()
            .contains("Failed to deserialize quorum config")
    );
}

#[tokio::test]
async fn test_load_config_inline_accepts_inline_prompts() {
    let inline = r#"
[agent]
provider = "test"
model = "test-model"
tools = []
system = ["You are a test agent"]
"#;

    let cfg = load_config(ConfigSource::Toml(inline.to_string()))
        .await
        .expect("inline-only config should load");

    match cfg {
        Config::Single(single) => {
            assert!(matches!(
                &single.agent.system[0],
                SystemPart::Inline(s) if s == "You are a test agent"
            ));
        }
        Config::Multi(_) => panic!("expected single-agent config"),
    }
}

#[tokio::test]
async fn delegate_hooks_load() {
    let inline = r#"
[agent]
provider = "test"
model = "test-model"
tools = []

[[delegates]]
id = "coder"
provider = "test"
model = "test-model"

[[delegates.hooks.pre_tool_use]]
matcher = "^shell$"

[[delegates.hooks.pre_tool_use.hooks]]
type = "command"
command = "printf '{}'"
"#;

    let cfg = load_config(ConfigSource::Toml(inline.to_string()))
        .await
        .expect("a delegate with a valid hook should load");

    let Config::Single(single) = cfg else {
        panic!("expected single-agent config");
    };
    let groups = &single.delegates[0].hooks.pre_tool_use;
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].matcher.as_deref(), Some("^shell$"));
    assert_eq!(groups[0].hooks.len(), 1);
    assert!(
        single.agent.hooks.pre_tool_use.is_empty(),
        "a delegate's hooks are not the root's"
    );
}

#[tokio::test]
async fn invalid_delegate_hook_is_rejected() {
    let inline = r#"
[agent]
provider = "test"
model = "test-model"
tools = []

[[delegates]]
id = "coder"
provider = "test"
model = "test-model"

[[delegates.hooks.pre_tool_use]]
matcher = "("

[[delegates.hooks.pre_tool_use.hooks]]
type = "command"
command = "true"
"#;

    let err = load_config(ConfigSource::Toml(inline.to_string()))
        .await
        .expect_err("an invalid matcher regex must fail the load");
    let msg = err.to_string();
    assert!(msg.contains("coder"), "error names the delegate: {msg}");
    assert!(msg.contains('('), "error names the matcher: {msg}");
    assert!(msg.contains("matcher"), "error names the matcher: {msg}");
}

#[tokio::test]
async fn delegate_hooks_default_to_none() {
    let inline = r#"
[agent]
provider = "test"
model = "test-model"
tools = []

[[delegates]]
id = "explorer"
provider = "test"
model = "test-model"
"#;

    let cfg = load_config(ConfigSource::Toml(inline.to_string()))
        .await
        .expect("a delegate without hooks should load");

    let Config::Single(single) = cfg else {
        panic!("expected single-agent config");
    };
    assert!(!single.delegates[0].hooks.is_active());
    let spec = crate::config::MemberBuildSpec::from_delegate_config(
        single.delegates[0].clone(),
        &[],
        &std::collections::HashSet::new(),
    )
    .expect("lowered");
    assert!(!spec.hooks.is_active());
}

#[tokio::test]
async fn test_load_config_accepts_parallel_edit_guard_middleware() {
    // Mirrors the example in docs/docs/agent/configuration.md and middleware.md.
    let inline = r#"
[agent]
provider = "test"
model = "test-model"
tools = []
system = ["You are a test agent"]

[[middleware]]
type = "parallel_edit_guard"
mode = "deny"

[[middleware]]
type = "parallel_edit_guard"
enabled = false
"#;

    let cfg = load_config(ConfigSource::Toml(inline.to_string()))
        .await
        .expect("parallel_edit_guard config should load");

    match cfg {
        Config::Single(single) => {
            assert_eq!(single.middleware.len(), 2);
            assert!(
                single
                    .middleware
                    .iter()
                    .all(|m| m.middleware_type == "parallel_edit_guard")
            );
            assert_eq!(single.middleware[0].config["mode"], "deny");
            assert_eq!(single.middleware[1].config["enabled"], false);
        }
        Config::Multi(_) => panic!("expected single-agent config"),
    }
}

#[tokio::test]
async fn test_load_config_accepts_profile_metadata_for_single_and_quorum() {
    let single = r#"
[profile]
id = "friendly-single"
name = "Friendly Single"
tags = ["coding"]

[agent]
provider = "test"
model = "test-model"
tools = []
system = ["You are a test agent"]
"#;
    let cfg = load_config(ConfigSource::Toml(single.to_string()))
        .await
        .expect("single config with profile metadata should load");
    assert!(matches!(cfg, Config::Single(_)));

    let quorum = r#"
[profile]
id = "friendly-quorum"

[quorum]

[planner]
provider = "test"
model = "planner-model"
system = "plan"
"#;
    let cfg = load_config(ConfigSource::Toml(quorum.to_string()))
        .await
        .expect("quorum config with profile metadata should load");
    assert!(matches!(cfg, Config::Multi(_)));
}

#[tokio::test]
async fn test_load_config_rejects_unknown_agent_fields_with_profile_metadata() {
    let inline = r#"
[profile]
id = "friendly-single"

[agent]
provider = "test"
model = "test-model"
tools = []
system = ["You are a test agent"]
unknown = true
"#;

    let err = load_config(ConfigSource::Toml(inline.to_string()))
        .await
        .expect_err("unknown runtime fields should stay rejected");
    assert!(
        err.to_string()
            .contains("Failed to deserialize single agent config"),
        "message was: {err}"
    );
}

#[tokio::test]
async fn test_load_config_path_with_profile_metadata_resolves_file_references() {
    let (prompt_dir, prompt_file) = make_temp_prompt("Prompt from profile file");
    let prompt_path = prompt_dir.join(prompt_file);
    let config_path = temp_config_path("profile-single");
    let config = format!(
        "[profile]\nid = \"file-profile\"\n\n[agent]\nprovider = \"test\"\nmodel = \"test-model\"\ntools = []\nsystem = [{{ file = {} }}]\n",
        querymt_agent_services::test_helpers::toml_path_value(&prompt_path)
    );
    std::fs::write(&config_path, config).expect("failed to write temp config");

    let cfg = load_config(&config_path)
        .await
        .expect("file config with profile metadata should load");
    match cfg {
        Config::Single(single) => {
            assert!(matches!(
                &single.agent.system[0],
                SystemPart::Inline(s) if s == "Prompt from profile file"
            ));
        }
        Config::Multi(_) => panic!("expected single-agent config"),
    }

    let _ = std::fs::remove_file(&config_path);
}

#[tokio::test]
async fn test_load_config_path_resolves_file_references() {
    let (prompt_dir, prompt_file) = make_temp_prompt("Prompt from file");
    let prompt_path = prompt_dir.join(prompt_file);
    let config_path = temp_config_path("single");
    let config = format!(
        "[agent]\nprovider = \"test\"\nmodel = \"test-model\"\ntools = []\nsystem = [{{ file = {} }}]\n",
        querymt_agent_services::test_helpers::toml_path_value(&prompt_path)
    );
    std::fs::write(&config_path, config).expect("failed to write temp config");

    let cfg = load_config(&config_path)
        .await
        .expect("file config should load");
    match cfg {
        Config::Single(single) => {
            assert!(matches!(
                &single.agent.system[0],
                SystemPart::Inline(s) if s == "Prompt from file"
            ));
        }
        Config::Multi(_) => panic!("expected single-agent config"),
    }

    let _ = std::fs::remove_file(&config_path);
    let _ = std::fs::remove_file(&prompt_path);
    let _ = std::fs::remove_dir_all(&prompt_dir);
}

#[test]
fn test_interpolate_toml_value_strings() {
    unsafe {
        std::env::set_var("TOML_TEST_VAR", "interpolated");
    }

    let toml_str = r#"
            provider = "${TOML_TEST_VAR}"
            model = "gpt-4"
        "#;
    let mut value: toml::Value = toml::from_str(toml_str).unwrap();
    crate::config::loader::interpolate_toml_value(&mut value).unwrap();

    let table = value.as_table().unwrap();
    assert_eq!(
        table.get("provider").unwrap().as_str().unwrap(),
        "interpolated"
    );
    assert_eq!(table.get("model").unwrap().as_str().unwrap(), "gpt-4");
}

#[test]
fn test_interpolate_toml_value_arrays() {
    unsafe {
        std::env::set_var("TOML_ARRAY_VAR", "value1");
    }

    let toml_str = r#"
            tools = ["${TOML_ARRAY_VAR}", "tool2"]
        "#;
    let mut value: toml::Value = toml::from_str(toml_str).unwrap();
    crate::config::loader::interpolate_toml_value(&mut value).unwrap();

    let table = value.as_table().unwrap();
    let tools = table.get("tools").unwrap().as_array().unwrap();
    assert_eq!(tools[0].as_str().unwrap(), "value1");
    assert_eq!(tools[1].as_str().unwrap(), "tool2");
}

#[test]
fn test_interpolate_toml_value_nested_tables() {
    unsafe {
        std::env::set_var("TOML_NESTED_VAR", "nested_value");
    }

    let toml_str = r#"
            [agent]
            provider = "${TOML_NESTED_VAR}"
            model = "gpt-4"
        "#;
    let mut value: toml::Value = toml::from_str(toml_str).unwrap();
    crate::config::loader::interpolate_toml_value(&mut value).unwrap();

    let table = value.as_table().unwrap();
    let agent = table.get("agent").unwrap().as_table().unwrap();
    assert_eq!(
        agent.get("provider").unwrap().as_str().unwrap(),
        "nested_value"
    );
}

#[test]
fn test_interpolate_toml_value_with_default() {
    let toml_str = r#"
            provider = "${TOML_MISSING_VAR:-default_provider}"
        "#;
    let mut value: toml::Value = toml::from_str(toml_str).unwrap();
    crate::config::loader::interpolate_toml_value(&mut value).unwrap();

    let table = value.as_table().unwrap();
    assert_eq!(
        table.get("provider").unwrap().as_str().unwrap(),
        "default_provider"
    );
}

#[test]
fn test_comments_with_env_vars_full_line() {
    // Full-line comments with ${VAR} should not cause errors
    let toml_str = r#"
            # This is a comment with ${SOME_VAR} that should be ignored
            provider = "anthropic"
            # Another comment: ${ANOTHER_VAR}
            model = "claude-3-5-sonnet-20241022"
        "#;
    let mut value: toml::Value = toml::from_str(toml_str).unwrap();
    // Should not error even though SOME_VAR and ANOTHER_VAR are not set
    assert!(crate::config::loader::interpolate_toml_value(&mut value).is_ok());

    let table = value.as_table().unwrap();
    assert_eq!(
        table.get("provider").unwrap().as_str().unwrap(),
        "anthropic"
    );
    assert_eq!(
        table.get("model").unwrap().as_str().unwrap(),
        "claude-3-5-sonnet-20241022"
    );
}

#[test]
fn test_comments_with_env_vars_inline() {
    // Inline comments with ${VAR} should not cause errors
    let toml_str = r#"
            provider = "anthropic"  # Uses ${API_KEY} for auth
            model = "claude-3-5-sonnet-20241022"  # Or use ${MODEL_OVERRIDE}
        "#;
    let mut value: toml::Value = toml::from_str(toml_str).unwrap();
    // Should not error even though API_KEY and MODEL_OVERRIDE are not set
    assert!(crate::config::loader::interpolate_toml_value(&mut value).is_ok());

    let table = value.as_table().unwrap();
    assert_eq!(
        table.get("provider").unwrap().as_str().unwrap(),
        "anthropic"
    );
    assert_eq!(
        table.get("model").unwrap().as_str().unwrap(),
        "claude-3-5-sonnet-20241022"
    );
}

#[test]
fn test_strings_still_interpolate_with_comments_present() {
    unsafe {
        std::env::set_var("TEST_PROVIDER_VAR", "openai");
        std::env::set_var("TEST_MODEL_VAR", "gpt-4");
    }

    let toml_str = r#"
            # Comment with ${UNSET_VAR}
            provider = "${TEST_PROVIDER_VAR}"  # Another ${COMMENT_VAR}
            model = "${TEST_MODEL_VAR}"
        "#;
    let mut value: toml::Value = toml::from_str(toml_str).unwrap();
    crate::config::loader::interpolate_toml_value(&mut value).unwrap();

    let table = value.as_table().unwrap();
    assert_eq!(table.get("provider").unwrap().as_str().unwrap(), "openai");
    assert_eq!(table.get("model").unwrap().as_str().unwrap(), "gpt-4");
}

#[test]
fn test_mixed_comments_and_interpolation() {
    unsafe {
        std::env::set_var("REAL_VAR", "real_value");
    }

    let toml_str = r#"
            # Top comment ${FAKE_VAR}
            [agent]
            # Section comment ${ANOTHER_FAKE}
            provider = "${REAL_VAR}"  # inline ${INLINE_FAKE}
            model = "test"
            # tools = ["${COMMENTED_OUT_VAR}"]
        "#;
    let mut value: toml::Value = toml::from_str(toml_str).unwrap();
    assert!(crate::config::loader::interpolate_toml_value(&mut value).is_ok());

    let table = value.as_table().unwrap();
    let agent = table.get("agent").unwrap().as_table().unwrap();
    assert_eq!(
        agent.get("provider").unwrap().as_str().unwrap(),
        "real_value"
    );
    assert_eq!(agent.get("model").unwrap().as_str().unwrap(), "test");
}

#[test]
fn test_interpolate_missing_var_in_string_still_errors() {
    let toml_str = r#"
            provider = "${DEFINITELY_MISSING_VAR}"
        "#;
    let mut value: toml::Value = toml::from_str(toml_str).unwrap();
    let result = crate::config::loader::interpolate_toml_value(&mut value);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("DEFINITELY_MISSING_VAR")
    );
}

// ── MCP config tests ─────────────────────────────────────────────────────

#[test]
fn test_single_agent_config_parses_mcp_section() {
    let toml = r#"
[agent]
provider = "anthropic"
model = "claude-3-5-sonnet"
tools = ["context7.*"]

[[mcp]]
name = "context7"
transport = "http"
url = "https://mcp.context7.com/mcp"
"#;
    #[derive(serde::Deserialize)]
    struct Wrapper {
        #[expect(dead_code, reason = "unused in some build configs")]
        agent: AgentSettings,
        #[serde(default)]
        mcp: Vec<McpServerConfig>,
    }
    let parsed: Wrapper = toml::from_str(toml).expect("TOML should parse");
    assert_eq!(parsed.mcp.len(), 1);
    assert!(
        matches!(&parsed.mcp[0], McpServerConfig::Http { name, url, .. } if name == "context7" && url == "https://mcp.context7.com/mcp")
    );
}

#[test]
fn test_mcp_http_headers_parsed() {
    let toml = r#"
[agent]
provider = "anthropic"
model = "claude-3-5-sonnet"
tools = ["context7.*"]

[[mcp]]
name = "context7"
transport = "http"
url = "https://mcp.context7.com/mcp"
[mcp.headers]
CONTEXT7_API_KEY = "my-api-key"
"#;
    #[derive(serde::Deserialize)]
    struct Wrapper {
        #[expect(dead_code, reason = "unused in some build configs")]
        agent: AgentSettings,
        #[serde(default)]
        mcp: Vec<McpServerConfig>,
    }
    #[expect(clippy::allow_attributes, reason = "fires in some build configs only")]
    #[allow(dead_code, reason = "unused in some build configs")]
    let parsed: Wrapper = toml::from_str(toml).expect("TOML should parse");
    assert_eq!(parsed.mcp.len(), 1);
    if let McpServerConfig::Http { headers, .. } = &parsed.mcp[0] {
        assert_eq!(
            headers.get("CONTEXT7_API_KEY").map(String::as_str),
            Some("my-api-key")
        );
    } else {
        panic!("Expected Http server config");
    }
}

#[test]
fn test_mcp_env_var_interpolation_uses_braces_syntax() {
    unsafe {
        std::env::set_var("MCP_TEST_API_KEY", "secret-key-123");
    }
    // ${VAR} syntax should be interpolated
    let toml_with_braces = r#"provider = "${MCP_TEST_API_KEY}""#;
    let result = interpolate_env_vars(toml_with_braces).unwrap();
    assert_eq!(result, r#"provider = "secret-key-123""#);

    // $VAR syntax (no braces) should NOT be interpolated — literal string
    let toml_without_braces = r#"provider = "$MCP_TEST_API_KEY""#;
    let result = interpolate_env_vars(toml_without_braces).unwrap();
    assert_eq!(result, r#"provider = "$MCP_TEST_API_KEY""#);
}

// ── peer field validation ────────────────────────────────────────────────

#[tokio::test]
async fn test_peer_without_mesh_enabled_is_error() {
    // A delegate with `peer` set requires `[mesh] enabled = true`.
    let toml = r#"
[quorum]
cwd = "/tmp"

[planner]
provider = "openai"
model = "gpt-4"

[[delegates]]
id = "coder"
provider = "llama_cpp"
model = "qwen3"
peer = "gpu-node"
"#;
    // mesh.enabled defaults to false, so this must fail validation
    let result = load_config(ConfigSource::Toml(toml.to_string())).await;
    assert!(result.is_err(), "expected error but got Ok");
    let msg = result.unwrap_err().to_string();
    assert!(
        msg.contains("peer") && msg.contains("mesh"),
        "error must mention 'peer' and 'mesh', got: {}",
        msg
    );
}

#[tokio::test]
async fn test_peer_with_mesh_enabled_is_ok() {
    // A delegate with `peer` set is valid when `[mesh] enabled = true`.
    let toml = r#"
[quorum]
cwd = "/tmp"

[planner]
provider = "openai"
model = "gpt-4"

[mesh]
enabled = true

[[delegates]]
id = "coder"
provider = "llama_cpp"
model = "qwen3"
peer = "gpu-node"
"#;
    let result = load_config(ConfigSource::Toml(toml.to_string())).await;
    assert!(result.is_ok(), "expected Ok but got: {:?}", result.err());
}

// ── peer field on DelegateConfig ────────────────────────────────────────

fn parse_delegate(toml: &str) -> DelegateConfig {
    #[derive(Deserialize)]
    struct Wrapper {
        delegates: Vec<DelegateConfig>,
    }
    toml::from_str::<Wrapper>(toml)
        .expect("Failed to parse TOML")
        .delegates
        .into_iter()
        .next()
        .expect("No delegates in TOML")
}

#[test]
fn test_delegate_config_peer_field_parses() {
    let toml = r#"
[[delegates]]
id = "coder"
provider = "llama_cpp"
model = "qwen3"
peer = "gpu-node"
"#;
    let delegate = parse_delegate(toml);
    assert_eq!(delegate.peer, Some("gpu-node".to_string()));
}

#[test]
fn test_delegate_config_peer_field_absent_defaults_none() {
    let toml = r#"
[[delegates]]
id = "coder"
provider = "openai"
model = "gpt-4"
"#;
    let delegate = parse_delegate(toml);
    assert_eq!(delegate.peer, None);
}

#[test]
fn test_delegate_config_peer_field_does_not_break_existing_configs() {
    // Configs without `peer` must still deserialize correctly.
    let toml = r#"
[[delegates]]
id = "writer"
provider = "anthropic"
model = "claude-3-haiku"
description = "Writing specialist"
capabilities = ["writing"]
"#;
    let delegate = parse_delegate(toml);
    assert_eq!(delegate.id, "writer");
    assert_eq!(delegate.peer, None);
    assert_eq!(delegate.description, Some("Writing specialist".to_string()));
}

// ── template validation in config loading ────────────────────────────────

/// File containing `{{ unknown_var }}` should error at load time.
#[tokio::test]
async fn test_resolve_system_parts_validates_templates_unknown_var() {
    let (dir, file) = make_temp_prompt("Hello {{ unknown_var }}");
    let parts = vec![SystemPart::File { file }];
    let result = resolve_system_parts(&parts, &dir, "test", &[]).await;
    assert!(result.is_err(), "unknown template var should error");
    let msg = result.unwrap_err().to_string();
    assert!(
        msg.contains("unknown_var"),
        "error should name the unknown variable: {msg}"
    );
}

/// File with `{{ model }}` is a known var — should load without error and
/// the literal template string must be preserved (not resolved yet).
#[tokio::test]
async fn test_resolve_system_parts_valid_template_preserved() {
    let (dir, file) = make_temp_prompt("You are {{ model }}");
    let parts = vec![SystemPart::File { file }];
    let resolved = resolve_system_parts(&parts, &dir, "test", &[])
        .await
        .expect("valid template should load");
    // The string must still contain the template literal — NOT resolved.
    assert_eq!(resolved, vec!["You are {{ model }}"]);
}

/// Inline system string with `{{ bad_var }}` must error when loaded via
/// the `ConfigSource::Toml` path.
#[tokio::test]
async fn test_load_config_inline_template_validated() {
    let inline = r#"
[agent]
provider = "test"
model = "test-model"
tools = []
system = ["You are {{ bad_var }} helpful."]
"#;
    let result = load_config(ConfigSource::Toml(inline.to_string())).await;
    assert!(result.is_err(), "inline unknown template var should error");
    let msg = result.unwrap_err().to_string();
    assert!(
        msg.contains("bad_var"),
        "error should name the bad variable: {msg}"
    );
}

/// Inline `{{ model }}` is a known var and must load successfully.
#[tokio::test]
async fn test_load_config_inline_valid_template() {
    let inline = r#"
[agent]
provider = "test"
model = "test-model"
tools = []
system = ["You are powered by {{ provider }}/{{ model }}."]
"#;
    let cfg = load_config(ConfigSource::Toml(inline.to_string()))
        .await
        .expect("valid template vars should load");
    match cfg {
        Config::Single(single) => {
            let system_str = match &single.agent.system[0] {
                SystemPart::Inline(s) => s.as_str(),
                _ => panic!("expected inline"),
            };
            // Template must be preserved as a literal — not rendered yet.
            assert!(
                system_str.contains("{{ provider }}"),
                "template should be preserved: {system_str}"
            );
        }
        Config::Multi(_) => panic!("expected single-agent config"),
    }
}

#[tokio::test]
async fn dotagents_settings_default_disabled_for_single_and_quorum() {
    let single = load_config(ConfigSource::Toml(
        "[agent]\nprovider = \"test\"\nmodel = \"model\"\n".to_string(),
    ))
    .await
    .unwrap();
    let Config::Single(single) = single else {
        panic!("expected single config");
    };
    assert!(!single.dotagents.enabled);
    assert!(single.dotagents.global_enabled);
    assert!(single.dotagents.workspace_enabled);

    let quorum = load_config(ConfigSource::Toml(
        "[quorum]\n[planner]\nprovider = \"test\"\nmodel = \"model\"\n".to_string(),
    ))
    .await
    .unwrap();
    let Config::Multi(quorum) = quorum else {
        panic!("expected quorum config");
    };
    assert!(!quorum.dotagents.enabled);
}

#[tokio::test]
async fn dotagents_settings_parse_from_toml() {
    let toml = r#"
[agent]
provider = "test"
model = "model"

[dotagents]
enabled = true
workspace = "/workspace"
global_root = "/global"
workspace_root = "/workspace/.agents"
global_enabled = false
selected_model_preset = "fast"
trusted_roots = ["/shared"]
strictness = "strict"
"#;
    let config = load_config(ConfigSource::Toml(toml.to_string()))
        .await
        .unwrap();
    let Config::Single(config) = config else {
        panic!("expected single config");
    };
    assert!(config.dotagents.enabled);
    assert!(!config.dotagents.global_enabled);
    assert_eq!(
        config.dotagents.selected_model_preset.as_deref(),
        Some("fast")
    );
    assert_eq!(
        config.dotagents.strictness,
        super::DotagentsStrictness::Strict
    );
}

#[test]
fn dotagents_settings_are_present_in_generated_schemas() {
    let single = serde_json::to_value(schemars::schema_for!(SingleAgentConfig)).unwrap();
    let quorum = serde_json::to_value(schemars::schema_for!(QuorumConfig)).unwrap();
    assert!(single.pointer("/properties/dotagents").is_some());
    assert!(quorum.pointer("/properties/dotagents").is_some());
}

// ── Schema enrichment tests ──────────────────────────────────────────────

/// Verifies that the generated JSON Schema for `AgentSettings.tools` mentions
/// every built-in tool name in its description, so models generating configs
/// know exactly which values are valid.
#[test]
fn test_schema_tools_description_covers_all_builtins() {
    use crate::config::builtin_tool_names;

    let schema = schemars::schema_for!(SingleAgentConfig);
    let schema_json = serde_json::to_value(&schema).unwrap();

    // Navigate to agent.properties.tools.description
    let description = schema_json
        .pointer("/$defs/AgentSettings/properties/tools/description")
        .and_then(|v| v.as_str())
        .expect("AgentSettings.tools must have a description in the schema");

    let builtin_names: Vec<String> = builtin_tool_names();

    let mut missing = Vec::new();
    for name in &builtin_names {
        if !description.contains(name.as_str()) {
            missing.push(name.as_str());
        }
    }

    assert!(
        missing.is_empty(),
        "The following built-in tool names are missing from the \
             AgentSettings.tools schema description: {missing:?}\n\
             Update the doc comment on `AgentSettings.tools` in config.rs \
             to include all built-in tool names."
    );
}

/// Verifies that the `MiddlewareEntry.type` field has an enum constraint
/// listing all known middleware types.
#[test]
fn test_schema_middleware_type_has_enum() {
    let schema = schemars::schema_for!(SingleAgentConfig);
    let schema_json = serde_json::to_value(&schema).unwrap();

    let enum_values = schema_json
        .pointer("/$defs/MiddlewareEntry/properties/type/enum")
        .and_then(|v| v.as_array())
        .expect("MiddlewareEntry.type must have an enum in the schema");

    let type_names: Vec<&str> = enum_values.iter().filter_map(|v| v.as_str()).collect();

    for expected in &["limits", "context", "dedup_check", "agent_mode"] {
        assert!(
            type_names.contains(expected),
            "middleware type {expected:?} missing from schema enum: {type_names:?}"
        );
    }
}

/// Verifies that `SnapshotBackendConfig.backend` has enum values `"git"` and `"none"`.
#[test]
fn test_schema_snapshot_backend_has_enum() {
    let schema = schemars::schema_for!(SingleAgentConfig);
    let schema_json = serde_json::to_value(&schema).unwrap();

    let enum_values = schema_json
        .pointer("/$defs/SnapshotBackendConfig/properties/backend/enum")
        .and_then(|v| v.as_array())
        .expect("SnapshotBackendConfig.backend must have an enum in the schema");

    let values: Vec<&str> = enum_values.iter().filter_map(|v| v.as_str()).collect();

    assert!(
        values.contains(&"git"),
        "\"git\" missing from backend enum: {values:?}"
    );
    assert!(
        values.contains(&"none"),
        "\"none\" missing from backend enum: {values:?}"
    );
}

/// Verifies the top-level `SingleAgentConfig` schema has at least one example.
#[test]
fn test_schema_single_agent_config_has_example() {
    let schema = schemars::schema_for!(SingleAgentConfig);
    let schema_json = serde_json::to_value(&schema).unwrap();

    let examples = schema_json
        .get("examples")
        .and_then(|v| v.as_array())
        .expect("SingleAgentConfig schema must have examples");

    assert!(
        !examples.is_empty(),
        "SingleAgentConfig schema must have at least one example"
    );

    // The example must have an "agent" key with "provider" and "model"
    let first = &examples[0];
    assert!(
        first.get("agent").and_then(|a| a.get("provider")).is_some(),
        "First example must have agent.provider"
    );
    assert!(
        first.get("agent").and_then(|a| a.get("model")).is_some(),
        "First example must have agent.model"
    );
}

#[test]
fn test_hooks_config_unknown_event_rejected() {
    let err = toml::from_str::<SingleAgentConfig>(
        r#"
[agent]
provider = "anthropic"
model = "claude-sonnet-4-5-sonnet"

[agent.hooks]
enabled = true
UnknownEvent = []
"#,
    )
    .expect("config should deserialize with flattened hook extra");

    let validation = err.agent.hooks.validate();
    assert!(validation.is_err());
    let err = validation.unwrap_err();
    assert!(
        matches!(err, crate::config::HookConfigError::UnsupportedEvents(ref keys) if keys == "UnknownEvent"),
        "unexpected error: {err}"
    );
    assert!(err.to_string().contains("unsupported hook event"));
}

// ── Multi-transport mesh config TOML parsing ────────────────────────────

#[test]
fn test_old_mesh_config_parses_without_new_fields() {
    let toml = r#"
[agent]
provider = "anthropic"
model = "claude-3-5-sonnet"

[mesh]
enabled = true
transport = "lan"
discovery = "mdns"
"#;
    let config: SingleAgentConfig = toml::from_str(toml).expect("TOML should parse");
    assert!(config.mesh.enabled);
    assert_eq!(config.mesh.transport, MeshTransportConfig::Lan);
    assert!(config.mesh.iroh_gso);
    assert_eq!(config.mesh.discovery, MeshDiscoveryConfig::Mdns);
    assert!(config.mesh.lan.is_none());
    assert!(config.mesh.iroh.is_empty());
}

#[test]
fn test_new_mesh_config_with_lan_subtable() {
    let toml = r#"
[agent]
provider = "anthropic"
model = "claude-3-5-sonnet"

[mesh]
enabled = true

[mesh.lan]
enabled = true
listen = "/ip4/0.0.0.0/tcp/0"
discovery = "mdns"
"#;
    let config: SingleAgentConfig = toml::from_str(toml).expect("TOML should parse");
    assert!(config.mesh.enabled);
    let lan = config.mesh.lan.as_ref().expect("lan should be present");
    assert!(lan.enabled);
    assert_eq!(lan.listen.as_deref(), Some("/ip4/0.0.0.0/tcp/0"));
    assert_eq!(lan.discovery, MeshDiscoveryConfig::Mdns);
}

#[test]
fn test_new_mesh_config_with_iroh_array() {
    let toml = r#"
[agent]
provider = "anthropic"
model = "claude-3-5-sonnet"

[mesh]
enabled = true

[[mesh.iroh]]
enabled = true
name = "personal"
invite = "test-invite-token"
"#;
    let config: SingleAgentConfig = toml::from_str(toml).expect("TOML should parse");
    assert!(config.mesh.enabled);
    assert_eq!(config.mesh.iroh.len(), 1);
    assert!(config.mesh.iroh[0].enabled);
    assert_eq!(config.mesh.iroh[0].name.as_deref(), Some("personal"));
    assert_eq!(
        config.mesh.iroh[0].invite.as_deref(),
        Some("test-invite-token")
    );
}

#[test]
fn test_new_mesh_config_lan_plus_iroh() {
    let toml = r#"
[agent]
provider = "anthropic"
model = "claude-3-5-sonnet"

[mesh]
enabled = true

[mesh.lan]
enabled = true
discovery = "mdns"

[[mesh.iroh]]
enabled = true
name = "team-a"

[[mesh.iroh]]
enabled = true
name = "team-b"
"#;
    let config: SingleAgentConfig = toml::from_str(toml).expect("TOML should parse");
    assert!(config.mesh.enabled);
    assert!(config.mesh.lan.as_ref().unwrap().enabled);
    assert_eq!(config.mesh.iroh.len(), 2);
    assert_eq!(config.mesh.iroh[0].name.as_deref(), Some("team-a"));
    assert_eq!(config.mesh.iroh[1].name.as_deref(), Some("team-b"));
}

#[test]
fn test_mesh_iroh_dns_parses_and_round_trips() {
    assert!(MeshTomlConfig::default().iroh_dns.is_none());
    let config: MeshTomlConfig = toml::from_str(
        r#"
        enabled = true
        transport = "iroh"
        [iroh_dns]
        system_defaults = false
        fallback = "never"
        [[iroh_dns.nameservers]]
        addr = "127.0.0.1:5353"
        protocol = "https"
        tls_server_name = "dns.internal"
    "#,
    )
    .unwrap();
    let dns = config.iroh_dns.as_ref().unwrap();
    assert!(dns.validate().is_ok());
    assert_eq!(
        dns.nameservers[0].tls_server_name.as_deref(),
        Some("dns.internal")
    );
    let round_trip: MeshTomlConfig = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
    assert_eq!(round_trip.iroh_dns, config.iroh_dns);
    assert!(toml::from_str::<MeshTomlConfig>("[iroh_dns]\nfallback = 'typo'").is_err());
    assert!(toml::from_str::<MeshTomlConfig>("[iroh_dns]\nunknown = true").is_err());
}

#[test]
fn test_mesh_iroh_gso_parses_on_and_off() {
    assert!(MeshTomlConfig::default().iroh_gso);
    for enabled in [false, true] {
        let config: MeshTomlConfig = toml::from_str(&format!("iroh_gso = {enabled}")).unwrap();
        assert_eq!(config.iroh_gso, enabled);
        let round_trip: MeshTomlConfig =
            toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(round_trip.iroh_gso, enabled);
    }
}

#[test]
fn test_mesh_config_defaults_no_new_fields() {
    let toml = r#"
[agent]
provider = "anthropic"
model = "claude-3-5-sonnet"

[mesh]
enabled = false
"#;
    let config: SingleAgentConfig = toml::from_str(toml).expect("TOML should parse");
    assert!(!config.mesh.enabled);
    assert!(config.mesh.iroh_gso);
    assert!(config.mesh.lan.is_none());
    assert!(config.mesh.iroh.is_empty());
}

// ── [agent.workspace] / [quorum.workspace] / delegate isolation ──────────

#[test]
fn workspace_settings_default_to_disabled_and_absent_section_is_unchanged() {
    let single: SingleAgentConfig = toml::from_str(
        r#"
[agent]
provider = "p"
model = "m"
"#,
    )
    .unwrap();
    assert_eq!(single.agent.workspace, WorkspaceSettings::default());
    assert!(!single.agent.workspace.enabled);
    assert_eq!(
        single.agent.workspace.baseline,
        querymt_agent_services::worktree::BaselineMode::Commit
    );
}

#[test]
fn workspace_settings_round_trip_and_reject_unknown_keys() {
    let parsed: WorkspaceSettings = toml::from_str(
        "enabled = true\nstorage_root = \"/data/wt\"\nbaseline = \"current_working_tree\"\n",
    )
    .unwrap();
    assert!(parsed.enabled);
    assert_eq!(parsed.storage_root.as_deref(), Some(Path::new("/data/wt")));
    assert_eq!(
        parsed.baseline,
        querymt_agent_services::worktree::BaselineMode::CurrentWorkingTree
    );
    let back: WorkspaceSettings = toml::from_str(&toml::to_string(&parsed).unwrap()).unwrap();
    assert_eq!(back, parsed);

    let err = toml::from_str::<WorkspaceSettings>("enabled = true\nmode = \"always\"\n")
        .unwrap_err()
        .to_string();
    assert!(err.contains("unknown field"), "{err}");
}

#[test]
fn workspace_storage_root_resolves_against_config_dir() {
    let rel = WorkspaceSettings {
        storage_root: Some("wt".into()),
        ..WorkspaceSettings::enabled()
    }
    .anchored_at(Path::new("/etc/qmt"));
    assert_eq!(rel.storage_root.as_deref(), Some(Path::new("/etc/qmt/wt")));

    let abs = WorkspaceSettings {
        storage_root: Some("/abs/wt".into()),
        ..WorkspaceSettings::enabled()
    }
    .anchored_at(Path::new("/etc/qmt"));
    assert_eq!(abs.storage_root.as_deref(), Some(Path::new("/abs/wt")));

    // `~/` is left for tilde expansion, never anchored to the config dir.
    let tilde = WorkspaceSettings {
        storage_root: Some("~/wt".into()),
        ..WorkspaceSettings::enabled()
    }
    .anchored_at(Path::new("/etc/qmt"));
    assert_eq!(tilde.storage_root.as_deref(), Some(Path::new("~/wt")));
}

#[test]
fn workspace_schema_is_generated_for_both_config_roots() {
    for schema in [
        serde_json::to_value(schemars::schema_for!(SingleAgentConfig)).unwrap(),
        serde_json::to_value(schemars::schema_for!(QuorumConfig)).unwrap(),
    ] {
        let props = schema
            .pointer("/$defs/WorkspaceSettings/properties")
            .and_then(|v| v.as_object())
            .expect("WorkspaceSettings must be in the schema");
        for key in ["enabled", "storage_root", "baseline", "gc"] {
            assert!(props.contains_key(key), "missing {key}");
        }
        let gc = schema
            .pointer("/$defs/WorkspaceGcSettings/properties")
            .and_then(|v| v.as_object())
            .expect("WorkspaceGcSettings must be in the schema");
        for key in ["after_integration", "retain_refs_days"] {
            assert!(gc.contains_key(key), "missing gc.{key}");
        }
    }
}

/// `[agent.workspace.gc]` and `[quorum.workspace.gc]` through the real loader.
mod workspace_gc {
    use super::*;
    use querymt_agent_core::config::workspace::WorkspaceGcSettings;

    fn agent(gc: &str) -> String {
        format!("{AGENT_HEAD}\n[agent.workspace]\nenabled = true\n{gc}")
    }

    fn quorum(gc: &str) -> String {
        quorum_toml(&format!("[quorum.workspace]\nenabled = true\n{gc}"), "")
    }

    async fn agent_gc(gc: &str) -> Result<WorkspaceGcSettings> {
        load_single(agent(gc)).await.map(|c| c.agent.workspace.gc)
    }

    async fn quorum_gc(gc: &str) -> Result<WorkspaceGcSettings> {
        match load_config(ConfigSource::Toml(quorum(gc))).await? {
            Config::Multi(multi) => Ok(multi.quorum.workspace.gc),
            Config::Single(_) => panic!("expected a quorum config"),
        }
    }

    #[tokio::test]
    async fn defaults() {
        let expected = WorkspaceGcSettings {
            after_integration: false,
            retain_refs_days: 30,
        };
        assert_eq!(agent_gc("").await.unwrap(), expected);
        assert_eq!(quorum_gc("").await.unwrap(), expected);
        // An empty table keeps the defaults too.
        assert_eq!(agent_gc("[agent.workspace.gc]\n").await.unwrap(), expected);
        assert_eq!(WorkspaceGcSettings::default(), expected);
    }

    #[tokio::test]
    async fn out_of_range_retention_is_rejected() {
        for (table, gc) in [
            ("agent", "[agent.workspace.gc]\nretain_refs_days = 5000\n"),
            ("quorum", "[quorum.workspace.gc]\nretain_refs_days = 5000\n"),
        ] {
            let err = match table {
                "agent" => agent_gc(gc).await,
                _ => quorum_gc(gc).await,
            }
            .unwrap_err();
            let text = format!("{err:#}");
            assert!(
                text.contains("retain_refs_days") && text.contains("0..=3650"),
                "{table}: {text}"
            );
        }
        for bad in ["-1", "\"soon\"", "3651", "1.5"] {
            let err = agent_gc(&format!("[agent.workspace.gc]\nretain_refs_days = {bad}\n"))
                .await
                .unwrap_err();
            assert!(
                format!("{err:#}").contains("retain_refs_days"),
                "{bad}: {err:#}"
            );
        }
    }

    #[tokio::test]
    async fn gc_accepts_valid_values() {
        let gc = "after_integration = true\nretain_refs_days = 3650\n";
        let expected = WorkspaceGcSettings {
            after_integration: true,
            retain_refs_days: 3650,
        };
        assert_eq!(
            agent_gc(&format!("[agent.workspace.gc]\n{gc}"))
                .await
                .unwrap(),
            expected
        );
        assert_eq!(
            quorum_gc(&format!("[quorum.workspace.gc]\n{gc}"))
                .await
                .unwrap(),
            expected
        );
        let zero = agent_gc("[agent.workspace.gc]\nretain_refs_days = 0\n")
            .await
            .unwrap();
        assert_eq!(zero.retain_refs_days, 0);

        // Unknown keys and wrong types fail the load, naming the key.
        let unknown = agent_gc("[agent.workspace.gc]\nkeep_forever = true\n")
            .await
            .unwrap_err();
        assert!(
            format!("{unknown:#}").contains("keep_forever"),
            "{unknown:#}"
        );
        let wrong = agent_gc("[agent.workspace.gc]\nafter_integration = \"yes\"\n")
            .await
            .unwrap_err();
        assert!(
            format!("{wrong:#}").contains("after_integration"),
            "{wrong:#}"
        );
    }
}

fn quorum_toml(extra_quorum: &str, delegate_isolation: &str) -> String {
    format!(
        r#"
[quorum]
cwd = "."
{extra_quorum}

[planner]
provider = "p"
model = "m"

[[delegates]]
id = "coder"
provider = "p"
model = "m"
{delegate_isolation}
"#
    )
}

#[tokio::test]
async fn delegate_isolation_defaults_to_inherit_and_isolated_requires_the_service() {
    let ok = load_config(ConfigSource::Toml(quorum_toml("", "")))
        .await
        .unwrap();
    let Config::Multi(ok) = ok else {
        panic!("quorum")
    };
    assert_eq!(
        ok.delegates[0].isolation,
        querymt_agent_services::worktree::DelegationIsolation::Inherit
    );

    let err = load_config(ConfigSource::Toml(quorum_toml(
        "",
        "isolation = \"isolated\"",
    )))
    .await
    .unwrap_err();
    assert!(format!("{err:#}").contains("coder"), "{err:#}");

    let enabled = quorum_toml("workspace = { enabled = true }", "isolation = \"isolated\"");
    // `workspace` must be a table below [quorum]; the inline form above is valid TOML.
    load_config(ConfigSource::Toml(enabled)).await.unwrap();

    // `shared` never needs the service.
    load_config(ConfigSource::Toml(quorum_toml(
        "",
        "isolation = \"shared\"",
    )))
    .await
    .unwrap();
}

/// The shipped OAuth MCP example loads and declares an OAuth HTTP server that
/// passes the shared server validation.
#[tokio::test]
async fn oauth_mcp_example_loads_with_an_oauth_server() {
    let config = load_config(ConfigSource::Toml(
        include_str!("../../../agent/examples/confs/oauth_mcp.toml").into(),
    ))
    .await
    .unwrap();
    let Config::Single(config) = config else {
        panic!("single config");
    };
    let linear = config
        .mcp
        .iter()
        .find(|s| s.name() == "linear")
        .expect("example declares the linear server");
    assert!(matches!(
        linear,
        McpServerConfig::Http {
            auth: Some(McpAuth::OAuth { scopes, redirect_port: None, .. }),
            ..
        } if scopes == &["read".to_string()]
    ));
    crate::config::validate_mcp_server(linear).unwrap();
}

/// 21.12: the shipped example/embedded profiles only gain commented-out
/// workspace blocks, so they still parse with the service disabled and every
/// delegate on the default `inherit` isolation.
#[tokio::test]
async fn example_profiles_keep_workspace_disabled_and_delegates_inheriting() {
    let single = include_str!("../../../agent/examples/confs/single_coder.toml");
    // `coder_agent.toml` has been invalid TOML since before this change (a
    // commented-out `[delegates.parameters]` header leaves duplicate keys), so
    // it can only be checked textually.
    let coder_agent = include_str!("../../../agent/examples/confs/coder_agent.toml");
    assert!(
        coder_agent
            .lines()
            .filter(|l| l.contains("workspace") || l.contains("isolation"))
            .all(|l| l.trim_start().starts_with('#')),
        "workspace/isolation blocks in coder_agent.toml must stay commented out"
    );
    let quorums = [include_str!(
        "../../../agent/examples/confs/coder_delegate.toml"
    )];
    // File-relative prompt references need a real path; only the sections
    // under test matter, so parse them as raw TOML tables first.
    let mut table: toml::Value = toml::from_str(single).unwrap();
    assert!(
        table["agent"].get("workspace").is_none(),
        "block stays commented out"
    );
    table.as_table_mut().unwrap().remove("profile");
    let single: SingleAgentConfig = table.try_into().unwrap();
    assert_eq!(single.agent.workspace, WorkspaceSettings::default());

    // `coder_delegate.toml` is written in the `[agent]` form with `[[delegates]]`.
    for raw in quorums {
        let table: toml::Value = toml::from_str(raw).unwrap();
        assert!(
            table["agent"].get("workspace").is_none(),
            "block stays commented out"
        );
        let mut table = table;
        table.as_table_mut().unwrap().remove("profile");
        let config: SingleAgentConfig = table.try_into().unwrap();
        assert!(!config.agent.workspace.enabled);
        assert!(!config.delegates.is_empty());
        assert!(
            config
                .delegates
                .iter()
                .all(|d| d.isolation
                    == querymt_agent_services::worktree::DelegationIsolation::Inherit)
        );
    }
}

// ── MCP server settings (rmcp3 client features) ─────────────────────────

fn parse_mcp(toml: &str) -> Vec<McpServerConfig> {
    #[derive(serde::Deserialize)]
    struct Wrapper {
        mcp: Vec<McpServerConfig>,
    }
    toml::from_str::<Wrapper>(toml)
        .expect("TOML should parse")
        .mcp
}

#[test]
fn mcp_config_without_new_keys_uses_defaults() {
    let servers = parse_mcp(
        r#"
[[mcp]]
name = "fs"
transport = "stdio"
command = "npx"

[[mcp]]
name = "remote"
transport = "http"
url = "https://example.test/mcp"
headers = { Authorization = "Bearer x" }
"#,
    );
    for server in &servers {
        assert!(!server.tasks_enabled());
        assert!(server.cache_enabled());
    }
    let McpServerConfig::Http {
        auth, socket_path, ..
    } = &servers[1]
    else {
        panic!("expected http");
    };
    assert!(auth.is_none() && socket_path.is_none());
}

#[test]
fn mcp_config_parses_every_new_key() {
    let servers = parse_mcp(
        r#"
[[mcp]]
name = "fs"
transport = "stdio"
command = "npx"
tasks = true
cache = false

[[mcp]]
name = "linear"
transport = "http"
url = "https://mcp.linear.app/mcp"
tasks = true
cache = false
auth = { type = "oauth", client_id = "abc", scopes = ["read", "write"], redirect_port = 5000 }

[[mcp]]
name = "sock"
transport = "http"
url = "http://localhost/mcp"
socket_path = "/run/mcp.sock"
"#,
    );
    assert!(servers[0].tasks_enabled() && !servers[0].cache_enabled());
    let McpServerConfig::Http {
        auth:
            Some(McpAuth::OAuth {
                client_id,
                scopes,
                redirect_port,
                ..
            }),
        tasks,
        cache,
        ..
    } = &servers[1]
    else {
        panic!("expected oauth http");
    };
    assert_eq!(client_id.as_deref(), Some("abc"));
    assert_eq!(scopes, &["read", "write"]);
    assert_eq!(*redirect_port, Some(5000));
    assert!(*tasks && !*cache);
    let McpServerConfig::Http { socket_path, .. } = &servers[2] else {
        panic!("expected http");
    };
    assert_eq!(
        socket_path.as_deref(),
        Some(std::path::Path::new("/run/mcp.sock"))
    );
}

#[test]
fn mcp_acp_round_trip_defaults_has_no_meta() {
    for config in [
        McpServerConfig::stdio("a", "cmd").with_args(["x"]),
        McpServerConfig::http("b", "https://e.test/mcp"),
    ] {
        let acp = config.to_acp();
        let meta = match &acp {
            McpServer::Stdio(s) => s.meta.as_ref(),
            McpServer::Http(s) => s.meta.as_ref(),
            _ => unreachable!(),
        };
        assert!(meta.is_none(), "defaults must not emit _meta");
        let back = McpServerConfig::from_acp(&acp).unwrap();
        assert_eq!(back.name(), config.name());
        assert!(!back.tasks_enabled() && back.cache_enabled());
    }
}

#[test]
fn mcp_acp_round_trip_preserves_new_fields() {
    let stdio = McpServerConfig::stdio("a", "cmd")
        .with_tasks(true)
        .with_cache(false);
    let back = McpServerConfig::from_acp(&stdio.to_acp()).unwrap();
    assert!(back.tasks_enabled() && !back.cache_enabled());

    let http = McpServerConfig::http("b", "https://e.test/mcp")
        .with_tasks(true)
        .with_cache(false)
        .with_socket_path("/run/x.sock");
    let back = McpServerConfig::from_acp(&http.to_acp()).unwrap();
    let McpServerConfig::Http {
        socket_path,
        tasks,
        cache,
        ..
    } = back
    else {
        panic!("expected http");
    };
    assert_eq!(
        socket_path.as_deref(),
        Some(std::path::Path::new("/run/x.sock"))
    );
    assert!(tasks && !cache);

    let oauth = McpServerConfig::http("c", "https://e.test/mcp").with_auth(McpAuth::OAuth {
        client_id: None,
        scopes: vec!["s".into()],
        redirect_port: Some(1234),
        strict_scopes: false,
    });
    let McpServerConfig::Http { auth, .. } = McpServerConfig::from_acp(&oauth.to_acp()).unwrap()
    else {
        panic!("expected http");
    };
    assert_eq!(
        auth,
        Some(McpAuth::OAuth {
            client_id: None,
            scopes: vec!["s".into()],
            redirect_port: Some(1234),
            strict_scopes: false,
        })
    );
}

#[test]
fn mcp_from_acp_tolerates_partial_and_rejects_malformed_meta() {
    let mut server = McpServerHttp::new("p", "https://e.test/mcp");
    server.meta = serde_json::from_value(serde_json::json!({"querymt": {"tasks": true}})).ok();
    let cfg = McpServerConfig::from_acp(&McpServer::Http(server.clone())).unwrap();
    assert!(cfg.tasks_enabled() && cfg.cache_enabled());

    server.meta = serde_json::from_value(serde_json::json!({"querymt": {"tasks": "yes"}})).ok();
    let err = McpServerConfig::from_acp(&McpServer::Http(server)).unwrap_err();
    assert!(err.to_string().contains("`p`"));
}

#[tokio::test]
async fn load_config_rejects_socket_path_with_oauth_naming_server() {
    let inline = r#"
[agent]
provider = "test"
model = "m"
tools = []

[[mcp]]
name = "bad-sock"
transport = "http"
url = "http://localhost/mcp"
socket_path = "/run/mcp.sock"
auth = { type = "oauth" }
"#;
    let err = load_config(ConfigSource::Toml(inline.to_string()))
        .await
        .expect_err("socket_path + oauth must be rejected");
    assert!(format!("{err:#}").contains("bad-sock"), "{err:#}");
}

/// A compaction `provider` without a `model` is refused when the file loads,
/// naming where it is; with a model, or with only a model, it loads.
#[tokio::test]
async fn load_config_refuses_a_compaction_provider_without_a_model() {
    let single = |compaction: &str| {
        format!(
            "[agent]\nprovider = \"test\"\nmodel = \"m\"\ntools = []\n\n\
             [agent.execution.compaction]\n{compaction}\n"
        )
    };
    let err = load_config(ConfigSource::Toml(single("provider = \"other\"")))
        .await
        .expect_err("a provider needs a model");
    let text = format!("{err:#}");
    assert!(text.contains("agent.execution.compaction"), "{text}");
    assert!(text.contains("needs a compaction model"), "{text}");

    for ok in [
        "provider = \"other\"\nmodel = \"cheap\"",
        "model = \"cheap\"",
        "auto = true",
    ] {
        load_config(ConfigSource::Toml(single(ok)))
            .await
            .unwrap_or_else(|error| panic!("`{ok}` must load: {error:#}"));
    }

    let multi = "[agent]\nprovider = \"test\"\nmodel = \"m\"\ntools = []\n\n\
                 [[delegates]]\nid = \"d\"\nprovider = \"test\"\nmodel = \"m\"\n\
                 description = \"d\"\ntools = []\n\n\
                 [delegates.execution.compaction]\nprovider = \"other\"\n";
    let err = load_config(ConfigSource::Toml(multi.to_string()))
        .await
        .expect_err("a delegate's provider needs a model too");
    assert!(format!("{err:#}").contains("delegate 'd'"), "{err:#}");
}

/// The trading examples load from their real paths (prompt files resolve),
/// split read and order scopes between the two profiles, and the desk starts
/// disarmed in plan mode with its guard hooks wired.
#[tokio::test]
#[ignore = "trading example profiles are disabled in tests"]
async fn trading_examples_load_with_split_scopes_and_a_disarmed_desk() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../agent/examples/confs");
    let load = |name: &str| load_config(dir.join(name));
    let (Config::Single(analyst), Config::Single(desk)) = (
        load("trading_analyst.toml").await.unwrap(),
        load("trading_desk.toml").await.unwrap(),
    ) else {
        panic!("single configs");
    };

    let scopes = |config: &SingleAgentConfig| match &config.mcp[0] {
        McpServerConfig::Http {
            auth: Some(McpAuth::OAuth { scopes, .. }),
            ..
        } => scopes.clone(),
        other => panic!("expected an OAuth http server, got {other:?}"),
    };
    assert_eq!(scopes(&analyst), ["mcp.read"]);
    assert!(scopes(&desk).contains(&"mcp.orders.submit".to_string()));
    assert_ne!(analyst.mcp[0].name(), desk.mcp[0].name());

    // The analyst has no way to place orders or to edit code symbolically.
    let analyst_tools = &analyst.agent.tools;
    assert!(analyst_tools.contains(&"ibkr_read.*".parse().unwrap()));
    assert!(
        !analyst_tools
            .iter()
            .any(|t| t.server().is_some_and(|s| s.starts_with("ibkr_trade")))
    );
    assert!(!analyst_tools.contains(&"replace_symbol".parse().unwrap()));
    // The desk cannot reach around its guard.
    for forbidden in ["shell", "write_file", "edit", "browse", "web_fetch"] {
        assert!(
            !desk.agent.tools.contains(&forbidden.parse().unwrap()),
            "{forbidden}"
        );
    }

    assert_eq!(
        desk.agent.permissions.timeout_sec.map(|s| s.get()),
        Some(120)
    );
    assert_eq!(desk.agent.hooks.pre_tool_use.len(), 1);
    assert_eq!(desk.agent.hooks.pre_tool_use[0].matcher, None);
    assert_eq!(desk.agent.hooks.post_tool_use.len(), 1);
    assert!(desk.agent.hooks.base_dir.is_some());
    assert_eq!(
        desk.agent.mode,
        querymt_agent_core::agent_mode::AgentMode::Plan
    );
}

/// First fenced `toml` block that follows `marker` in a docs page.
fn doc_toml_after(docs: &str, marker: &str) -> String {
    let start = docs
        .find(marker)
        .unwrap_or_else(|| panic!("missing {marker}"));
    docs[start..]
        .split("```toml")
        .nth(1)
        .and_then(|rest| rest.split("```").next())
        .expect("toml block")
        .to_string()
}

/// The `mode` snippet in `agent_modes.md` and the review profile in
/// `configuration.md` must load.
#[tokio::test]
async fn documented_mode_snippets_load() {
    let modes = include_str!("../../../../docs/docs/agent/agent_modes.md");
    let toml = doc_toml_after(modes, "Set the initial mode with the typed `mode` key");
    match load_config(ConfigSource::Toml(toml)).await.expect("loads") {
        Config::Single(single) => {
            assert_eq!(
                single.agent.mode,
                querymt_agent_core::agent_mode::AgentMode::Plan
            )
        }
        _ => panic!("expected a single agent"),
    }

    let config = include_str!("../../../../docs/docs/agent/configuration.md");
    let start = config.find("mode = \"review\"").expect("review snippet");
    let block_start = config[..start].rfind("```toml").expect("fence") + "```toml".len();
    let block = config[block_start..].split("```").next().unwrap();
    match load_config(ConfigSource::Toml(block.to_string()))
        .await
        .expect("review profile loads")
    {
        Config::Single(single) => {
            assert_eq!(
                single.agent.mode,
                querymt_agent_core::agent_mode::AgentMode::Review
            )
        }
        _ => panic!("expected a single agent"),
    }
}

#[tokio::test]
async fn malformed_tool_selector_fails_loading_naming_the_field() {
    for (section, toml) in [
        (
            "tools",
            "[agent]\nprovider = \"t\"\nmodel = \"m\"\ntools = [\"github.\"]\n",
        ),
        (
            "tools",
            "[quorum]\n[planner]\nprovider=\"t\"\nmodel=\"m\"\ntools = [\"a.*.b\"]\n",
        ),
        (
            "tools",
            "[quorum]\n[planner]\nprovider=\"t\"\nmodel=\"m\"\n[[delegates]]\nid=\"d\"\nprovider=\"t\"\nmodel=\"m\"\ntools = [\"\"]\n",
        ),
    ] {
        let err = load_config(ConfigSource::Toml(toml.to_string()))
            .await
            .expect_err("malformed selector must fail");
        let text = format!("{err:#}");
        assert!(text.contains(section), "{text}");
    }
}

const MCP_IBKR: &str =
    "[[mcp]]\ntransport = \"stdio\"\nname = \"ibkr_trade\"\ncommand = \"true\"\n";

#[tokio::test]
async fn permissions_naming_an_unconfigured_server_fail_loading() {
    let toml = format!(
        "[agent]\nprovider = \"t\"\nmodel = \"m\"\n[agent.permissions]\nalways_ask = [\"ibkr-trade.place_order\"]\n{MCP_IBKR}"
    );
    let err = load_config(ConfigSource::Toml(toml)).await.unwrap_err();
    let text = format!("{err:#}");
    assert!(
        text.contains("ibkr-trade") && text.contains("not configured"),
        "{text}"
    );

    let ok = format!(
        "[agent]\nprovider = \"t\"\nmodel = \"m\"\n[agent.permissions]\nalways_ask = [\"ibkr_trade.place_order\"]\n{MCP_IBKR}"
    );
    load_config(ConfigSource::Toml(ok)).await.unwrap();
}

#[tokio::test]
async fn permissions_outside_a_tools_selection_fail_naming_tools() {
    let toml = "[agent]\nprovider = \"t\"\nmodel = \"m\"\ntools = [\"read_tool\"]\n[agent.permissions]\nask = [\"shell\"]\n";
    let err = load_config(ConfigSource::Toml(toml.into()))
        .await
        .unwrap_err();
    let text = format!("{err:#}");
    assert!(text.contains("shell") && text.contains("`tools`"), "{text}");
}

#[tokio::test]
async fn planner_and_delegate_permissions_are_validated_with_their_servers() {
    let planner = "[quorum]\n[planner]\nprovider=\"t\"\nmodel=\"m\"\n[planner.permissions]\nask = [\"nope.x\"]\n";
    let err = load_config(ConfigSource::Toml(planner.into()))
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("planner"));

    // A delegate-level server is visible to that delegate only.
    let delegate = |perm_server: &str| {
        format!(
            "[quorum]\n[planner]\nprovider=\"t\"\nmodel=\"m\"\n[[delegates]]\nid=\"d\"\nprovider=\"t\"\nmodel=\"m\"\n[delegates.permissions]\nask = [\"{perm_server}.x\"]\n[[delegates.mcp]]\ntransport = \"stdio\"\nname = \"own\"\ncommand = \"true\"\n"
        )
    };
    load_config(ConfigSource::Toml(delegate("own")))
        .await
        .unwrap();
    let err = load_config(ConfigSource::Toml(delegate("other")))
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("delegate 'd'"));
}

/// The approval example in `configuration.md` must load.
#[tokio::test]
async fn documented_approval_snippet_loads() {
    let docs = include_str!("../../../../docs/docs/agent/configuration.md");
    let table = doc_toml_after(docs, "### Tool approval");
    let toml = format!(
        "[agent]\nprovider = \"t\"\nmodel = \"m\"\n{table}\n[[mcp]]\ntransport = \"stdio\"\nname = \"ibkr\"\ncommand = \"true\"\n"
    );
    let Config::Single(single) = load_config(ConfigSource::Toml(toml)).await.expect("loads") else {
        panic!("expected a single agent");
    };
    assert_eq!(single.agent.permissions.ask, vec!["shell".parse().unwrap()]);
    assert_eq!(
        single.agent.permissions.timeout_sec.map(|s| s.get()),
        Some(120)
    );
}

// ── [agent.repository_knowledge] / [quorum.repository_knowledge] ─────────

#[test]
fn repository_knowledge_defaults_to_disabled_and_absent_section_is_unchanged() {
    let single: SingleAgentConfig = toml::from_str(
        r#"
[agent]
provider = "p"
model = "m"
"#,
    )
    .unwrap();
    let rk = &single.agent.repository_knowledge;
    assert_eq!(rk, &RepositoryKnowledgeSettings::default());
    assert!(!rk.enabled);
    assert!(rk.root.is_none());
    assert!(!rk.force_hash);
    assert!(!rk.allow_ignored);
    assert!(!rk.delivery.orientation);
    assert!(!rk.delivery.index_context);
    assert!(rk.if_enabled().is_none());

    let quorum: QuorumConfig =
        toml::from_str("[quorum]\n[planner]\nprovider = \"p\"\nmodel = \"m\"\n").unwrap();
    assert_eq!(
        quorum.quorum.repository_knowledge,
        RepositoryKnowledgeSettings::default()
    );
}

#[test]
fn repository_knowledge_settings_round_trip_and_reject_unknown_keys() {
    let parsed: RepositoryKnowledgeSettings = toml::from_str(
        r#"
enabled = true
root = "/repo"
max_files = 10
max_file_bytes = 1024
max_total_bytes = 4096
max_response_bytes = 2048
default_result_limit = 5
force_hash = true
allow_ignored = true

[delivery]
orientation = true
index_context = false
max_cards = 1
max_tokens = 100
max_bytes = 512
"#,
    )
    .unwrap();
    assert!(parsed.enabled && parsed.force_hash && parsed.allow_ignored);
    assert_eq!(parsed.root.as_deref(), Some(Path::new("/repo")));
    assert_eq!(parsed.max_files, 10);
    assert_eq!(parsed.max_file_bytes, 1024);
    assert_eq!(parsed.max_total_bytes, 4096);
    assert!(parsed.delivery.orientation && !parsed.delivery.index_context);
    let back: RepositoryKnowledgeSettings =
        toml::from_str(&toml::to_string(&parsed).unwrap()).unwrap();
    assert_eq!(back, parsed);

    for bad in [
        "enabled = true\nmode = \"always\"\n",
        "[delivery]\nauto = true\n",
    ] {
        let err = toml::from_str::<RepositoryKnowledgeSettings>(bad)
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown field"), "{err}");
    }
}

#[test]
fn repository_knowledge_limits_are_capped_at_implementation_maxima() {
    let s = RepositoryKnowledgeSettings {
        max_response_bytes: usize::MAX,
        default_result_limit: 10_000,
        delivery: RepositoryKnowledgeDeliverySettings {
            max_cards: 99,
            max_tokens: 1_000_000,
            max_bytes: usize::MAX,
            ..Default::default()
        },
        ..RepositoryKnowledgeSettings::enabled()
    };
    assert_eq!(s.effective_max_response_bytes(), 64 * 1024);
    assert_eq!(s.effective_default_result_limit(), 50);
    assert_eq!(s.delivery.effective_max_cards(), 4);
    assert_eq!(s.delivery.effective_max_tokens(), 2_000);
    assert_eq!(s.delivery.effective_max_bytes(), 16 * 1024);

    let zero = RepositoryKnowledgeSettings {
        default_result_limit: 0,
        max_response_bytes: 10,
        ..RepositoryKnowledgeSettings::enabled()
    };
    assert_eq!(zero.effective_default_result_limit(), 1);
    // Room for the truncation disclosure is always kept.
    assert_eq!(zero.effective_max_response_bytes(), 512);
}

#[test]
fn repository_knowledge_delivery_flags_never_enable_the_feature() {
    let s = RepositoryKnowledgeSettings {
        enabled: false,
        delivery: RepositoryKnowledgeDeliverySettings {
            orientation: true,
            index_context: true,
            ..Default::default()
        },
        ..Default::default()
    };
    assert!(!s.orientation_active());
    assert!(!s.index_context_active());

    let only_orientation = RepositoryKnowledgeSettings {
        delivery: RepositoryKnowledgeDeliverySettings {
            orientation: true,
            ..Default::default()
        },
        ..RepositoryKnowledgeSettings::enabled()
    };
    assert!(only_orientation.orientation_active());
    assert!(!only_orientation.index_context_active());
}

#[test]
fn repository_knowledge_root_resolves_against_config_dir() {
    let rel = RepositoryKnowledgeSettings {
        root: Some("repo".into()),
        ..RepositoryKnowledgeSettings::enabled()
    }
    .anchored_at(Path::new("/etc/qmt"));
    assert_eq!(rel.root.as_deref(), Some(Path::new("/etc/qmt/repo")));

    let abs = RepositoryKnowledgeSettings {
        root: Some("/abs/repo".into()),
        allowed_roots: vec!["work".into(), "/srv/repos".into()],
        ..RepositoryKnowledgeSettings::enabled()
    }
    .anchored_at(Path::new("/etc/qmt"));
    assert_eq!(abs.root.as_deref(), Some(Path::new("/abs/repo")));
    assert_eq!(
        abs.allowed_roots,
        vec![PathBuf::from("/etc/qmt/work"), PathBuf::from("/srv/repos")]
    );
}

#[test]
fn repository_knowledge_schema_is_generated_for_both_config_roots() {
    for schema in [
        serde_json::to_value(schemars::schema_for!(SingleAgentConfig)).unwrap(),
        serde_json::to_value(schemars::schema_for!(QuorumConfig)).unwrap(),
    ] {
        let props = schema
            .pointer("/$defs/RepositoryKnowledgeSettings/properties")
            .and_then(|v| v.as_object())
            .expect("RepositoryKnowledgeSettings must be in the schema");
        for key in ["enabled", "root", "max_files", "force_hash", "delivery"] {
            assert!(props.contains_key(key), "missing {key}");
        }
        let delivery = schema
            .pointer("/$defs/DelegateRepositoryKnowledge/properties/delivery")
            .expect("DelegateRepositoryKnowledge.delivery must be in the schema");
        let delivery_ref = delivery
            .pointer("/$ref")
            .and_then(|v| v.as_str())
            .map(|r| r.trim_start_matches("#/$defs/").to_string())
            .unwrap_or_else(|| panic!("delivery should reference its definition: {delivery}"));
        let override_props = schema
            .pointer(&format!("/$defs/{delivery_ref}/properties"))
            .and_then(|v| v.as_object())
            .expect("delivery override schema");
        for key in [
            "orientation",
            "index_context",
            "max_cards",
            "max_tokens",
            "max_bytes",
        ] {
            assert!(override_props.contains_key(key), "missing {key}");
        }
        assert!(
            schema
                .pointer("/$defs/DelegateConfig/properties/repository_knowledge")
                .is_some(),
            "DelegateConfig.repository_knowledge"
        );
    }
}

#[tokio::test]
async fn config_mcp_servers_include_quorum_delegate_servers() {
    let toml = r#"
[quorum]
cwd = "/tmp"

[[mcp]]
name = "shared"
transport = "stdio"
command = "true"

[planner]
provider = "openai"
model = "gpt-4"

[[delegates]]
id = "coder"
provider = "openai"
model = "gpt-4"

[[delegates.mcp]]
name = "private"
transport = "http"
url = "https://private.example/mcp"
auth = { type = "oauth", scopes = ["read"] }
"#;
    let config = load_config(ConfigSource::Toml(toml.to_string()))
        .await
        .unwrap();
    let names: Vec<_> = config.mcp_servers().map(|s| s.name()).collect();
    assert_eq!(names, ["shared", "private"]);
}

// ==================== Snapshot retention / removed keys ====================

fn parse_snapshot(body: &str) -> Result<SnapshotBackendConfig, toml::de::Error> {
    toml::from_str::<SnapshotBackendConfig>(body)
}

#[test]
fn removed_max_file_bytes_key_is_rejected() {
    // Single agent: [agent.execution.snapshot]
    let err = toml::from_str::<AgentSettings>(
        "provider = \"p\"\nmodel = \"m\"\n[execution.snapshot]\nbackend = \"git\"\nmax_file_bytes = 1024\n",
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("unknown field") && err.contains("max_file_bytes"),
        "{err}"
    );

    // Quorum delegate: execution.snapshot
    let err = toml::from_str::<crate::config::QuorumConfig>(
        "[quorum]\ncwd = \"/tmp\"\n[planner]\nprovider = \"p\"\nmodel = \"m\"\n\
         [[delegates]]\nid = \"d\"\nprovider = \"p\"\nmodel = \"m\"\n\
         [delegates.execution.snapshot]\nbackend = \"git\"\nmax_file_bytes = 1024\n",
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("unknown field") && err.contains("max_file_bytes"),
        "{err}"
    );
}

#[test]
fn retention_keys_default_to_unset() {
    let cfg = parse_snapshot("backend = \"git\"").unwrap();
    assert_eq!(cfg.max_snapshots, None);
    assert_eq!(cfg.max_age_days, None);
    assert_eq!(SnapshotBackendConfig::default().max_snapshots, None);
    assert_eq!(SnapshotBackendConfig::default().max_age_days, None);
}

#[test]
fn retention_values_are_accepted() {
    let cfg = parse_snapshot("backend = \"git\"\nmax_snapshots = 5\nmax_age_days = 2").unwrap();
    assert_eq!(cfg.max_snapshots.map(|n| n.get()), Some(5));
    assert_eq!(cfg.max_age_days.map(|n| n.get()), Some(2));
}

#[test]
fn zero_retention_values_are_rejected() {
    for key in ["max_snapshots", "max_age_days"] {
        let err = parse_snapshot(&format!("backend = \"git\"\n{key} = 0"))
            .unwrap_err()
            .to_string();
        assert!(err.contains(key), "{key}: {err}");
    }
    let err = parse_snapshot("max_snapshots = -1")
        .unwrap_err()
        .to_string();
    assert!(err.contains("max_snapshots"), "{err}");
}

#[test]
fn json_null_leaves_a_retention_key_unset() {
    let cfg: SnapshotBackendConfig =
        serde_json::from_str(r#"{"backend":"git","max_age_days":null,"max_snapshots":null}"#)
            .unwrap();
    assert_eq!(cfg.max_age_days, None);
    assert_eq!(cfg.max_snapshots, None);
}

#[test]
fn schema_retention_keys_have_minimum_one() {
    let schema = schemars::schema_for!(SingleAgentConfig);
    let json = serde_json::to_value(&schema).unwrap();
    for key in ["max_snapshots", "max_age_days"] {
        let minimum = json
            .pointer(&format!(
                "/$defs/SnapshotBackendConfig/properties/{key}/minimum"
            ))
            .and_then(|v| v.as_u64());
        assert_eq!(minimum, Some(1), "{key} schema: {json}");
    }
}

// ==================== Repository knowledge root anchoring ====================

#[tokio::test]
async fn repository_knowledge_root_is_anchored_to_config_file_directory() {
    let dir = tempfile::tempdir().unwrap();
    let single_path = dir.path().join("single.toml");
    std::fs::write(
        &single_path,
        "[agent]\nprovider = \"p\"\nmodel = \"m\"\n[agent.repository_knowledge]\nenabled = true\nroot = \"repo\"\n",
    )
    .unwrap();
    let Config::Single(single) = load_config(ConfigSource::Path(single_path)).await.unwrap() else {
        panic!("expected single config");
    };
    assert_eq!(
        single.agent.repository_knowledge.root.as_deref(),
        Some(dir.path().join("repo").as_path())
    );

    let quorum_path = dir.path().join("quorum.toml");
    std::fs::write(
        &quorum_path,
        "[quorum]\n[quorum.repository_knowledge]\nenabled = true\nroot = \"repo\"\n[planner]\nprovider = \"p\"\nmodel = \"m\"\n",
    )
    .unwrap();
    let Config::Multi(quorum) = load_config(ConfigSource::Path(quorum_path)).await.unwrap() else {
        panic!("expected quorum config");
    };
    assert_eq!(
        quorum.quorum.repository_knowledge.root.as_deref(),
        Some(dir.path().join("repo").as_path())
    );
}

#[test]
fn skills_config_without_mcp_key_enables_mcp_skills() {
    let parsed = parse_agent("[agent.skills]\nenabled = true\n");
    assert!(parsed.skills.mcp, "mcp must default to enabled");
    assert!(SkillsConfig::default().mcp);
}

#[test]
fn skills_config_accepts_mcp_false_and_rejects_non_bool() {
    let base = "[agent]\nprovider = \"test\"\nmodel = \"test-model\"\n[agent.skills]\n";
    #[derive(Deserialize)]
    struct Wrapper {
        agent: AgentSettings,
    }
    let off = toml::from_str::<Wrapper>(&format!("{base}mcp = false\n")).unwrap();
    assert!(!off.agent.skills.mcp);
    assert!(toml::from_str::<Wrapper>(&format!("{base}mcp = \"no\"\n")).is_err());
}

#[test]
fn skills_config_nested_depth_defaults_to_four() {
    let parsed = parse_agent("[agent.skills]\nenabled = true\n");
    assert_eq!(parsed.skills.nested_depth, 4);
    assert_eq!(SkillsConfig::default().nested_depth, 4);
}

#[test]
fn skills_config_accepts_nested_depth_in_range() {
    for depth in [1, 4, 16] {
        let parsed = parse_agent(&format!("[agent.skills]\nnested_depth = {depth}\n"));
        assert_eq!(parsed.skills.nested_depth, depth);
    }
}

#[test]
fn out_of_range_nested_depth_fails_configuration_loading() {
    let base = "[agent]\nprovider = \"test\"\nmodel = \"test-model\"\n[agent.skills]\n";
    #[derive(Deserialize)]
    struct Wrapper {
        #[expect(dead_code, reason = "unused in some build configs")]
        agent: AgentSettings,
    }
    for value in ["0", "17", "-1", "256", "\"deep\"", "2.5", "true"] {
        let error = toml::from_str::<Wrapper>(&format!("{base}nested_depth = {value}\n"))
            .err()
            .unwrap_or_else(|| panic!("nested_depth = {value} must be rejected"));
        assert!(
            error.to_string().contains("nested_depth"),
            "error for {value} must name the key: {error}"
        );
    }
}

#[test]
fn skills_config_schema_bounds_nested_depth() {
    let schema = serde_json::to_value(schemars::schema_for!(SkillsConfig)).unwrap();
    let depth = &schema["properties"]["nested_depth"];
    assert_eq!(depth["minimum"], 1, "{depth}");
    assert_eq!(depth["maximum"], 16, "{depth}");
}

#[test]
fn documented_skills_configuration_parses() {
    let doc = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/docs/agent/configuration.md"
    ))
    .expect("configuration.md");
    let start = doc.find("[agent.skills]").expect("skills example");
    let block = &doc[start..];
    let block = &block[..block.find("```").expect("end of block")];
    #[derive(Deserialize)]
    struct Wrapper {
        agent: AgentSettings,
    }
    let full = format!("[agent]\nprovider = \"test\"\nmodel = \"test-model\"\n{block}");
    // `[agent.skills]` is a sub-table of the `[agent]` header written above.
    let parsed = toml::from_str::<Wrapper>(&full).expect("documented TOML parses");
    let skills = parsed.agent.skills;
    assert!(skills.enabled && skills.mcp);
    assert_eq!(skills.nested_depth, 4);
    assert_eq!(
        skills.permissions.check_mcp("docs", "x"),
        crate::config::PermissionLevel::Allow
    );
    assert_eq!(
        skills.permissions.check("internal-a"),
        crate::config::PermissionLevel::Deny
    );
    assert_eq!(
        skills.permissions.check_mcp("ops", "runbook"),
        crate::config::PermissionLevel::Ask
    );
    assert!(!doc.contains("agent_id = \"querymt\""), "stale key removed");
}

/// The first TOML block under `## Remote Agents` in `docs/docs/agent/mesh.md`.
fn mesh_docs_remote_agents_block() -> String {
    let doc = include_str!("../../../../docs/docs/agent/mesh.md");
    let section = doc
        .split("\n## Remote Agents\n")
        .nth(1)
        .expect("mesh.md has a Remote Agents section");
    section
        .split("```toml\n")
        .nth(1)
        .and_then(|rest| rest.split("```").next())
        .expect("the section has a TOML example")
        .to_string()
}

#[tokio::test]
async fn mesh_docs_remote_agent_example_loads() {
    // The example is a fragment: it needs an agent and an enabled mesh around it.
    let toml = format!(
        "[agent]\nprovider = \"test\"\nmodel = \"test-model\"\n\n[mesh]\nenabled = true\n\n{}",
        mesh_docs_remote_agents_block()
    );
    let Config::Single(single) = load_config(ConfigSource::Toml(toml))
        .await
        .expect("the documented remote agent example should load")
    else {
        panic!("expected a single-agent config");
    };
    assert_eq!(single.mesh.peers.len(), 1);
    assert_eq!(single.mesh.peers[0].name, "gpu-server");
    assert_eq!(single.remote_agents.len(), 1);
    let agent = &single.remote_agents[0];
    assert_eq!(agent.id, "gpu-coder");
    assert_eq!(agent.peer, "gpu-server");
    assert_eq!(agent.capabilities, ["gpu", "fast-model"]);
}

// ── `[[delegates]]` and `[agent.delegation]` under `[agent]` ──────────────

const AGENT_HEAD: &str = "[agent]\nprovider = \"test\"\nmodel = \"test-model\"\n";

fn delegate_toml(id: &str, extra: &str) -> String {
    format!(
        "\n[[delegates]]\nid = \"{id}\"\nprovider = \"test\"\nmodel = \"test-model\"\n{extra}\n"
    )
}

async fn load_single(toml: String) -> Result<SingleAgentConfig> {
    match load_config(ConfigSource::Toml(toml)).await? {
        Config::Single(single) => Ok(*single),
        Config::Multi(_) => panic!("expected a single-agent config"),
    }
}

fn error_text(error: &anyhow::Error) -> String {
    format!("{error:#}")
}

#[tokio::test]
async fn agent_configuration_with_delegates_loads() {
    let toml = format!(
        "{AGENT_HEAD}{}{}",
        delegate_toml("coder", "capabilities = [\"coding\"]"),
        delegate_toml("reviewer", "description = \"Reviews\"")
    );
    let single = load_single(toml).await.expect("loads");
    let ids: Vec<_> = single.delegates.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids, ["coder", "reviewer"]);
    assert_eq!(single.delegates[0].capabilities, ["coding"]);
    assert_eq!(single.delegates[1].description.as_deref(), Some("Reviews"));
    // The delegates' MCP servers are reported with the configuration's.
    assert_eq!(Config::Single(Box::new(single)).mcp_servers().count(), 0);

    let none = load_single(AGENT_HEAD.to_string()).await.unwrap();
    assert!(none.delegates.is_empty());
}

#[tokio::test]
async fn unknown_delegate_key_is_rejected() {
    let toml = format!("{AGENT_HEAD}{}", delegate_toml("coder", "colour = \"red\""));
    let error = error_text(&load_single(toml).await.unwrap_err());
    assert!(error.contains("colour"), "{error}");
}

#[tokio::test]
async fn duplicate_delegate_id_is_rejected() {
    let toml = format!(
        "{AGENT_HEAD}{}{}",
        delegate_toml("coder", ""),
        delegate_toml("coder", "")
    );
    let error = error_text(&load_single(toml).await.unwrap_err());
    assert!(error.contains("coder"), "{error}");
}

#[tokio::test]
async fn isolated_delegate_without_the_workspace_service_is_rejected() {
    let isolated = delegate_toml("worker", "isolation = \"isolated\"");
    let error = error_text(
        &load_single(format!("{AGENT_HEAD}{isolated}"))
            .await
            .unwrap_err(),
    );
    assert!(
        error.contains("worker") && error.contains("[agent.workspace]"),
        "{error}"
    );

    let enabled = format!("{AGENT_HEAD}\n[agent.workspace]\nenabled = true\n{isolated}");
    load_single(enabled).await.expect("workspace enabled loads");
}

#[tokio::test]
async fn delegation_settings_default_when_omitted() {
    let single = load_single(AGENT_HEAD.to_string()).await.unwrap();
    let settings = &single.agent.delegation;
    assert_eq!(settings.wait_policy, DelegationWaitPolicy::Any);
    assert_eq!(settings.wait_timeout_secs, 600);
    assert_eq!(settings.cancel_grace_secs, 5);
    assert_eq!(settings.max_parallel.get(), 5);
    assert!(!settings.verification);
    assert!(settings.summary.is_none());
}

#[tokio::test]
async fn delegation_settings_accept_valid_values() {
    let toml = format!(
        "{AGENT_HEAD}\n[agent.delegation]\nwait_policy = \"all\"\nwait_timeout_secs = 0\n\
         cancel_grace_secs = 10\nmax_parallel = 2\nverification = true\n\n\
         [agent.delegation.summary]\nprovider = \"test\"\nmodel = \"summary-model\"\n"
    );
    let single = load_single(toml).await.expect("loads");
    let settings = &single.agent.delegation;
    assert_eq!(settings.wait_policy, DelegationWaitPolicy::All);
    assert_eq!(settings.wait_timeout_secs, 0);
    assert_eq!(settings.cancel_grace_secs, 10);
    assert_eq!(settings.max_parallel.get(), 2);
    assert!(settings.verification);
    let summary = settings.summary.as_ref().expect("summary");
    assert_eq!(
        (summary.provider.as_str(), summary.model.as_str()),
        ("test", "summary-model")
    );
}

#[tokio::test]
async fn invalid_delegation_settings_are_rejected() {
    for (value, key) in [
        ("wait_policy = \"first\"", "first"),
        ("wait_timeout_secs = -1", "wait_timeout_secs"),
        ("colour = \"red\"", "colour"),
    ] {
        let toml = format!("{AGENT_HEAD}\n[agent.delegation]\n{value}\n");
        let error = error_text(&load_single(toml).await.unwrap_err());
        assert!(error.contains(key), "{value}: {error}");
    }
}

#[tokio::test]
async fn zero_parallel_delegations_is_rejected() {
    let toml = format!("{AGENT_HEAD}\n[agent.delegation]\nmax_parallel = 0\n");
    let error = error_text(&load_single(toml).await.unwrap_err());
    assert!(error.contains("max_parallel"), "{error}");
}

// ── Deprecation of `[quorum]` ─────────────────────────────────────────────

mod deprecation_log {
    use std::cell::RefCell;

    thread_local! {
        static RECORDED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    /// Records warnings of the current thread only, so tests that load
    /// configurations in parallel do not see each other's notices.
    struct ThreadLogger;

    impl log::Log for ThreadLogger {
        fn enabled(&self, metadata: &log::Metadata) -> bool {
            metadata.level() <= log::Level::Warn
        }

        fn log(&self, record: &log::Record) {
            if self.enabled(record.metadata()) {
                RECORDED.with(|recorded| recorded.borrow_mut().push(record.args().to_string()));
            }
        }

        fn flush(&self) {}
    }

    static LOGGER: ThreadLogger = ThreadLogger;

    pub(crate) fn start() {
        let _ = log::set_logger(&LOGGER);
        log::set_max_level(log::LevelFilter::Warn);
        RECORDED.with(|recorded| recorded.borrow_mut().clear());
    }

    pub(crate) fn take() -> Vec<String> {
        RECORDED.with(|recorded| std::mem::take(&mut *recorded.borrow_mut()))
    }
}

const QUORUM_TOML: &str = r#"
[quorum]
delegation = true

[planner]
provider = "test"
model = "planner-model"
tools = ["delegate", "read_tool"]
system = "plan"

[[delegates]]
id = "coder"
provider = "test"
model = "coder-model"
"#;

#[tokio::test]
async fn quorum_configuration_loads_with_a_deprecation_notice() {
    deprecation_log::start();
    let Config::Multi(quorum) = load_config(ConfigSource::Toml(QUORUM_TOML.into()))
        .await
        .expect("a quorum configuration still loads")
    else {
        panic!("expected a quorum config");
    };
    assert_eq!(quorum.planner.model, "planner-model");
    assert_eq!(quorum.delegates.len(), 1);
    assert_eq!(quorum.delegates[0].id, "coder");

    let notices: Vec<_> = deprecation_log::take()
        .into_iter()
        .filter(|message| message.contains("deprecated"))
        .collect();
    assert_eq!(notices.len(), 1, "{notices:?}");
    for name in ["[agent]", "[[delegates]]", "[agent.delegation]"] {
        assert!(notices[0].contains(name), "{name}: {}", notices[0]);
    }

    // The notice is per load, and an `[agent]` load does not emit one.
    load_config(ConfigSource::Toml(AGENT_HEAD.into()))
        .await
        .unwrap();
    assert!(deprecation_log::take().is_empty());
    load_config(ConfigSource::Toml(QUORUM_TOML.into()))
        .await
        .unwrap();
    assert_eq!(deprecation_log::take().len(), 1);
}

#[tokio::test]
async fn agent_and_quorum_tables_cannot_be_mixed() {
    for (extra, table) in [
        ("\n[quorum]\ndelegation = true\n", "quorum"),
        (
            "\n[planner]\nprovider = \"test\"\nmodel = \"test-model\"\n",
            "planner",
        ),
    ] {
        let toml = format!("{AGENT_HEAD}{extra}");
        let error = error_text(&load_config(ConfigSource::Toml(toml)).await.unwrap_err());
        assert!(error.contains(&format!("[{table}]")), "{error}");
        assert!(error.contains("[agent]"), "{error}");
    }
}

#[tokio::test]
async fn invalid_snapshot_policy_is_rejected() {
    for policy in ["none", "metadata", "diff"] {
        let single = load_single(format!("{AGENT_HEAD}snapshot_policy = \"{policy}\"\n"))
            .await
            .expect("valid policy loads");
        assert_eq!(single.agent.snapshot_policy.as_deref(), Some(policy));
    }
    assert!(
        load_single(AGENT_HEAD.to_string())
            .await
            .unwrap()
            .agent
            .snapshot_policy
            .is_none()
    );

    let error = error_text(
        &load_single(format!("{AGENT_HEAD}snapshot_policy = \"sometimes\"\n"))
            .await
            .unwrap_err(),
    );
    assert!(
        error.contains("snapshot_policy") && error.contains("sometimes"),
        "{error}"
    );
}

/// The deprecated `[quorum] delegation_wait_timeout_secs` keeps its key, and
/// its default matches `[agent.delegation] wait_timeout_secs`.
#[tokio::test]
async fn deprecated_quorum_wait_timeout_keeps_mapping() {
    let load = |extra: &str| {
        let toml =
            format!("[quorum]\n{extra}\n[planner]\nprovider = \"test\"\nmodel = \"model\"\n");
        async move {
            let Config::Multi(config) = load_config(ConfigSource::Toml(toml)).await.unwrap() else {
                panic!("expected the quorum form");
            };
            config.quorum.delegation_wait_timeout_secs
        }
    };
    assert_eq!(load("").await, 600);
    assert_eq!(load("delegation_wait_timeout_secs = 300").await, 300);
    assert_eq!(
        load("").await,
        crate::config::DelegationSettings::default().wait_timeout_secs
    );
}

/// The two migration examples of `configuration.md` ("Migrating from
/// `[quorum]`") must load and describe the same agent.
#[tokio::test]
async fn documented_quorum_migration_examples_load_and_match() {
    let docs = include_str!("../../../../docs/docs/agent/configuration.md");
    let section = docs
        .split("\n## Migrating from `[quorum]`\n")
        .nth(1)
        .expect("migration section")
        .split("\n## ")
        .next()
        .unwrap();
    let blocks: Vec<&str> = section
        .split("```toml\n")
        .skip(1)
        .map(|rest| rest.split("```").next().unwrap())
        .collect();
    assert_eq!(blocks.len(), 2, "old and new form");

    let Config::Multi(old) = load_config(ConfigSource::Toml(blocks[0].into()))
        .await
        .expect("old form loads")
    else {
        panic!("expected the quorum form");
    };
    let Config::Single(new) = load_config(ConfigSource::Toml(blocks[1].into()))
        .await
        .expect("new form loads")
    else {
        panic!("expected the agent form");
    };

    assert_eq!(old.planner.model, new.agent.model);
    assert_eq!(old.planner.tools, new.agent.tools);
    assert_eq!(old.quorum.cwd, new.agent.cwd);
    assert_eq!(old.quorum.verification, new.agent.delegation.verification);
    assert_eq!(
        old.quorum.delegation_wait_policy,
        new.agent.delegation.wait_policy
    );
    assert_eq!(
        old.quorum.delegation_wait_timeout_secs,
        new.agent.delegation.wait_timeout_secs
    );
    assert_eq!(
        old.quorum.max_parallel_delegations,
        new.agent.delegation.max_parallel.get()
    );
    assert_eq!(old.delegates.len(), new.delegates.len());
    assert_eq!(old.delegates[0].id, new.delegates[0].id);
    assert_eq!(old.delegates[0].tools, new.delegates[0].tools);
    assert_eq!(new.agent.execution.snapshot.backend, "git");
    assert_eq!(new.delegates[0].execution.snapshot.backend, "git");
}

/// The delegation example of `configuration.md` ("Delegates and delegation
/// settings") must load with the documented values.
#[tokio::test]
async fn documented_agent_delegation_example_loads() {
    let docs = include_str!("../../../../docs/docs/agent/configuration.md");
    let toml = doc_toml_after(docs, "### Delegates and delegation settings");
    let Config::Single(single) = load_config(ConfigSource::Toml(toml)).await.expect("loads") else {
        panic!("expected a single agent");
    };
    assert_eq!(single.delegates.len(), 1);
    assert_eq!(single.agent.snapshot_policy.as_deref(), Some("diff"));
    let settings = &single.agent.delegation;
    assert_eq!(settings.wait_policy, DelegationWaitPolicy::Any);
    assert_eq!(
        (
            settings.wait_timeout_secs,
            settings.cancel_grace_secs,
            settings.max_parallel.get()
        ),
        (600, 5, 5)
    );
    assert!(settings.summary.is_some());
}

// ── [agent.vars] ─────────────────────────────────────────────────────────

const VARS_AGENT: &str = "[agent]\nprovider = \"test\"\nmodel = \"m\"\n";

async fn load_inline(toml: &str) -> anyhow::Result<Config> {
    load_config(ConfigSource::Toml(toml.to_string())).await
}

async fn load_in_dir(dir: &Path, toml: &str) -> anyhow::Result<Config> {
    let path = dir.join("coder.toml");
    std::fs::write(&path, toml).unwrap();
    load_config(&path).await
}

fn single(config: Config) -> Box<SingleAgentConfig> {
    match config {
        Config::Single(single) => single,
        Config::Multi(_) => panic!("expected a single agent"),
    }
}

fn err_text(result: anyhow::Result<Config>) -> String {
    format!("{:#}", result.expect_err("expected a load error"))
}

#[tokio::test]
async fn config_without_vars_loads_unchanged() {
    let config = single(
        load_inline(&format!("{VARS_AGENT}system = \"Hi {{{{ model }}}}\"\n"))
            .await
            .unwrap(),
    );
    assert!(config.agent.vars.is_empty());
    assert!(matches!(&config.agent.system[0], SystemPart::Inline(s) if s == "Hi {{ model }}"));
}

#[tokio::test]
async fn each_source_shape_loads() {
    let docs = include_str!("../../../../docs/docs/agent/configuration.md");
    let toml = doc_toml_after(docs, "### Template variables (`[agent.vars]`)");
    let dir = tempfile::tempdir().unwrap();
    let config = single(load_in_dir(dir.path(), &toml).await.expect("loads"));
    let vars = &config.agent.vars;
    assert_eq!(vars["team"], VarSource::Literal("platform".into()));
    assert_eq!(
        vars["jira"],
        VarSource::Env {
            env: "JIRA_PROJECT".into(),
            default: Some("PLAT".into())
        }
    );
    assert!(matches!(&vars["conventions"], VarSource::File { file } if file.is_absolute()));
    assert_eq!(
        vars["branch"],
        VarSource::Command {
            command: "git branch --show-current".into(),
            timeout_sec: Some(2)
        }
    );
}

#[tokio::test]
async fn invalid_var_name_is_rejected() {
    let err =
        err_text(load_inline(&format!("{VARS_AGENT}[agent.vars]\n\"my-team\" = \"x\"\n")).await);
    assert!(err.contains("my-team"), "{err}");
}

#[tokio::test]
async fn over_long_var_name_is_rejected() {
    let name = "a".repeat(65);
    let err = err_text(load_inline(&format!("{VARS_AGENT}[agent.vars]\n{name} = \"x\"\n")).await);
    assert!(err.contains(&name), "{err}");
}

#[tokio::test]
async fn var_with_two_sources_is_rejected() {
    let err = err_text(
        load_inline(&format!(
            "{VARS_AGENT}[agent.vars]\nx = {{ env = \"X\", command = \"echo x\" }}\n"
        ))
        .await,
    );
    assert!(
        err.contains("'x'") && err.contains("several sources"),
        "{err}"
    );
}

#[tokio::test]
async fn var_with_no_source_is_rejected() {
    let err = err_text(load_inline(&format!("{VARS_AGENT}[agent.vars]\nx = {{}}\n")).await);
    assert!(err.contains("'x'") && err.contains("no source"), "{err}");
}

#[tokio::test]
async fn var_with_an_unknown_key_is_rejected() {
    let err = err_text(
        load_inline(&format!(
            "{VARS_AGENT}[agent.vars]\nx = {{ env = \"X\", fallback = \"y\" }}\n"
        ))
        .await,
    );
    assert!(err.contains("'x'") && err.contains("fallback"), "{err}");
}

#[tokio::test]
async fn out_of_range_command_timeout_is_rejected() {
    for timeout in ["0", "61", "-1"] {
        let err = err_text(
            load_inline(&format!(
                "{VARS_AGENT}[agent.vars]\nx = {{ command = \"echo x\", timeout_sec = {timeout} }}\n"
            ))
            .await,
        );
        assert!(err.contains("'x'") && err.contains("timeout_sec"), "{err}");
    }
    load_inline(&format!(
        "{VARS_AGENT}[agent.vars]\nx = {{ command = \"echo x\", timeout_sec = 60 }}\n"
    ))
    .await
    .unwrap();
}

#[tokio::test]
async fn var_keys_that_do_not_fit_the_source_are_rejected() {
    for (entry, key) in [
        ("{ file = \"a\", default = \"d\" }", "default"),
        ("{ env = \"A\", timeout_sec = 3 }", "timeout_sec"),
        ("{ env = 3 }", "env"),
        ("5", "'x'"),
    ] {
        let err = err_text(load_inline(&format!("{VARS_AGENT}[agent.vars]\nx = {entry}\n")).await);
        assert!(err.contains("'x'") && err.contains(key), "{entry}: {err}");
    }
}

#[test]
fn vars_schema_lists_each_source_shape() {
    let schema = serde_json::to_value(schemars::schema_for!(SingleAgentConfig)).unwrap();
    let vars = schema
        .pointer("/$defs/AgentSettings/properties/vars")
        .expect("vars in schema");
    let shapes = vars["additionalProperties"]["oneOf"].as_array().unwrap();
    let keys: Vec<_> = shapes
        .iter()
        .map(|s| {
            s["properties"]
                .as_object()
                .map(|p| p.keys().cloned().collect::<Vec<_>>().join("+"))
                .unwrap_or_else(|| s["type"].as_str().unwrap().to_string())
        })
        .collect();
    assert_eq!(
        keys,
        ["string", "env+default", "file", "command+timeout_sec"]
    );
    let delegate = schema
        .pointer("/$defs/DelegateConfig/properties/vars")
        .expect("delegate vars in schema");
    assert_eq!(delegate["type"], "object");
}

#[tokio::test]
async fn file_var_in_an_inline_config_is_rejected() {
    let err = err_text(
        load_inline(&format!(
            "{VARS_AGENT}[agent.vars]\nx = {{ file = \"notes.md\" }}\n"
        ))
        .await,
    );
    assert!(err.contains("'x'") && err.contains("inline"), "{err}");
    let err = err_text(
        load_inline(&format!(
            "{VARS_AGENT}[[delegates]]\nid = \"coder\"\nprovider = \"p\"\nmodel = \"m\"\n\
             [delegates.vars]\ny = {{ file = \"notes.md\" }}\n"
        ))
        .await,
    );
    assert!(err.contains("'y'") && err.contains("coder"), "{err}");
}

#[tokio::test]
async fn home_relative_file_path_is_expanded() {
    let dir = tempfile::tempdir().unwrap();
    let config = single(
        load_in_dir(
            dir.path(),
            &format!("{VARS_AGENT}[agent.vars]\nnotes = {{ file = \"~/notes.md\" }}\n"),
        )
        .await
        .unwrap(),
    );
    let expected = querymt_agent_core::path::expand_tilde("~/notes.md")
        .unwrap()
        .into_owned();
    assert_eq!(
        config.agent.vars["notes"],
        VarSource::File {
            file: expected.clone()
        }
    );
    assert!(!expected.starts_with(dir.path()));
}

#[tokio::test]
async fn var_file_path_is_anchored() {
    let dir = tempfile::tempdir().unwrap();
    let config = single(
        load_in_dir(
            dir.path(),
            &format!(
                "{VARS_AGENT}[agent.vars]\nc = {{ file = \"prompts/conventions.md\" }}\n\
                 abs = {{ file = \"/etc/hosts\" }}\n\
                 [[delegates]]\nid = \"coder\"\nprovider = \"p\"\nmodel = \"m\"\n"
            ),
        )
        .await
        .unwrap(),
    );
    let base = std::path::absolute(dir.path()).unwrap();
    assert_eq!(
        config.agent.vars["c"],
        VarSource::File {
            file: base.join("prompts/conventions.md")
        }
    );
    assert_eq!(
        config.agent.vars["abs"],
        VarSource::File {
            file: PathBuf::from("/etc/hosts")
        }
    );
    // The delegate inherits the anchored path.
    assert_eq!(config.delegates[0].vars["c"], config.agent.vars["c"]);
    assert_eq!(config.agent.hooks.base_dir.as_deref(), Some(base.as_path()));
}

#[tokio::test]
async fn quorum_delegate_with_vars_is_rejected() {
    let err = err_text(
        load_inline(
            "[quorum]\n[planner]\nprovider = \"p\"\nmodel = \"m\"\n\
             [[delegates]]\nid = \"coder\"\nprovider = \"p\"\nmodel = \"m\"\n\
             vars = { team = \"x\" }\n",
        )
        .await,
    );
    assert!(err.contains("coder") && err.contains("[agent]"), "{err}");
}

#[test]
fn delegate_vars_merge_order() {
    let lit = |s: &str| VarSource::Literal(s.into());
    let agent = BTreeMap::from([
        ("team".to_string(), lit("platform")),
        ("a".into(), lit("1")),
    ]);
    let delegate = BTreeMap::from([("team".to_string(), lit("tools")), ("d".into(), lit("2"))]);
    let merged = merge_vars(&agent, &delegate);
    assert_eq!(merged["team"], lit("tools"));
    assert_eq!(merged["a"], lit("1"));
    assert_eq!(merged["d"], lit("2"));
    assert_eq!(merged.len(), 3);
    assert_eq!(agent["team"], lit("platform"));
}

#[tokio::test]
async fn declared_var_passes_validation() {
    load_inline(&format!(
        "{VARS_AGENT}system = \"Team: {{{{ vars.team }}}}\"\n[agent.vars]\nteam = \"platform\"\n"
    ))
    .await
    .unwrap();
}

#[tokio::test]
async fn undeclared_var_fails_validation() {
    let err = err_text(
        load_inline(&format!(
            "{VARS_AGENT}system = \"{{{{ vars.teem }}}}\"\n[agent.vars]\nteam = \"x\"\n"
        ))
        .await,
    );
    assert!(err.contains("vars.teem"), "{err}");
}

#[tokio::test]
async fn subscript_access_to_vars_is_rejected() {
    let err = err_text(
        load_inline(&format!(
            "{VARS_AGENT}system = \"{{{{ vars[\\\"team\\\"] }}}}\"\n[agent.vars]\nteam = \"x\"\n"
        ))
        .await,
    );
    assert!(
        err.contains("vars[") && err.contains("vars.<name>"),
        "{err}"
    );
}

#[tokio::test]
async fn prompt_file_referencing_a_var_is_validated() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("prompts")).unwrap();
    std::fs::write(dir.path().join("prompts/system.md"), "On {{ vars.branch }}").unwrap();
    let toml = format!("{VARS_AGENT}system = [{{ file = \"prompts/system.md\" }}]\n");
    let err = err_text(load_in_dir(dir.path(), &toml).await);
    assert!(
        err.contains("vars.branch") && err.contains("system.md"),
        "{err}"
    );
    load_in_dir(
        dir.path(),
        &format!("{toml}[agent.vars]\nbranch = {{ command = \"true\" }}\n"),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn delegate_only_var_is_not_visible_to_the_root_agent() {
    let delegate = "[[delegates]]\nid = \"coder\"\nprovider = \"p\"\nmodel = \"m\"\n\
                    system = \"{{ vars.ticket }} {{ vars.team }}\"\n\
                    [delegates.vars]\nticket = \"T-1\"\n";
    // The delegate sees its own and the agent's vars.
    let config = single(
        load_inline(&format!(
            "[agent]\nprovider = \"test\"\nmodel = \"m\"\nvars = {{ team = \"platform\" }}\n{delegate}"
        ))
        .await
        .unwrap(),
    );
    assert_eq!(config.delegates[0].vars.len(), 2);
    // The root agent does not see the delegate's var.
    let err = err_text(
        load_inline(&format!(
            "[agent]\nprovider = \"test\"\nmodel = \"m\"\nsystem = \"{{{{ vars.ticket }}}}\"\n{delegate}"
        ))
        .await,
    );
    assert!(err.contains("vars.ticket"), "{err}");
}

// ── [delegates.repository_knowledge.delivery] ───────────────────────────

/// The example of `docs/docs/agent/configuration.md`; keep the two identical.
const DELEGATE_DELIVERY_OVERRIDE_EXAMPLE: &str = r#"
[[delegates]]
id = "explorer"
provider = "anthropic"
model = "claude-haiku-4-5"
tools = ["read_tool", "repo_knowledge_query", "repo_knowledge_get"]

[delegates.repository_knowledge.delivery]
orientation = true
index_context = false
max_cards = 1
max_tokens = 400
max_bytes = 2048
"#;

#[test]
fn delegate_repository_knowledge_defaults_to_no_override() {
    let delegate =
        parse_delegate("[[delegates]]\nid = \"coder\"\nprovider = \"p\"\nmodel = \"m\"\n");
    assert_eq!(
        delegate.repository_knowledge,
        DelegateRepositoryKnowledge::default()
    );
    assert_eq!(
        delegate.repository_knowledge.delivery,
        RepositoryKnowledgeDeliveryOverride::default()
    );
}

#[test]
fn delegate_delivery_override_accepts_valid_values() {
    let delegate = parse_delegate(DELEGATE_DELIVERY_OVERRIDE_EXAMPLE);
    let delivery = &delegate.repository_knowledge.delivery;
    assert_eq!(delivery.orientation, Some(true));
    assert_eq!(delivery.index_context, Some(false));
    assert_eq!(delivery.max_cards, Some(1));
    assert_eq!(delivery.max_tokens, Some(400));
    assert_eq!(delivery.max_bytes, Some(2048));
}

#[tokio::test]
async fn unknown_delegate_repository_knowledge_key_is_rejected() {
    for (extra, key) in [
        (
            "[delegates.repository_knowledge]\nenabled = false\n",
            "enabled",
        ),
        (
            "[delegates.repository_knowledge.delivery]\ncards = 1\n",
            "cards",
        ),
    ] {
        let toml = format!("{AGENT_HEAD}{}{extra}", delegate_toml("coder", ""));
        let error = error_text(&load_single(toml).await.unwrap_err());
        assert!(error.contains(key), "{key}: {error}");
    }
}

#[tokio::test]
async fn invalid_delivery_override_value_is_rejected() {
    for (extra, key) in [
        ("orientation = \"yes\"", "orientation"),
        ("max_cards = -1", "max_cards"),
    ] {
        let toml = format!(
            "{AGENT_HEAD}{}[delegates.repository_knowledge.delivery]\n{extra}\n",
            delegate_toml("coder", "")
        );
        let error = error_text(&load_single(toml).await.unwrap_err());
        assert!(error.contains(key), "{key}: {error}");
    }
}

#[tokio::test]
async fn delegate_lists_a_repository_tool_while_the_feature_is_disabled() {
    let delegate = delegate_toml(
        "explorer",
        "tools = [\"read_tool\", \"repo_knowledge_query\"]",
    );
    for head in [
        AGENT_HEAD.to_string(),
        format!("{AGENT_HEAD}[agent.repository_knowledge]\nenabled = false\n"),
    ] {
        let error = error_text(&load_single(format!("{head}{delegate}")).await.unwrap_err());
        assert!(
            error.contains("explorer")
                && error.contains("repo_knowledge_query")
                && error.contains("[agent.repository_knowledge] enabled"),
            "{error}"
        );
    }
    let enabled = format!("{AGENT_HEAD}[agent.repository_knowledge]\nenabled = true\n{delegate}");
    load_single(enabled).await.expect("loads once enabled");
}

#[tokio::test]
async fn quorum_delegate_lists_a_repository_tool_while_the_feature_is_disabled() {
    let body = |enabled: bool| {
        format!(
            "[quorum]\ncwd = \".\"\n[quorum.repository_knowledge]\nenabled = {enabled}\n\n\
             [planner]\nprovider = \"p\"\nmodel = \"m\"\n\n\
             [[delegates]]\nid = \"explorer\"\nprovider = \"p\"\nmodel = \"m\"\n\
             tools = [\"repo_knowledge_get\"]\n"
        )
    };
    let error = error_text(
        &load_config(ConfigSource::Toml(body(false)))
            .await
            .unwrap_err(),
    );
    assert!(
        error.contains("explorer")
            && error.contains("repo_knowledge_get")
            && error.contains("[quorum.repository_knowledge] enabled"),
        "{error}"
    );
    load_config(ConfigSource::Toml(body(true)))
        .await
        .expect("loads once enabled");
}

/// The profile the `adhoc-agents` demo clip shows an agent writing
/// (`demos/clips/adhoc-agents/venue-scout.toml`): a clip must not show a
/// profile the agent would refuse to load.
#[tokio::test]
async fn the_demo_profile_loads() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../demos/clips/adhoc-agents/venue-scout.toml");
    let config = load_config(path).await.expect("the demo profile loads");
    let Config::Single(config) = config else {
        panic!("a single-agent profile");
    };
    assert_eq!(config.agent.model, "claude-haiku-5-5");
    assert_eq!(config.agent.system.len(), 1);
    assert!(config.agent.vars.contains_key("event"));
    assert_eq!(config.mcp.len(), 1, "the Playwright MCP server");
    assert_eq!(config.agent.hooks.pre_tool_use.len(), 1, "the site guard");
}
