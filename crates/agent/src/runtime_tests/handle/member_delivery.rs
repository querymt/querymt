//! What a member derived by the root has of the root's repository knowledge
//! delivery (task 9.6): the delivery extension gives it the handlers through
//! its member installer, and a root without that extension gives it none.

use crate::runtime_tests::member_delivery_override::middleware_parts;
use querymt_agent_core::HookContextContribution;
use querymt_agent_delegation::RosterHandle as _;
use querymt_agent_delegation::member::MemberSpec;
use querymt_agent_delegation::root_fixtures::{Seen, root_over_parts_with, scripted};
use querymt_agent_runtime::extension::ExtensionFactory;

/// The cards the prompt stage selects for a member `scout`, added to a root
/// composed with `extensions`; the member's own settings turn orientation on.
async fn cards_of_a_member(extensions: Vec<ExtensionFactory>) -> Vec<HookContextContribution> {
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
        extensions,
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
    let Some(querymt_agent_delegation::roster::MemberAgent::Local(scout)) =
        roster.get("scout").expect("scout is listed").agent()
    else {
        panic!("scout is local")
    };
    let config = scout.config.clone();
    let cwd = repo.path().to_path_buf();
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
    let cards = querymt_agent_runtime::agent::repository_delivery::raise_prompt_submit(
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
    .context_contributions;
    root.shutdown().await;
    cards
}

#[tokio::test]
async fn a_member_derived_by_the_root_has_the_delivery_handlers_and_is_given_a_card() {
    let cards = cards_of_a_member(vec![crate::delivery::Delivery::factory()]).await;
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert!(cards[0].content.contains("docs/arch.md"));
    // The handlers are the root's: without its delivery extension the member
    // gets none.
    assert!(cards_of_a_member(vec![]).await.is_empty());
}
