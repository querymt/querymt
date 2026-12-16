//! A member added to a root at run time with a delivery override of its own
//! (task 9.6): moved from `querymt-agent-delegation`'s `root_tests`, over a
//! root composed with the root's real delivery extension.

use querymt_agent_delegation::RosterHandle as _;
use querymt_agent_delegation::member::MemberSpec;
use querymt_agent_delegation::root_fixtures::{
    MiddlewareParts, Seen, root_over_parts_with, scripted,
};
use std::sync::Arc;

/// The built-in middleware's table and member installer for the roots of
/// these fixtures, bound as `tests/it/delegation_fixtures.rs` binds them.
pub(crate) fn middleware_parts() -> MiddlewareParts {
    let table = Arc::new(querymt_agent_middleware::middleware_table());
    MiddlewareParts {
        member_installer: querymt_agent_middleware::member_factory(table.clone()),
        table,
    }
}

#[tokio::test]
async fn runtime_added_member_with_a_delivery_override() {
    use querymt_agent_runtime::config::RepositoryKnowledgeSettings;
    use querymt_agent_runtime::knowledge::repository::RepositoryKnowledgeRegistry;

    let repo = tempfile::tempdir().unwrap();
    for (path, body) in [
        (".git/HEAD", "ref: refs/heads/main\n"),
        (
            ".qmt/knowledge.toml",
            "version = 1\n[documents]\ninclude = [\"docs/**/*.md\"]\n",
        ),
        (
            "docs/arch.md",
            "# Architecture\n## Scheduling\nThe scheduler dispatches queued tasks to workers using a priority queue.\n",
        ),
    ] {
        let target = repo.path().join(path);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(target, body).unwrap();
    }
    let cache = tempfile::tempdir().unwrap();
    // Both profile delivery stages are off.
    let knowledge = RepositoryKnowledgeRegistry::from_settings_in(
        &RepositoryKnowledgeSettings::enabled(),
        cache.path().join("config"),
    );
    let (root, _dir, _) = root_over_parts_with(
        scripted(&Seen::default(), None),
        &[],
        None,
        vec![],
        false,
        querymt_agent_runtime::template::TemplateVars::default(),
        knowledge,
        vec![crate::delivery::Delivery::factory()],
        middleware_parts(),
    )
    .await;
    let member: MemberSpec = serde_json::from_value(serde_json::json!({
        "kind": "local", "id": "scout", "provider": "mock", "model": "mock-model",
        "repository_knowledge": {"delivery": {"orientation": true}}
    }))
    .unwrap();
    root.add_roster_member(member)
        .await
        .expect("member is added");

    let roster = querymt_agent_delegation::members::roster_of(&root)
        .unwrap()
        .snapshot();
    let scout = roster.get("scout").expect("scout is listed");
    let Some(querymt_agent_delegation::roster::MemberAgent::Local(scout)) = scout.agent() else {
        panic!("scout is local")
    };
    assert!(scout.config.repository_delivery().unwrap().orientation);
    assert!(!root.config.repository_delivery().unwrap().orientation);

    let orient = |config: Arc<querymt_agent_runtime::agent::agent_config::KernelContext>| {
        let cwd = repo.path().to_path_buf();
        async move {
            let store = config.storage.session_store();
            let session = store.create_session(None, None, None, None).await.unwrap();
            let state = querymt_agent_runtime::session::runtime::RuntimeContext::new(
                store,
                session.public_id.clone(),
            )
            .await
            .unwrap();
            let mut turn = querymt_agent_runtime::agent::execution::turn::Turn::new(state);
            let runtime = querymt_agent_runtime::agent::core::SessionRuntime::new(
                Some(cwd.clone()),
                std::collections::HashMap::new(),
                querymt_agent_runtime::agent::core::McpToolState::empty(),
            );
            querymt_agent_runtime::agent::repository_delivery::raise_prompt_submit(
                &config,
                &runtime,
                &config.tool_config,
                &mut turn,
                querymt_agent_runtime::extension::hook_stages::UserPromptSubmitRequest {
                    session_id: session.public_id.clone(),
                    turn_id: "turn-1".to_string(),
                    cwd: Some(cwd),
                    model: "mock-model".to_string(),
                    permission_mode: "default".to_string(),
                    prompt: "the scheduler dispatches queued tasks to workers".to_string(),
                },
            )
            .await
            .expect("the prompt stage is raised")
            .context_contributions
        }
    };
    let cards = orient(scout.config.clone()).await;
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert!(cards[0].content.contains("docs/arch.md"));
    assert!(orient(root.config.clone()).await.is_empty());
    root.shutdown().await;
}
