//! Protocol delegation targets built through the one member build function.

use super::member::{DelegateBuildParams, MemberBuildSpec, MemberContext, build_local_member};
use crate::AgentInfo;
use querymt_agent_config::config::DotagentsSubAgentPlan;
use querymt_agent_config::config::SkillsConfig;
use querymt_agent_core::dotagents::layer::{DotagentsLayer, DotagentsSource};
use querymt_agent_kernel::agent::AgentRuntime;
use querymt_agent_kernel::session::sqlite_storage::SqliteStorage;
use std::sync::Arc;

/// The middleware package's member installer over its real table (the
/// dev-dependency of DEV-160).
fn real_member_installer() -> querymt_agent_kernel::extension::ExtensionFactory {
    crate::root_middleware_tests::real_middleware().member_installer
}

fn plan(id: &str, tools: Option<Vec<&str>>) -> DotagentsSubAgentPlan {
    DotagentsSubAgentPlan {
        id: id.into(),
        info: AgentInfo {
            isolation: Default::default(),
            id: crate::roster::AgentId::try_from(id).unwrap(),
            name: id.into(),
            description: "d".into(),
            capabilities: vec![],
            required_capabilities: vec![],
            meta: None,
        },
        system_prompt: String::new(),
        model: None,
        tools: tools.map(|t| t.into_iter().map(String::from).collect()),
        mcp_servers: vec![],
        source: DotagentsSource::entry(DotagentsLayer::Workspace, "a.md", id),
        diagnostics: vec![],
    }
}

async fn ctx_for(
    skills: Option<SkillsConfig>,
) -> (MemberContext, Option<SkillsConfig>, tempfile::TempDir) {
    let (registry, dir) =
        querymt_agent_kernel::test_utils::helpers::empty_plugin_registry().unwrap();
    let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
    let ctx = MemberContext::new(
        DelegateBuildParams {
            plugin_registry: Arc::new(registry),
            snapshot_policy: querymt_agent_core::config::execution::SnapshotPolicy::None,
            workspace_service: None,
            repository_knowledge: None,
        },
        Default::default(),
        storage,
        Arc::new(querymt_agent_services::event_fanout::EventFanout::new()),
    );
    (ctx, skills, dir)
}

fn handle_of(
    f: &(MemberContext, Option<SkillsConfig>, tempfile::TempDir),
    plan: &DotagentsSubAgentPlan,
) -> Arc<AgentRuntime> {
    let spec = MemberBuildSpec::from_protocol_plan(plan, f.1.as_ref()).expect("lowers");
    build_local_member(&spec, &f.0).expect("target is created")
}

// The four tests of what the skills give a member (`unrestricted_target_offers_skills`,
// `restricted_target_without_skill_gets_no_catalog`, `parent_without_skills_yields_no_catalog`,
// `quorum_style_target_applies_the_registering_permissions`) moved to
// `querymt-agent` `tests/it/member_skills.rs` with the skills package (task 8.4).

fn plan_with_servers(tools: Vec<&str>, servers: &[&str]) -> DotagentsSubAgentPlan {
    let mut p = plan("t", Some(tools));
    p.mcp_servers = servers
        .iter()
        .map(|name| querymt_agent_config::config::McpServerConfig::stdio(*name, "cmd"))
        .collect();
    p
}

#[tokio::test]
async fn restricted_target_with_mcp_servers_keeps_only_listed_tools() {
    use querymt_agent_config::config::ToolRef;
    use querymt_agent_kernel::agent::core::ToolPolicy;
    let f = ctx_for(None).await;
    let h = handle_of(
        &f,
        &plan_with_servers(vec!["read_tool", "docs.*"], &["docs"]),
    );
    let config = &h.config.tool_config;
    assert_eq!(config.policy, ToolPolicy::BuiltInAndProvider);
    assert!(config.allows(ToolRef::builtin("read_tool")));
    assert!(config.allows(ToolRef::mcp("docs", "search")));
    assert!(!config.allows(ToolRef::builtin("shell")));
    assert!(!config.allows(ToolRef::mcp("ops", "search")));
}

#[tokio::test]
async fn restricted_target_without_servers_is_builtin_only() {
    use querymt_agent_config::config::ToolRef;
    use querymt_agent_kernel::agent::core::ToolPolicy;
    let f = ctx_for(None).await;
    let h = handle_of(&f, &plan_with_servers(vec!["read_tool"], &[]));
    let config = &h.config.tool_config;
    assert_eq!(config.policy, ToolPolicy::BuiltInOnly);
    assert!(config.allows(ToolRef::builtin("read_tool")));
    assert!(!config.allows(ToolRef::builtin("shell")));
    assert!(!config.allows(ToolRef::mcp("docs", "search")));
}

/// A member whose middleware entry is invalid fails with the error of the
/// middleware assembly, as before the middleware part became an installer:
/// what `querymt/agents/add` and the root build report is unchanged.
#[tokio::test]
async fn invalid_member_middleware_fails_with_the_assembly_error_alone() {
    // The middleware installer is the parent runtime's: a roster of a
    // runtime derives its members with it.
    let (registry, _dir) =
        querymt_agent_kernel::test_utils::helpers::empty_plugin_registry().unwrap();
    let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
    let parent = super::member::parent_for_tests(
        DelegateBuildParams::for_tests(Arc::new(registry)),
        ".".into(),
        storage,
        real_member_installer(),
        Vec::new(),
    );
    let roster = crate::members::roster_of(&parent).expect("roster");
    let mut spec = MemberBuildSpec::new(crate::roster::AgentId::try_from("m").unwrap());
    spec.llm_config = Some(querymt::LLMParams::new().provider("p").model("m"));
    spec.middleware = vec![querymt_agent_config::config::MiddlewareEntry {
        middleware_type: "limits".into(),
        config: serde_json::json!({"cache_write_cost_per_million": -2.0}),
    }];
    let error = build_local_member(&spec, roster.context())
        .err()
        .expect("invalid middleware fails the member");
    assert_eq!(error.to_string(), "middleware 'limits'", "{error:#}");
    assert!(
        error
            .chain()
            .all(|cause| !cause.to_string().contains("failed to install")),
        "{error:#}"
    );
}

mod member_spec {
    use crate::member::{MemberBuildSpec, MemberSpec, available_local_tool_names};
    use crate::roster::{AgentId, RosterError};
    use serde_json::json;

    fn parse(value: serde_json::Value) -> Result<MemberSpec, serde_json::Error> {
        serde_json::from_value(value)
    }

    fn local(extra: &serde_json::Value) -> serde_json::Value {
        let mut base = json!({
            "kind": "local", "id": "coder", "provider": "anthropic", "model": "m"
        });
        base.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        base
    }

    #[test]
    fn local_member_parses() {
        let spec = parse(local(
            &json!({"tools": ["read_tool"], "system": "be brief"}),
        ))
        .unwrap();
        assert!(matches!(spec, MemberSpec::Local(_)));
        assert_eq!(spec.raw_id(), "coder");
        spec.check_external(&AgentId::try_from(spec.raw_id()).unwrap())
            .unwrap();
    }

    #[test]
    fn remote_member_parses() {
        let spec = parse(json!({
            "kind": "remote", "id": "gpu", "name": "GPU", "peer": "dev-gpu",
            "capabilities": ["gpu"]
        }))
        .unwrap();
        assert!(matches!(spec, MemberSpec::Remote(_)));
        assert_eq!(spec.raw_id(), "gpu");
        spec.check_external(&AgentId::try_from(spec.raw_id()).unwrap())
            .unwrap();
    }

    #[test]
    fn member_without_or_with_unknown_kind_is_rejected() {
        assert!(parse(json!({"id": "x", "provider": "p", "model": "m"})).is_err());
        assert!(parse(json!({"kind": "carrier-pigeon", "id": "x"})).is_err());
    }

    #[test]
    fn unknown_field_is_rejected_inside_a_tagged_member() {
        assert!(parse(local(&json!({"colour": "red"}))).is_err());
        assert!(
            parse(json!({"kind": "remote", "id": "g", "name": "G", "peer": "p", "colour": 1}))
                .is_err()
        );
    }

    #[test]
    fn file_prompt_part_is_not_accepted_from_a_client() {
        let spec = parse(local(&json!({"system": [{"file": "/etc/passwd"}]}))).unwrap();
        let error = spec
            .check_external(&AgentId::try_from("coder").unwrap())
            .unwrap_err();
        assert!(
            matches!(error, RosterError::FilePromptPart { .. }),
            "{error}"
        );
        assert!(error.to_string().contains("coder"), "{error}");
    }

    #[test]
    fn api_key_placeholder_is_not_expanded() {
        let spec = parse(local(
            &json!({"api_key": "${QMT_TEST_SECRET_NOT_EXPANDED}"}),
        ))
        .unwrap();
        let MemberSpec::Local(delegate) = spec else {
            panic!("local expected")
        };
        let lowered =
            MemberBuildSpec::from_delegate_config(*delegate, &[], &available_local_tool_names())
                .unwrap();
        let params = lowered.llm_params().unwrap();
        assert_eq!(
            params.api_key.as_deref(),
            Some("${QMT_TEST_SECRET_NOT_EXPANDED}")
        );
    }
}

/// Repository knowledge for delegates (spec: delegate-repository-knowledge).
mod repository_knowledge {
    use super::*;
    use crate::member::{available_local_tool_names, build_member_for_tests};
    use querymt_agent_config::config::{
        DelegateConfig, RepositoryKnowledgeDeliverySettings, RepositoryKnowledgeSettings, ToolRef,
    };
    use querymt_agent_knowledge::RepositoryKnowledgeRegistry;
    use querymt_agent_services::tools::builtins::REPOSITORY_TOOL_NAMES;
    use serde::Deserialize;

    pub(super) fn delegate(toml: &str) -> DelegateConfig {
        #[derive(Deserialize)]
        struct Wrapper {
            delegates: Vec<DelegateConfig>,
        }
        toml::from_str::<Wrapper>(toml)
            .expect("parses")
            .delegates
            .remove(0)
    }

    pub(super) fn spec_of(delegate: DelegateConfig) -> MemberBuildSpec {
        MemberBuildSpec::from_delegate_config(delegate, &[], &available_local_tool_names())
            .expect("lowers")
    }

    pub(super) async fn build(
        spec: &MemberBuildSpec,
        registry: Option<Arc<RepositoryKnowledgeRegistry>>,
    ) -> (Arc<AgentRuntime>, tempfile::TempDir) {
        let (plugins, dir) =
            querymt_agent_kernel::test_utils::helpers::empty_plugin_registry().unwrap();
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let mut params = DelegateBuildParams::for_tests(Arc::new(plugins));
        params.repository_knowledge = registry;
        (
            build_member_for_tests(
                spec,
                params,
                ".".into(),
                storage,
                super::real_member_installer(),
                Vec::new(),
            )
            .expect("member builds"),
            dir,
        )
    }

    pub(super) fn registry_with(
        delivery: RepositoryKnowledgeDeliverySettings,
    ) -> (Arc<RepositoryKnowledgeRegistry>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let registry = RepositoryKnowledgeRegistry::from_settings_in(
            &RepositoryKnowledgeSettings {
                delivery,
                ..RepositoryKnowledgeSettings::enabled()
            },
            dir.path().join("config"),
        )
        .expect("enabled settings make a registry");
        (registry, dir)
    }

    const HEAD: &str =
        "[[delegates]]\nid = \"explorer\"\nprovider = \"mock\"\nmodel = \"mock-model\"\n";

    fn allowed(handle: &AgentRuntime, name: &str) -> bool {
        handle.config.tool_registry.find(name).is_some()
            && handle.config.tool_config.allows(ToolRef::builtin(name))
    }

    #[tokio::test]
    async fn delegate_with_listed_repository_tools_is_offered_them() {
        let (registry, _kb) = registry_with(Default::default());
        let spec = spec_of(delegate(&format!(
            "{HEAD}tools = [\"read_tool\", \"repo_knowledge_query\", \"repo_knowledge_get\"]\n"
        )));
        let (handle, _dir) = build(&spec, Some(registry)).await;
        assert!(allowed(&handle, "repo_knowledge_query"));
        assert!(allowed(&handle, "repo_knowledge_get"));
        assert!(!allowed(&handle, "repo_knowledge_list"));
        assert!(!allowed(&handle, "repo_knowledge_stats"));
        assert!(allowed(&handle, "read_tool"));
    }

    #[tokio::test]
    async fn delegate_without_listed_repository_tools_is_not_offered_them() {
        let (registry, _kb) = registry_with(Default::default());
        let spec = spec_of(delegate(&format!(
            "{HEAD}tools = [\"read_tool\", \"edit\"]\n"
        )));
        let (handle, _dir) = build(&spec, Some(registry)).await;
        for name in REPOSITORY_TOOL_NAMES {
            assert!(!allowed(&handle, name), "{name}");
        }
    }

    #[tokio::test]
    async fn delegate_answers_a_repository_query_from_its_own_checkout() {
        use querymt_agent_services::tools::{ToolContext, ToolError};
        struct Ctx {
            cwd: std::path::PathBuf,
            registry: Arc<RepositoryKnowledgeRegistry>,
        }
        #[async_trait::async_trait]
        impl ToolContext for Ctx {
            fn session_id(&self) -> &str {
                "sess-test"
            }
            fn cwd(&self) -> Option<&std::path::Path> {
                Some(&self.cwd)
            }
            fn repository_knowledge(&self) -> Option<Arc<RepositoryKnowledgeRegistry>> {
                Some(self.registry.clone())
            }
            async fn record_progress(
                &self,
                _kind: &str,
                _content: String,
                _metadata: Option<serde_json::Value>,
            ) -> Result<String, ToolError> {
                Ok(String::new())
            }
        }

        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(repo.path().join(".git")).unwrap();
        std::fs::create_dir_all(repo.path().join(".qmt")).unwrap();
        std::fs::create_dir_all(repo.path().join("docs")).unwrap();
        std::fs::write(
            repo.path().join(".qmt/knowledge.toml"),
            "version = 1\n[documents]\ninclude = [\"docs/**/*.md\"]\n",
        )
        .unwrap();
        std::fs::write(
            repo.path().join("docs/arch.md"),
            "# Architecture\n## Scheduling\nThe scheduler dispatches queued tasks to workers.\n",
        )
        .unwrap();

        let (registry, _kb) = registry_with(Default::default());
        let spec = spec_of(delegate(&format!(
            "{HEAD}tools = [\"repo_knowledge_query\"]\n"
        )));
        let (handle, _dir) = build(&spec, Some(registry.clone())).await;
        let tool = handle
            .config
            .tool_registry
            .find("repo_knowledge_query")
            .expect("registered");
        let ctx = Ctx {
            cwd: repo.path().to_path_buf(),
            registry,
        };
        let parts = tool
            .call(
                serde_json::json!({"question": "how does the scheduler dispatch tasks?"}),
                &ctx,
            )
            .await
            .expect("the query succeeds");
        let text = format!("{parts:?}");
        assert!(text.contains("docs/arch.md"), "{text}");
    }
    #[tokio::test]
    async fn delegate_without_a_delivery_override_inherits_the_profiles_delivery_settings() {
        let (registry, _kb) = registry_with(RepositoryKnowledgeDeliverySettings {
            orientation: true,
            max_cards: 3,
            ..Default::default()
        });
        let spec = spec_of(delegate(HEAD));
        let (handle, _dir) = build(&spec, Some(registry)).await;
        let delivery = handle.config.repository_delivery().expect("feature is on");
        assert!(delivery.orientation && !delivery.index_context);
        assert_eq!(
            (delivery.max_cards, delivery.max_tokens, delivery.max_bytes),
            (3, 600, 4096)
        );
    }

    #[tokio::test]
    async fn delegate_delivery_override_replaces_only_the_keys_it_sets() {
        let profile = RepositoryKnowledgeDeliverySettings {
            orientation: true,
            index_context: true,
            max_cards: 2,
            ..Default::default()
        };
        let (registry, _kb) = registry_with(profile.clone());
        let spec = spec_of(delegate(&format!(
            "{HEAD}\n[delegates.repository_knowledge.delivery]\nindex_context = false\nmax_cards = 1\n"
        )));
        let (handle, _dir) = build(&spec, Some(registry.clone())).await;
        let delivery = handle.config.repository_delivery().expect("feature is on");
        assert!(delivery.orientation && !delivery.index_context);
        assert_eq!(
            (delivery.max_cards, delivery.max_tokens, delivery.max_bytes),
            (1, 600, 4096)
        );
        // The root's settings are the profile's, unchanged.
        assert_eq!(registry.settings().delivery, profile);
    }

    #[tokio::test]
    async fn delivery_override_above_the_caps_is_lowered_to_the_caps() {
        let (registry, _kb) = registry_with(Default::default());
        let spec = spec_of(delegate(&format!(
            "{HEAD}\n[delegates.repository_knowledge.delivery]\nmax_cards = 10\nmax_tokens = 5000\nmax_bytes = 100000\n"
        )));
        let (handle, _dir) = build(&spec, Some(registry)).await;
        let delivery = handle.config.repository_delivery().expect("feature is on");
        assert_eq!(delivery.effective_max_cards(), 4);
        assert_eq!(delivery.effective_max_tokens(), 2_000);
        assert_eq!(delivery.effective_max_bytes(), 16 * 1024);
    }
}

/// `supports_local_workspaces` is asked of the target member's handle, and it
/// answers "a `SessionPlacement` provider is installed" (task 8.11 part 3):
/// a member built through the worktree member factory has the provider; a
/// member built without it reports false even when its root has one.
#[tokio::test]
async fn a_member_without_the_worktree_member_factory_reports_false_while_its_root_has_a_provider()
{
    use crate::test_utils::{DelegateBehavior, TestHarness, build_delegate_handle};

    let h = TestHarness::new_with_workspace_members(vec![(
        "agent".into(),
        DelegateBehavior::AlwaysOk,
        None,
    )])
    .await;
    assert!(
        h.delegator.ports().session_placement().is_some(),
        "the root has a provider"
    );
    let roster = crate::members::roster_of(&h.delegator).expect("roster");
    let with = roster.snapshot().get("agent").expect("member").clone();
    let with = with
        .agent()
        .expect("built")
        .as_local()
        .expect("local")
        .clone();
    assert!(with.ports().session_placement().is_some());
    assert!(with.supports_local_workspaces());

    let bare = build_delegate_handle(DelegateBehavior::AlwaysOk, h.storage.clone(), None).await;
    assert!(bare.ports().session_placement().is_none());
    assert!(!bare.supports_local_workspaces());
}
