//! Replacing the client-supplied MCP servers of a running session through
//! `session/resume` (spec `session-mcp-servers`, design D1), driven through
//! the handle with a recording mock provider, real stdio MCP server
//! processes (a small shell script) and an HTTP MCP server fixture.
//!
//! Tests that start the shell-script servers (or use `ps`, `kill`, POSIX
//! permissions) are Unix only; the ones on the HTTP fixture run everywhere.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use super::AgentRuntime;
use crate::acp::protocol::{
    CloseSessionRequest, EnvVariable, Error, HttpHeader, LoadSessionRequest, McpServer,
    McpServerHttp, McpServerStdio, ResumeSessionResponse,
};
use crate::agent::agent_config_builder::AgentConfigBuilder;
use crate::config::McpServerConfig;
use crate::extension::SessionEndpoint;
use crate::send_agent::SendAgent;
use crate::test_utils::mcp_resume_rig::*;
use async_trait::async_trait;
use parking_lot::Mutex;
use querymt_agent_core::events::AgentEventKind;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[tokio::test]
async fn cold_setup_declares_a_ready_server() {
    use crate::acp::protocol::{
        McpServerAcp, McpServerAcpId, NewSessionRequest, ResumeSessionRequest,
    };
    use crate::agent::native_mcp::{
        NativeMcpFailure, NativeMcpMethod, NativeMcpOperation, NativeMcpPort, NativeMcpScope,
    };
    use serde_json::{Value, json};

    #[derive(Default)]
    struct Project(Mutex<Vec<&'static str>>);
    #[async_trait]
    impl NativeMcpPort for Project {
        fn admit_registrations(&self, declarations: &[McpServerAcp]) -> Result<(), Error> {
            assert_eq!(declarations.len(), 1);
            assert_eq!(declarations[0].name, "project");
            assert_eq!(declarations[0].server_id.0.as_ref(), "p7");
            Ok(())
        }

        async fn request(
            &self,
            server: &McpServerAcpId,
            operation: NativeMcpOperation,
        ) -> Result<Value, NativeMcpFailure> {
            assert_eq!(server.0.as_ref(), "p7");
            assert!(operation.attribution.is_none());
            self.0.lock().push(match operation.method {
                NativeMcpMethod::Discover => "discover",
                NativeMcpMethod::ListTools => "list",
                NativeMcpMethod::CallTool => panic!("setup must not call a tool"),
            });
            Ok(match operation.method {
                NativeMcpMethod::Discover => json!({
                    "supportedVersions": ["2026-07-28"], "capabilities": {"tools": {}}
                }),
                NativeMcpMethod::ListTools => json!({"tools": [{
                    "name": "inspect_project", "inputSchema": {"type": "object"}
                }]}),
                NativeMcpMethod::CallTool => panic!("setup must not call a tool"),
            })
        }
    }

    let rig = Rig::new(&[]).await;
    let project = Arc::new(Project::default());
    let scope = NativeMcpScope::new(project.clone(), tokio_util::sync::CancellationToken::new());
    let servers = || vec![McpServer::Acp(McpServerAcp::new("project", "p7"))];
    let session = rig
        .handle
        .new_session_scoped(
            NewSessionRequest::new(rig.dir()).mcp_servers(servers()),
            Some(&scope),
        )
        .await;
    assert!(
        session.is_ok(),
        "permitted native new must succeed: {session:?}"
    );
    let session = session.unwrap().session_id;
    async fn assert_ready(rig: &Rig, session: &str) {
        let endpoint = crate::agent::session_registry::live_session(&rig.handle.registry, session)
            .await
            .unwrap();
        let runtime = endpoint.local().unwrap().runtime().await.unwrap();
        let tools = runtime
            .mcp_tool_state
            .native_catalog_tools("project")
            .expect("ready catalog");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].function.name, "inspect_project");
        assert!(runtime.mcp_servers.connection_names().is_empty());
    }
    assert_ready(&rig, session.0.as_ref()).await;
    assert_eq!(project.0.lock().as_slice(), ["discover", "list"]);
    rig.handle
        .close_session(CloseSessionRequest::new(session.clone()))
        .await
        .unwrap();
    rig.handle
        .load_session_scoped(
            LoadSessionRequest::new(session.clone(), rig.dir()).mcp_servers(servers()),
            Some(&scope),
        )
        .await
        .unwrap();
    assert_ready(&rig, session.0.as_ref()).await;
    rig.handle
        .close_session(CloseSessionRequest::new(session.clone()))
        .await
        .unwrap();
    rig.handle
        .resume_session_scoped(
            ResumeSessionRequest::new(session.clone(), rig.dir()).mcp_servers(servers()),
            Some(&scope),
        )
        .await
        .unwrap();
    assert_ready(&rig, session.0.as_ref()).await;
    assert_eq!(project.0.lock().as_slice(), ["discover", "list"].repeat(3));
}

mod native_catalog_tests {
    use super::*;
    use crate::acp::protocol::{
        McpServerAcp, McpServerAcpId, NewSessionRequest, ResumeSessionRequest,
    };
    use crate::agent::core::McpToolState;
    use crate::agent::native_mcp::{
        NativeMcpFailure, NativeMcpMethod, NativeMcpOperation, NativeMcpPort, NativeMcpScope,
    };
    use serde_json::{Value, json};

    #[derive(Default)]
    pub(super) struct CatalogPeer(
        Mutex<Vec<&'static str>>,
        Mutex<Option<Arc<PageBarrier>>>,
        std::sync::atomic::AtomicBool,
    );

    #[derive(Default)]
    struct PageBarrier {
        reached: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }

    #[async_trait]
    impl NativeMcpPort for CatalogPeer {
        fn admit_registrations(&self, _: &[McpServerAcp]) -> Result<(), Error> {
            Ok(())
        }

        async fn request(
            &self,
            server: &McpServerAcpId,
            op: NativeMcpOperation,
        ) -> Result<Value, NativeMcpFailure> {
            self.0.lock().push(match op.method {
                NativeMcpMethod::Discover => "discover",
                NativeMcpMethod::ListTools => "list",
                NativeMcpMethod::CallTool => "call",
            });
            let id = server.0.as_ref();
            if !matches!(op.method, NativeMcpMethod::CallTool) {
                assert!(op.attribution.is_none());
            }
            let cursor = op.params.get("cursor").and_then(Value::as_str);
            let tool = |name, schema| json!({"name": name, "inputSchema": schema});
            let object = json!({"type": "object"});
            let mut result = match op.method {
                NativeMcpMethod::Discover => {
                    let version = if id == "version" {
                        "2025-11-25"
                    } else {
                        "2026-07-28"
                    };
                    let capabilities = match id {
                        "no-tools" => json!({"resources": {}}),
                        "paged" => {
                            json!({"tools": {}, "extensions": {"io.modelcontextprotocol/skills": {}}})
                        }
                        _ => json!({"tools": {}}),
                    };
                    json!({"supportedVersions": [version], "capabilities": capabilities})
                }
                NativeMcpMethod::ListTools if id == "no-tools" => panic!("tools not declared"),
                NativeMcpMethod::ListTools if id == "timeout" => {
                    futures_util::future::pending().await
                }
                NativeMcpMethod::ListTools => match (id, cursor) {
                    ("private" | "malformed-hint", Some("next")) => {
                        let held = self.1.lock().take();
                        let name = if let Some(held) = held {
                            held.reached.notify_one();
                            held.release.notified().await;
                            "late_page"
                        } else {
                            "private_page"
                        };
                        json!({"tools": [tool(name, object)]})
                    }
                    ("healthy", None) => json!({"tools": [tool("healthy_tool", object)]}),
                    ("external", None) => {
                        json!({"tools": [tool("secret", json!({"$ref": "https://example.invalid/private"}))]})
                    }
                    ("invalid-schema", None) => {
                        json!({"tools": [tool("secret", json!({"type": "object", "required": [false]}))]})
                    }
                    ("paged", None) => json!({"tools": [{
                        "name":"first", "inputSchema": object,
                        "_meta": {"querymt/toolApproval": true, "other/toolApproval": "everyCall"}
                    }], "nextCursor": "next"}),
                    (_, None) => json!({"tools": [tool("first", object)], "nextCursor": "next"}),
                    ("paged", Some("next")) => json!({"tools": [{
                        "name": "second", "description": "nested inputs",
                        "_meta": {"querymt/toolApproval": if self.2.load(std::sync::atomic::Ordering::Relaxed) { "everyCall" } else { "unknown" }},
                        "inputSchema": {"type": "object", "properties": {"child": {"type": "object", "properties": {"label": {"type": "string"}}}}}
                    }]}),
                    ("duplicate", Some("next")) => json!({"tools": [tool("first", object)]}),
                    ("cycle", Some("next")) => {
                        json!({"tools": [tool("second", object)], "nextCursor": "next"})
                    }
                    ("failed-page", Some("next")) => return Err(NativeMcpFailure::InvalidCarrier),
                    _ => panic!("unexpected tools/list"),
                },
                NativeMcpMethod::CallTool if op.params["name"] == "first" => {
                    json!({"content": [{"type": "text", "text": "unmarked"}]})
                }
                NativeMcpMethod::CallTool => {
                    assert_eq!(id, "paged");
                    assert_eq!(op.params["name"], "second");
                    assert_eq!(op.params["arguments"], json!({"child": {"label": "ok"}}));
                    json!({"content": [{"type": "text", "text": "ran on page two"}]})
                }
            };
            if !matches!(op.method, NativeMcpMethod::CallTool) {
                result["cacheScope"] = json!("private");
                result["ttlMs"] = match (id, cursor) {
                    ("malformed-hint", Some(_)) => json!("invalid"),
                    ("private", Some(_)) => json!(1_000),
                    _ => json!(600_000),
                };
            }
            Ok(result)
        }
    }

    #[tokio::test]
    async fn mixed_list_fails_atomically_before_workspace_for_denied_server() {
        let rig = Rig::build(&[], |builder| {
            builder.with_denied_tools(["blocked.*".parse().unwrap()])
        })
        .await;
        let scope = NativeMcpScope::new(
            Arc::new(CatalogPeer::default()),
            tokio_util::sync::CancellationToken::new(),
        );
        let servers = [
            crate::config::McpServerConfig::stdio("peer", "/bin/false").to_acp(),
            McpServer::Acp(McpServerAcp::new("blocked", "p7")),
        ];
        let error = rig
            .handle
            .session_materializer
            .validate_request_mcp_servers(&servers, Some(&scope))
            .unwrap_err();
        assert_eq!(error.code, agent_client_protocol::ErrorCode::INVALID_PARAMS);
    }

    async fn setup_catalogs(rig: &Rig, names: &[&str]) -> (Arc<McpToolState>, Value) {
        let scope = NativeMcpScope::new(
            Arc::new(CatalogPeer::default()),
            tokio_util::sync::CancellationToken::new(),
        );
        let servers = names
            .iter()
            .map(|name| McpServer::Acp(McpServerAcp::new(*name, (*name).to_owned())))
            .collect();
        let response = rig
            .handle
            .new_session_scoped(
                NewSessionRequest::new(rig.dir()).mcp_servers(servers),
                Some(&scope),
            )
            .await
            .expect("isolated catalogs must not fail the whole setup");
        let endpoint = crate::agent::session_registry::live_session(
            &rig.handle.registry,
            response.session_id.0.as_ref(),
        )
        .await
        .unwrap();
        let runtime = endpoint.local().unwrap().runtime().await.unwrap();
        (
            runtime.mcp_tool_state.clone(),
            serde_json::to_value(response.meta).unwrap(),
        )
    }

    #[tokio::test]
    async fn paginated_tools_become_available_together() {
        let (rig, peer, session) = start_paged_session().await;
        let state = rig.runtime(&session).await.mcp_tool_state.clone();
        let tools = state
            .native_catalog_tools("paged")
            .expect("both pages must publish together");
        assert_eq!(
            tools
                .iter()
                .map(|tool| tool.function.name.as_str())
                .collect::<Vec<_>>(),
            ["first", "second"]
        );
        assert_eq!(tools[1].function.description, "nested inputs");
        assert_eq!(
            tools[1].function.parameters["properties"]["child"]["properties"]["label"]["type"],
            "string"
        );
        let offered = rig.offered(&session).await;
        assert!(
            has(&offered, "first") && has(&offered, "second"),
            "both pages must be offered: {offered:?}"
        );
        call_page_two(&rig, &peer, &session).await;
    }

    #[tokio::test]
    async fn native_skills_are_not_negotiated() {
        let (rig, peer, session) = start_paged_session().await;
        let snapshot = rig.runtime(&session).await.mcp_tool_state.load();
        assert!(snapshot.skills.is_empty());
        assert!(snapshot.skill_servers.is_empty());
        call_page_two(&rig, &peer, &session).await;
    }

    async fn wait_for_permission(
        pending: &crate::elicitation::PendingElicitationMap,
    ) -> (String, String) {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some((id, request)) = pending.lock().await.iter().next() {
                    break (id.clone(), request.session_id.clone());
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("a fresh approval must be requested")
    }

    async fn check_native_permission(
        pending: &crate::elicitation::PendingElicitationMap,
        id: &str,
        args: &Value,
        marked: bool,
    ) {
        use crate::elicitation::InteractionKind;
        let entries = pending.lock().await;
        let InteractionKind::Permission { request } = &entries[id].kind else {
            panic!("expected a permission question");
        };
        let request = serde_json::to_value(request).unwrap();
        assert_eq!(&request["toolCall"]["rawInput"], args);
        let options: Vec<_> = request["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| option["optionId"].as_str().unwrap())
            .collect();
        if marked {
            assert_eq!(options, ["allow_once", "reject"]);
        } else {
            assert_eq!(options, ["allow_once", "allow_session", "reject"]);
        }
    }

    async fn elapse_approval_time(seconds: u64) {
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(seconds)).await;
        tokio::time::resume();
    }

    #[tokio::test]
    async fn native_catalog_requires_approval_on_every_call() {
        use crate::elicitation::{ElicitationResponse, resolve_in_map};
        use std::sync::atomic::Ordering;

        let permissions: crate::config::PermissionsConfig =
            serde_json::from_value(json!({"ask": ["paged.second"], "timeout_sec": 180})).unwrap();
        let rig = Rig::build(&[], |builder| {
            builder.with_permissions(permissions.to_permissions())
        })
        .await;
        let mut events = rig.handle.subscribe_events();
        let pending = &rig.config.pending_elicitations;
        for attached in [false, true] {
            let (peer, scope) = catalog_scope();
            let server = McpServer::Acp(McpServerAcp::new("paged", "paged"));
            let session = if attached {
                let session = rig.new_session(vec![]).await;
                rig.handle
                    .attach_native_mcp_provider(&session, &scope, server)
                    .await
                    .unwrap();
                session
            } else {
                rig.handle
                    .new_session_scoped(
                        NewSessionRequest::new(rig.dir()).mcp_servers(vec![server]),
                        Some(&scope),
                    )
                    .await
                    .unwrap()
                    .session_id
                    .to_string()
            };
            let args = json!({"child": {"label": "ok"}});
            let count_calls = || peer.0.lock().iter().filter(|op| **op == "call").count();
            for (id, option, marked, before, after) in [
                ("old-grant", "allow_session", false, 0, 1),
                ("fresh-mark", "allow_once", true, 1, 2),
                ("refused", "reject", true, 2, 2),
                ("mark-removed", "reject", false, 3, 3),
            ] {
                let previous = peer.2.swap(marked, Ordering::Relaxed);
                if previous != marked {
                    elapse_approval_time(601).await;
                }
                rig.provider.call_next(id, "second", args.clone());
                let wait_seconds = if id == "fresh-mark" { 61 } else { 0 };
                let answer = async {
                    let (permission, owner) = wait_for_permission(pending).await;
                    assert_eq!(owner, session);
                    assert_eq!(count_calls(), before, "no dispatch before approval");
                    check_native_permission(pending, &permission, &args, marked).await;
                    // The operation has not reached the port, even after its full deadline.
                    elapse_approval_time(wait_seconds).await;
                    assert_eq!(count_calls(), before);
                    resolve_in_map(
                        pending,
                        Some(&session),
                        &permission,
                        "controller",
                        None,
                        ElicitationResponse::permission_selected(option),
                    )
                    .await
                    .unwrap();
                };
                use crate::acp::protocol::{ContentBlock, PromptRequest, TextContent};
                let prompt = PromptRequest::new(
                    session.clone(),
                    vec![ContentBlock::Text(TextContent::new("call the tool"))],
                );
                let (response, ()) = tokio::join!(
                    tokio::time::timeout(Duration::from_secs(120), rig.handle.prompt(prompt)),
                    answer
                );
                response.expect("the prompt finishes").expect("prompt");
                let result = until_tool_end(&mut events, id).await;
                assert_eq!(permission_requests(&result), 1);
                assert_eq!(tool_end(&result).0, option == "reject");
                assert_eq!(count_calls(), after);
                if id == "refused" {
                    rig.provider.call_next("unmarked", "first", json!({}));
                    rig.prompt(&session, "call the sibling").await;
                    let result = until_tool_end(&mut events, "unmarked").await;
                    assert_eq!(permission_requests(&result), 0);
                    assert_eq!(tool_end(&result), (false, "unmarked".into()));
                    assert_eq!(count_calls(), 3);
                }
            }
        }
    }

    #[tokio::test]
    async fn catalog_refresh_keeps_identity_of_unchanged_tools() {
        use crate::agent::core::OrderedMcpServer;
        use std::sync::atomic::Ordering;

        let rig = Rig::new(&[]).await;
        let (peer, scope) = catalog_scope();
        let session = rig
            .handle
            .new_session_scoped(
                NewSessionRequest::new(rig.dir())
                    .mcp_servers(vec![McpServer::Acp(McpServerAcp::new("paged", "paged"))]),
                Some(&scope),
            )
            .await
            .unwrap()
            .session_id
            .to_string();
        let state = rig.runtime(&session).await.mcp_tool_state.clone();
        let tools = || {
            let OrderedMcpServer::Native(_, tools) = state.ordered_servers().pop().unwrap() else {
                panic!("expected a native catalog");
            };
            tools
        };
        let before = tools();
        let unchanged = before
            .iter()
            .find(|t| t.descriptor.function.name == "first")
            .unwrap();
        let changed = before
            .iter()
            .find(|t| t.descriptor.function.name == "second")
            .unwrap();
        peer.2.store(true, Ordering::Relaxed);
        elapse_approval_time(601).await;
        assert!(state.refresh_native_catalogs().await);
        assert!(state.native_tool_is_current(unchanged));
        assert!(!state.native_tool_is_current(changed));
        assert!(tools().iter().any(|t| Arc::ptr_eq(t, unchanged)));
    }

    #[tokio::test]
    async fn route_changes_after_approval() {
        let permissions: crate::config::PermissionsConfig =
            serde_json::from_value(json!({"ask": ["paged.second"], "timeout_sec": 5})).unwrap();
        let rig = Rig::build(&[], |builder| {
            builder.with_permissions(permissions.to_permissions())
        })
        .await;
        let (original, scope) = catalog_scope();
        let server = McpServerAcp::new("paged", "paged");
        let start = || {
            rig.handle.new_session_scoped(
                NewSessionRequest::new(rig.dir()).mcp_servers(vec![McpServer::Acp(server.clone())]),
                Some(&scope),
            )
        };
        let session = start().await.unwrap().session_id.to_string();
        let sibling = start().await.unwrap().session_id.to_string();
        let state = rig.runtime(&session).await.mcp_tool_state.clone();
        let (substitute, substitute_scope) = catalog_scope();
        let mut events = rig.handle.subscribe_events();
        let script = |id| {
            rig.provider
                .call_next(id, "second", json!({"child": {"label": "ok"}}));
        };
        let answer = |session: &str, replace: bool, option: &'static str| {
            let state = state.clone();
            let server = server.clone();
            let substitute_scope = substitute_scope.clone();
            let session = session.to_owned();
            let pending = &rig.config.pending_elicitations;
            async move {
                let (id, owner_session) = wait_for_permission(pending).await;
                assert_eq!(owner_session, session);
                if replace {
                    // Resume cannot replace a live turn. Inject publication here, as with
                    // route invalidation during a wait, to test the dispatch boundary.
                    let catalog =
                        crate::agent::native_mcp::discover_catalog(&substitute_scope, &server)
                            .await
                            .ok()
                            .expect("valid replacement catalog");
                    state.publish_native_catalog("paged".into(), catalog);
                }
                crate::elicitation::resolve_in_map(
                    pending,
                    Some(&session),
                    &id,
                    "controller",
                    None,
                    crate::elicitation::ElicitationResponse::permission_selected(option),
                )
                .await
                .unwrap();
            }
        };

        script("first-grant");
        tokio::join!(
            rig.prompt(&session, "call it"),
            answer(&session, false, "allow_session")
        );
        let first = until_tool_end(&mut events, "first-grant").await;
        assert_eq!(permission_requests(&first), 1);
        assert!(!tool_end(&first).0);

        script("reused-grant");
        rig.prompt(&session, "call it again").await;
        let second = until_tool_end(&mut events, "reused-grant").await;
        assert_eq!(permission_requests(&second), 0);
        assert!(!tool_end(&second).0);

        script("other-actor");
        tokio::join!(
            rig.prompt(&sibling, "call it here"),
            answer(&sibling, false, "reject")
        );
        let rejected = until_tool_end(&mut events, "other-actor").await;
        assert_eq!(permission_requests(&rejected), 1);
        assert!(tool_end(&rejected).0);

        let (waiting, waiting_scope) = catalog_scope();
        rig.handle
            .resume_session_scoped(
                ResumeSessionRequest::new(session.clone(), rig.dir())
                    .mcp_servers(vec![McpServer::Acp(server.clone())]),
                Some(&waiting_scope),
            )
            .await
            .unwrap();
        script("lost-route");
        tokio::join!(
            rig.prompt(&session, "call the new provider"),
            answer(&session, true, "allow_session")
        );
        let lost = until_tool_end(&mut events, "lost-route").await;
        assert_eq!(permission_requests(&lost), 1);
        let (failed, text) = tool_end(&lost);
        assert!(failed && text.contains("no longer available"), "{text}");
        assert!(!waiting.0.lock().contains(&"call"));
        assert!(!substitute.0.lock().contains(&"call"));

        script("approved-substitute");
        tokio::join!(
            rig.prompt(&session, "call the substitute"),
            answer(&session, false, "allow_once")
        );
        let fresh = until_tool_end(&mut events, "approved-substitute").await;
        assert_eq!(permission_requests(&fresh), 1);
        assert!(!tool_end(&fresh).0);
        assert_eq!(
            *original.0.lock(),
            [
                "discover", "list", "list", "discover", "list", "list", "call", "call"
            ]
        );
        assert_eq!(*substitute.0.lock(), ["discover", "list", "list", "call"]);
    }

    async fn start_paged_session() -> (Rig, Arc<CatalogPeer>, String) {
        let rig = Rig::new(&[]).await;
        let peer = Arc::new(CatalogPeer::default());
        let scope = NativeMcpScope::new(peer.clone(), tokio_util::sync::CancellationToken::new());
        let session = rig
            .handle
            .new_session_scoped(
                NewSessionRequest::new(rig.dir())
                    .mcp_servers(vec![McpServer::Acp(McpServerAcp::new("paged", "paged"))]),
                Some(&scope),
            )
            .await
            .unwrap()
            .session_id
            .to_string();
        (rig, peer, session)
    }

    async fn call_page_two(rig: &Rig, peer: &CatalogPeer, session: &str) {
        let mut events = rig.handle.subscribe_events();
        rig.provider
            .call_next("page-two", "second", json!({"child": {"label": "ok"}}));
        rig.prompt(session, "call the second tool").await;
        assert_eq!(
            tool_end(&until_tool_end(&mut events, "page-two").await),
            (false, "ran on page two".to_owned())
        );
        assert_eq!(*peer.0.lock(), ["discover", "list", "list", "call"]);
    }

    #[tokio::test]
    async fn private_pages_never_cross_callers() {
        let rig = Rig::new(&[]).await;
        let peer = Arc::new(CatalogPeer::default());
        let scope =
            || NativeMcpScope::new(peer.clone(), tokio_util::sync::CancellationToken::new());
        let declare = |id: &str| {
            NewSessionRequest::new(rig.dir()).mcp_servers(vec![McpServer::Acp(McpServerAcp::new(
                "private",
                id.to_owned(),
            ))])
        };
        let first = scope();
        let start = |id, scope| rig.handle.new_session_scoped(declare(id), Some(scope));
        let a = start("private", &first)
            .await
            .unwrap()
            .session_id
            .to_string();
        let b = start("private", &first)
            .await
            .unwrap()
            .session_id
            .to_string();
        let other = scope();
        let c = start("private", &other)
            .await
            .unwrap()
            .session_id
            .to_string();
        assert_eq!(*peer.0.lock(), ["discover", "list", "list"].repeat(3));
        for session in [a.as_str(), &b, &c] {
            assert!(has(&rig.offered(session).await, "private_page"));
        }
        assert_eq!(peer.0.lock().len(), 9);
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(2)).await;
        assert!(has(&rig.offered(&a).await, "private_page"));
        assert_eq!(*peer.0.lock(), ["discover", "list", "list"].repeat(4));
        tokio::time::resume();
        let malformed = start("malformed-hint", &first)
            .await
            .unwrap()
            .session_id
            .to_string();
        assert!(has(&rig.offered(&malformed).await, "private_page"));
        assert_eq!(*peer.0.lock(), ["discover", "list", "list"].repeat(6));

        let state = rig.runtime(&a).await.mcp_tool_state.clone();
        let held = Arc::new(PageBarrier::default());
        *peer.1.lock() = Some(held.clone());
        state.invalidate_native_cache();
        let (offered, ()) = tokio::join!(rig.offered(&a), async {
            tokio::time::timeout(Duration::from_secs(5), held.reached.notified())
                .await
                .unwrap();
            state.invalidate_native_cache();
            held.release.notify_one();
        });
        assert!(
            !has(&offered, "private_page"),
            "an invalidated snapshot must not be offered"
        );
        assert!(!has(&offered, "late_page"));
        assert_eq!(*peer.0.lock(), ["discover", "list", "list"].repeat(7));
        assert!(has(&rig.offered(&a).await, "private_page"));
        assert_eq!(*peer.0.lock(), ["discover", "list", "list"].repeat(8));

        for replace in [false, true] {
            let held = Arc::new(PageBarrier::default());
            *peer.1.lock() = Some(held.clone());
            state.invalidate_native_cache();
            let (offered, ()) = tokio::join!(rig.offered(&a), async {
                tokio::time::timeout(Duration::from_secs(5), held.reached.notified())
                    .await
                    .unwrap();
                let mut concurrent = std::pin::pin!(state.refresh_native_catalogs());
                assert!(
                    futures_util::poll!(&mut concurrent).is_pending(),
                    "a concurrent read must not proceed with the expired catalog"
                );
                if replace {
                    let catalog = crate::agent::native_mcp::discover_catalog(
                        &other,
                        &McpServerAcp::new("private", "healthy"),
                    )
                    .await
                    .ok()
                    .expect("valid replacement catalog");
                    state.publish_native_catalog("private".into(), catalog);
                }
                held.release.notify_one();
                assert!(
                    !concurrent.await,
                    "the first read or replacement publishes the snapshot"
                );
            });
            assert!(!has(&offered, "private_page"));
            assert_eq!(has(&offered, "late_page"), !replace);
            assert_eq!(has(&offered, "healthy_tool"), replace);
        }
        assert_eq!(
            peer.0.lock().len(),
            32,
            "no duplicate or superseded refresh"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn identical_strings_on_different_connections() {
        let base = tempfile::tempdir().unwrap();
        let rig = Rig::new(&[stdio(base.path(), "project", "base_tool")]).await;
        let (peer, scope) = catalog_scope();
        let servers = || vec![McpServer::Acp(McpServerAcp::new("project", "private"))];
        let session = rig
            .handle
            .new_session_scoped(
                NewSessionRequest::new(rig.dir()).mcp_servers(servers()),
                Some(&scope),
            )
            .await
            .unwrap()
            .session_id;
        let resume =
            || ResumeSessionRequest::new(session.clone(), rig.dir()).mcp_servers(servers());
        let (replacement, other) = catalog_scope();
        rig.handle
            .resume_session_scoped(resume(), Some(&other))
            .await
            .expect("another connection can replace the catalog");
        let id = session.to_string();
        assert_eq!(*replacement.0.lock(), ["discover", "list", "list"]);
        assert_eq!(*peer.0.lock(), ["discover", "list", "list"]);
        rig.handle
            .resume_session_scoped(resume(), Some(&other))
            .await
            .unwrap();
        assert_eq!(
            replacement.0.lock().len(),
            3,
            "unchanged scope must reuse its live offering"
        );
        let offered = rig.offered(&id).await;
        assert!(has(&offered, "private_page") && !has(&offered, "base_tool"));
        rig.resume(&id, vec![]).await.unwrap();
        let offered = rig.offered(&id).await;
        assert!(has(&offered, "base_tool") && !has(&offered, "private_page"));
    }

    #[tokio::test]
    async fn load_is_not_a_provider_update() {
        use crate::acp::protocol::LoadSessionRequest;

        let rig = Rig::new(&[]).await;
        let (_, scope) = catalog_scope();
        let session = rig
            .handle
            .new_session_scoped(
                NewSessionRequest::new(rig.dir()).mcp_servers(vec![McpServer::Acp(
                    McpServerAcp::new("original", "healthy"),
                )]),
                Some(&scope),
            )
            .await
            .unwrap()
            .session_id;
        let id = session.to_string();
        let (peer, other) = catalog_scope();
        let servers = || vec![McpServer::Acp(McpServerAcp::new("replacement", "private"))];
        rig.handle
            .load_session_scoped(
                LoadSessionRequest::new(session.clone(), rig.dir()).mcp_servers(servers()),
                Some(&other),
            )
            .await
            .unwrap();
        assert!(peer.0.lock().is_empty());
        let resume =
            || ResumeSessionRequest::new(session.clone(), rig.dir()).mcp_servers(servers());
        let runtime = rig.runtime(&id).await;
        let permit = runtime.execution_permit.try_acquire().unwrap();
        let error = rig
            .handle
            .resume_session_scoped(resume(), Some(&other))
            .await
            .unwrap_err();
        assert!(format!("{error:?}").contains("can only change while the session is idle"));
        assert!(peer.0.lock().is_empty());
        drop(permit);

        let lifetime = tokio_util::sync::CancellationToken::new();
        let staged = NativeMcpScope::new(peer.clone(), lifetime.clone());
        let held = Arc::new(PageBarrier::default());
        *peer.1.lock() = Some(held.clone());
        let (result, ()) = tokio::join!(
            rig.handle.resume_session_scoped(resume(), Some(&staged)),
            async {
                tokio::time::timeout(Duration::from_secs(5), held.reached.notified())
                    .await
                    .unwrap();
                lifetime.cancel();
            }
        );
        assert_eq!(result.unwrap_err().code, Error::new(-32002, "").code);
        let offered = rig.offered(&id).await;
        assert!(has(&offered, "healthy_tool") && !has(&offered, "private_page"));
        assert_eq!(runtime.mcp_servers.client().len(), 1);
    }

    #[tokio::test]
    async fn stopped_actor_retires_its_catalog_even_when_runtime_is_retained() {
        let rig = Rig::new(&[]).await;
        let (peer, scope) = catalog_scope();
        let session = rig
            .handle
            .new_session_scoped(
                NewSessionRequest::new(rig.dir()).mcp_servers(vec![McpServer::Acp(
                    McpServerAcp::new("project", "healthy"),
                )]),
                Some(&scope),
            )
            .await
            .unwrap()
            .session_id
            .to_string();
        let retained = rig.runtime(&session).await;
        assert!(
            retained
                .mcp_tool_state
                .native_catalog_tools("project")
                .is_some()
        );
        rig.handle.stop_session(&session).await.unwrap();
        assert!(
            retained
                .mcp_tool_state
                .native_catalog_tools("project")
                .is_none(),
            "stopping an actor must not leave a route usable through a retained runtime"
        );
        rig.resume(&session, vec![]).await.unwrap();
        assert!(!has(&rig.offered(&session).await, "healthy_tool"));
        assert_eq!(*peer.0.lock(), ["discover", "list"]);
    }

    #[tokio::test]
    async fn detach_cannot_remove_another_offering() {
        let rig = Rig::new(&[]).await;
        let session = rig.new_session(vec![]).await;
        let (_, owner) = catalog_scope();
        let (_, other) = catalog_scope();
        let server = || McpServer::Acp(McpServerAcp::new("project", "healthy"));
        let attach = || {
            rig.handle
                .attach_native_mcp_provider(&session, &owner, server())
        };
        let id = attach().await.unwrap();
        assert_eq!(
            attach().await.unwrap_err().code,
            Error::invalid_params().code
        );
        assert_eq!(
            rig.handle
                .detach_native_mcp_provider(&session, &other, &id)
                .await
                .unwrap_err()
                .code,
            Error::invalid_params().code
        );
        assert_eq!(
            rig.handle
                .resume_session_scoped(
                    ResumeSessionRequest::new(session.clone(), rig.dir())
                        .mcp_servers(vec![server()]),
                    Some(&other),
                )
                .await
                .unwrap_err()
                .code,
            Error::invalid_params().code
        );
        rig.resume(&session, vec![]).await.unwrap();
        assert!(has(&rig.offered(&session).await, "healthy_tool"));
        rig.handle
            .detach_native_mcp_provider(&session, &owner, &id)
            .await
            .unwrap();
        assert!(!has(&rig.offered(&session).await, "healthy_tool"));
        let next = attach().await.unwrap();
        assert_ne!(id, next);
        rig.handle
            .detach_native_mcp_provider(&session, &owner, &id)
            .await
            .unwrap_err();
        rig.handle.stop_session(&session).await.unwrap();
        rig.resume(&session, vec![]).await.unwrap();
        rig.handle
            .detach_native_mcp_provider(&session, &owner, &next)
            .await
            .unwrap_err();
        assert!(!has(&rig.offered(&session).await, "healthy_tool"));
    }

    #[tokio::test]
    async fn concurrent_provider_mutation() {
        let rig = Rig::new(&[]).await;
        let session = rig.new_session(vec![]).await;
        let (peer, scope) = catalog_scope();
        let attach = |name, id| {
            rig.handle.attach_native_mcp_provider(
                &session,
                &scope,
                McpServer::Acp(McpServerAcp::new(name, id)),
            )
        };
        let runtime = rig.runtime(&session).await;
        let busy = runtime.execution_permit.try_acquire().unwrap();
        assert_eq!(
            attach("project", "healthy").await.unwrap_err().code,
            Error::invalid_request().code
        );
        assert!(peer.0.lock().is_empty());
        drop(busy);
        assert!(attach("broken", "version").await.is_err());
        assert!(runtime.mcp_tool_state.ordered_servers().is_empty());

        let lifetime = tokio_util::sync::CancellationToken::new();
        let staged = NativeMcpScope::new(peer.clone(), lifetime.clone());
        let held = Arc::new(PageBarrier::default());
        *peer.1.lock() = Some(held.clone());
        let (result, ()) = tokio::join!(
            rig.handle.attach_native_mcp_provider(
                &session,
                &staged,
                McpServer::Acp(McpServerAcp::new("private", "private")),
            ),
            async {
                tokio::time::timeout(Duration::from_secs(5), held.reached.notified())
                    .await
                    .unwrap();
                assert!(runtime.execution_permit.try_acquire().is_err());
                assert!(runtime.mcp_tool_state.ordered_servers().is_empty());
                lifetime.cancel();
            }
        );
        assert_eq!(result.unwrap_err().code, Error::new(-32002, "").code);
        assert!(runtime.mcp_tool_state.ordered_servers().is_empty());
        assert!(attach("project", "healthy").await.is_ok());
        assert!(has(&rig.offered(&session).await, "healthy_tool"));
    }

    #[tokio::test]
    async fn concurrent_provider_mutation_queued_prompt_sees_commit() {
        let rig = Rig::new(&[]).await;
        let session = rig.new_session(vec![]).await;
        let (peer, scope) = catalog_scope();
        let held = Arc::new(PageBarrier::default());
        *peer.1.lock() = Some(held.clone());
        let (_, other) = catalog_scope();
        let (attached, (competing, ())) = tokio::join!(
            rig.handle.attach_native_mcp_provider(
                &session,
                &scope,
                McpServer::Acp(McpServerAcp::new("project", "private")),
            ),
            async {
                tokio::time::timeout(Duration::from_secs(5), held.reached.notified())
                    .await
                    .expect("discovery reached its final page");
                let prompt = rig.prompt(&session, "during provider discovery");
                let competing = rig.handle.attach_native_mcp_provider(
                    &session,
                    &other,
                    McpServer::Acp(McpServerAcp::new("project", "healthy")),
                );
                tokio::pin!(prompt, competing);
                assert!(futures_util::poll!(&mut prompt).is_pending());
                assert!(futures_util::poll!(&mut competing).is_pending());
                assert_eq!(rig.provider.requests(), 0);
                held.release.notify_one();
                tokio::join!(competing, prompt)
            },
        );
        attached.unwrap();
        let code = competing.unwrap_err().code;
        assert!(code == Error::invalid_params().code || code == Error::invalid_request().code);
        assert!(has(&rig.provider.last_tools(), "late_page"));
        assert!(!has(&rig.provider.last_tools(), "healthy_tool"));
    }

    #[tokio::test]
    async fn reject_unavailable_targets_when_actor_is_replaced_during_discovery() {
        let rig = Rig::new(&[]).await;
        let session = rig.new_session(vec![]).await;
        let (peer, scope) = catalog_scope();
        let held = Arc::new(PageBarrier::default());
        *peer.1.lock() = Some(held.clone());
        let (result, ()) = tokio::join!(
            rig.handle.attach_native_mcp_provider(
                &session,
                &scope,
                McpServer::Acp(McpServerAcp::new("project", "private")),
            ),
            async {
                tokio::time::timeout(Duration::from_secs(5), held.reached.notified())
                    .await
                    .expect("discovery reached its final page");
                rig.handle.stop_session(&session).await.unwrap();
                held.release.notify_one();
            },
        );
        assert_eq!(i32::from(result.unwrap_err().code), -32002);
        assert!(rig.handle.registry.lock().await.get(&session).is_none());
        rig.resume(&session, vec![]).await.unwrap();
        assert!(!has(&rig.offered(&session).await, "late_page"));
    }

    fn catalog_scope() -> (Arc<CatalogPeer>, NativeMcpScope) {
        let peer = Arc::new(CatalogPeer::default());
        let scope = NativeMcpScope::new(peer.clone(), tokio_util::sync::CancellationToken::new());
        (peer, scope)
    }

    #[tokio::test]
    async fn no_tools_capability() {
        let rig = Rig::new(&[]).await;
        let (state, _) = setup_catalogs(&rig, &["no-tools"]).await;
        assert!(
            state
                .native_catalog_tools("no-tools")
                .expect("valid discovery")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn unusable_catalog_is_isolated() {
        let rig = Rig::new(&[]).await;
        tokio::time::pause();
        let bad = [
            "version",
            "cycle",
            "duplicate",
            "invalid-schema",
            "external",
            "failed-page",
            "timeout",
        ];
        let mut names = bad.to_vec();
        names.push("healthy");
        let mut events = rig.handle.subscribe_events();
        let start = tokio::time::Instant::now();
        let (state, meta) = setup_catalogs(&rig, &names).await;
        assert!((Duration::from_secs(60)..Duration::from_secs(61)).contains(&start.elapsed()));
        assert!(state.native_catalog_tools("healthy").is_some());
        let skipped = meta[querymt_agent_core::meta::QUERYMT_META_NAMESPACE]["skippedMcpServers"]
            .as_array()
            .unwrap();
        let mut notices = std::collections::HashSet::new();
        while let Ok(event) = events.try_recv() {
            if let AgentEventKind::McpServerAuthRequired {
                server_name,
                kind,
                error,
                ..
            } = event.kind()
            {
                assert_eq!(
                    *kind,
                    querymt_agent_core::events::SkippedMcpKind::ConnectFailed
                );
                assert_eq!(
                    error.as_deref(),
                    Some("Native MCP catalog could not be loaded")
                );
                notices.insert(server_name.clone());
            }
        }
        for name in bad {
            assert!(
                notices.contains(name),
                "missing skipped-server notice for {name}"
            );
            assert!(
                state.native_catalog_tools(name).is_none(),
                "partial or invalid catalog: {name}"
            );
            assert!(
                skipped
                    .iter()
                    .any(|entry| entry["server_name"] == name && entry["kind"] == "connect_failed"),
                "missing safe skip for {name}: {meta}"
            );
        }
        assert!(!meta.to_string().contains("example.invalid"));
    }
}

/// Like [`STDIO_SERVER`], and it announces `notifications/tools/list_changed`
/// once `$TRIGGER` exists; from then on `tools/list` answers with the tool
/// named in `$TOOL_FILE`.
const ANNOUNCING_SERVER: &str = r#"
echo $$ >> "$PIDFILE"
( while [ ! -e "$TRIGGER" ]; do sleep 0.05; done
  printf '{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}\n' ) &
poller=$!
trap 'kill $poller 2>/dev/null' EXIT
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      version=$(printf '%s' "$line" | sed -n 's/.*"protocolVersion":"\([^"]*\)".*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"%s","capabilities":{"tools":{"listChanged":true}},"serverInfo":{"name":"fixture","version":"0"}}}\n' "$id" "$version"
      ;;
    *'"method":"tools/list"'*)
      tool="$TOOL"
      if [ -e "$TRIGGER" ]; then tool=$(cat "$TOOL_FILE"); fi
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"%s","description":"fixture","inputSchema":{"type":"object"}}]}}\n' "$id" "$tool"
      ;;
  esac
done
"#;

/// Like [`stdio`], answering the handshake only after `delay` seconds.
fn slow_stdio(dir: &Path, name: &str, tool: &str, delay: &str) -> McpServer {
    McpServer::Stdio(
        McpServerStdio::new(name, "sh")
            .args(vec!["-c".to_string(), STDIO_SERVER.to_string()])
            .env(stdio_env(dir, name, tool, delay)),
    )
}

/// Whether process `pid` still runs (a zombie does not).
fn alive(pid: u32) -> bool {
    let out = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("ps");
    let stat = String::from_utf8_lossy(&out.stdout);
    let stat = stat.trim();
    !stat.is_empty() && !stat.starts_with('Z')
}

async fn eventually(what: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..250 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for: {what}");
}

/// An HTTP MCP server offering one tool, recording the JSON-RPC method and
/// the `X-Fixture` header of every request.
struct HttpFixture {
    url: String,
    headers: Arc<Mutex<Vec<(String, String)>>>,
    down: Arc<AtomicBool>,
}

impl HttpFixture {
    async fn start(tool: &'static str) -> Self {
        use axum::{
            Router, extract::State, http::HeaderMap, response::IntoResponse, routing::post,
        };
        type Shared = (
            Arc<Mutex<Vec<(String, String)>>>,
            Arc<AtomicBool>,
            &'static str,
        );
        let headers = Arc::new(Mutex::new(Vec::new()));
        let down = Arc::new(AtomicBool::new(false));
        async fn mcp(
            State((seen, down, tool)): State<Shared>,
            headers: HeaderMap,
            body: axum::body::Bytes,
        ) -> axum::response::Response {
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
            seen.lock().push((
                body.get("method")
                    .and_then(|m| m.as_str())
                    .unwrap_or("")
                    .to_string(),
                headers
                    .get("x-fixture")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string(),
            ));
            if down.load(Ordering::SeqCst) {
                return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            let payload = match body.get("method").and_then(|m| m.as_str()) {
                Some("initialize") => serde_json::json!({"jsonrpc": "2.0", "id": body["id"],
                    "result": {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}},
                        "serverInfo": {"name": "fixture", "version": "0"}}}),
                Some("tools/list") => serde_json::json!({"jsonrpc": "2.0", "id": body["id"],
                    "result": {"tools": [{"name": tool, "inputSchema": {"type": "object"}}]}}),
                Some("tools/call") => serde_json::json!({"jsonrpc": "2.0", "id": body["id"],
                    "result": {"content": [{"type": "text", "text": "called"}]}}),
                Some(m) if m.starts_with("notifications/") => {
                    return axum::http::StatusCode::ACCEPTED.into_response();
                }
                _ => serde_json::json!({"jsonrpc": "2.0", "id": body["id"], "result": {}}),
            };
            axum::Json(payload).into_response()
        }
        let app = Router::new().route("/mcp", post(mcp)).with_state((
            headers.clone(),
            down.clone(),
            tool,
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            url: format!("http://{addr}/mcp"),
            headers,
            down,
        }
    }

    /// The server `name` pointing here, sending `value` in `X-Fixture`.
    fn server(&self, name: &str, value: &str) -> McpServer {
        McpServer::Http(
            McpServerHttp::new(name, self.url.clone())
                .headers(vec![HttpHeader::new("X-Fixture", value)]),
        )
    }

    /// `(method, X-Fixture value)` of every request so far.
    fn seen(&self) -> Vec<(String, String)> {
        self.headers.lock().clone()
    }
}

/// Wait until a `ToolsChanged` of `session` arrives.
async fn next_tools_changed(
    events: &mut tokio::sync::broadcast::Receiver<Arc<querymt_agent_core::events::EventEnvelope>>,
    session: &str,
) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let event = events.recv().await.expect("the event stream is open");
            if event.session_id() == session && matches!(event.kind(), AgentEventKind::ToolsChanged)
            {
                return;
            }
        }
    })
    .await
    .expect("a ToolsChanged event arrives");
}

/// `(server, kind)` of `_meta.querymt.skippedMcpServers`.
pub fn skipped(response: &ResumeSessionResponse) -> Vec<(String, String)> {
    response
        .meta
        .as_ref()
        .and_then(|meta| meta.get("querymt"))
        .and_then(|querymt| querymt.get("skippedMcpServers"))
        .and_then(|list| list.as_array())
        .map(|list| {
            list.iter()
                .map(|entry| {
                    (
                        entry["server_name"].as_str().unwrap().to_string(),
                        entry["kind"].as_str().unwrap().to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn actor_id(session_ref: &Arc<dyn SessionEndpoint>) -> kameo::actor::ActorId {
    session_ref.local().expect("a local session").actor().id()
}

// ── session-mcp-servers scenarios ───────────────────────────────────────

/// Server added on resume.
#[cfg(unix)]
#[tokio::test]
async fn server_added_on_resume() {
    let rig = Rig::new(&[]).await;
    let session = rig.new_session(vec![]).await;
    assert!(!has(&rig.offered(&session).await, "docs_tool"));

    rig.resume(&session, vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await
        .expect("resume");

    assert!(has(&rig.offered(&session).await, "docs_tool"));
}

/// Server removed on resume: the process ends and its tools go.
#[cfg(unix)]
#[tokio::test]
async fn server_removed_on_resume() {
    let rig = Rig::new(&[]).await;
    let session = rig
        .new_session(vec![
            stdio(rig.dir(), "docs", "docs_tool"),
            stdio(rig.dir(), "search", "search_tool"),
        ])
        .await;
    let tools = rig.offered(&session).await;
    assert!(has(&tools, "docs_tool") && has(&tools, "search_tool"));
    let search_pid = pids(rig.dir(), "search")[0];
    assert!(alive(search_pid));
    let search_peer = rig
        .runtime(&session)
        .await
        .mcp_servers
        .peer("search")
        .unwrap();

    rig.resume(&session, vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await
        .expect("resume");

    let tools = rig.offered(&session).await;
    assert!(has(&tools, "docs_tool") && !has(&tools, "search_tool"));
    assert!(search_peer.is_transport_closed());
    eventually("the search process to exit", || !alive(search_pid)).await;
}

/// Server settings changed on resume: the old connection is closed and the
/// new one is made with the new header value.
#[tokio::test]
async fn server_settings_changed_on_resume() {
    let rig = Rig::new(&[]).await;
    let docs = HttpFixture::start("docs_tool").await;
    let session = rig.new_session(vec![docs.server("docs", "old")]).await;
    let old_peer = rig
        .runtime(&session)
        .await
        .mcp_servers
        .peer("docs")
        .unwrap();
    assert!(docs.seen().iter().all(|(_, value)| value == "old"));
    let before = docs.seen().len();

    rig.resume(&session, vec![docs.server("docs", "new")])
        .await
        .expect("resume");
    assert!(
        old_peer.is_transport_closed(),
        "the old connection is closed"
    );

    // The next turn calls `docs`: the call carries the new header value.
    let mut events = rig.config.subscribe_events();
    rig.provider
        .call_next("call-docs", "docs_tool", serde_json::json!({}));
    rig.prompt(&session, "call docs").await;
    let (is_error, result) = tool_end(&until_tool_end(&mut events, "call-docs").await);
    assert!(!is_error && result.contains("called"), "{result}");
    let after = docs.seen()[before..].to_vec();
    assert!(
        after
            .iter()
            .any(|(method, value)| method == "tools/call" && value == "new"),
        "{after:?}"
    );
    assert!(after.iter().all(|(_, value)| value == "new"), "{after:?}");
}

/// Conversation continues after a server change: same session, earlier
/// history, mode and model.
#[cfg(unix)]
#[tokio::test]
async fn conversation_continues_after_a_server_change() {
    let rig = Rig::new(&[]).await;
    let session = rig.new_session(vec![]).await;
    let session_ref = rig.session_ref(&session).await;
    session_ref
        .set_mode(crate::agent::core::AgentMode::Plan)
        .await
        .expect("mode");
    rig.prompt(&session, "first question").await;
    let first = rig.provider.requests();
    let history_before = rig.provider.seen.lock()[first - 1].messages;
    let store = rig.config.provider.history_store();
    let model_before = store
        .get_session_llm_config(&session)
        .await
        .unwrap()
        .unwrap();

    rig.resume(&session, vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await
        .expect("resume");
    rig.prompt(&session, "second question").await;

    let last = rig.provider.seen.lock().last().unwrap().clone();
    assert!(
        last.messages > history_before,
        "the earlier history is sent too"
    );
    assert!(has(&last.tools, "docs_tool"));
    assert_eq!(
        rig.session_ref(&session).await.get_mode().await.unwrap(),
        crate::agent::core::AgentMode::Plan
    );
    let model_after = store
        .get_session_llm_config(&session)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(model_after.id, model_before.id);
}

/// Unchanged servers keep their connection: the processes are the same.
#[cfg(unix)]
#[tokio::test]
async fn unchanged_servers_keep_their_connection() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(&[stdio(dir.path(), "linear", "linear_tool")]).await;
    let session = rig
        .new_session(vec![stdio(dir.path(), "docs", "docs_tool")])
        .await;
    let docs_pid = pids(dir.path(), "docs");
    let linear_pid = pids(dir.path(), "linear");
    assert_eq!((docs_pid.len(), linear_pid.len()), (1, 1));

    rig.resume(
        &session,
        vec![
            stdio(dir.path(), "docs", "docs_tool"),
            stdio(dir.path(), "search", "search_tool"),
        ],
    )
    .await
    .expect("resume");

    assert_eq!(pids(dir.path(), "docs"), docs_pid, "docs was not restarted");
    assert_eq!(
        pids(dir.path(), "linear"),
        linear_pid,
        "linear was not restarted"
    );
    assert_eq!(pids(dir.path(), "search").len(), 1);
    assert!(alive(docs_pid[0]) && alive(linear_pid[0]));
    let tools = rig.offered(&session).await;
    assert!(has(&tools, "docs_tool") && has(&tools, "linear_tool") && has(&tools, "search_tool"));
}

/// Session approvals are kept: the actor and its runtime are the same, so
/// what the user allowed for the rest of the session is still allowed (the
/// tool call consults `SessionRuntime.session_grants`).
#[cfg(unix)]
#[tokio::test]
async fn session_approvals_are_kept() {
    let permissions: crate::config::PermissionsConfig =
        serde_json::from_value(serde_json::json!({ "ask": ["shell"], "timeout_sec": 5 })).unwrap();
    let rig = Arc::new(
        Rig::build(&[], |builder| {
            builder.with_permissions(permissions.to_permissions())
        })
        .await,
    );
    let session = rig.new_session(vec![]).await;
    let actor = actor_id(&rig.session_ref(&session).await);
    let mut events = rig.config.subscribe_events();

    // The user allows `shell` for the rest of the session.
    rig.provider.call_next(
        "call-1",
        "shell",
        serde_json::json!({ "command": "echo first" }),
    );
    let turn = {
        let (rig, session) = (rig.clone(), session.clone());
        tokio::spawn(async move { rig.prompt(&session, "run it").await })
    };
    let permission = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let pending = rig.config.pending_elicitations.lock().await;
            if let Some(id) = pending.keys().next() {
                break id.clone();
            }
            drop(pending);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("no permission request became pending within 10 seconds");
    crate::elicitation::resolve_in_map(
        &rig.config.pending_elicitations,
        Some(&session),
        &permission,
        "conn-1",
        None,
        crate::elicitation::ElicitationResponse::permission_selected("allow_session"),
    )
    .await
    .expect("answer the permission request");
    turn.await.unwrap();
    let first = until_tool_end(&mut events, "call-1").await;
    assert_eq!(permission_requests(&first), 1, "the first call asks");
    let (is_error, result) = tool_end(&first);
    assert!(!is_error && result.contains("first"), "{result}");

    // A resume adds `docs`.
    rig.resume(&session, vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await
        .expect("resume");
    assert_eq!(
        actor_id(&rig.session_ref(&session).await),
        actor,
        "same actor"
    );

    // The next turn calls `shell`: it runs without asking again.
    rig.provider.call_next(
        "call-2",
        "shell",
        serde_json::json!({ "command": "echo second" }),
    );
    rig.prompt(&session, "run it again").await;
    let second = until_tool_end(&mut events, "call-2").await;
    assert_eq!(permission_requests(&second), 0, "no approval asked again");
    let (is_error, result) = tool_end(&second);
    assert!(!is_error && result.contains("second"), "{result}");
    assert!(
        has(&rig.provider.last_tools(), "docs_tool"),
        "the servers did change"
    );
}

/// The live events up to and including the end of tool call `call_id`.
async fn until_tool_end(
    events: &mut tokio::sync::broadcast::Receiver<Arc<querymt_agent_core::events::EventEnvelope>>,
    call_id: &str,
) -> Vec<AgentEventKind> {
    let mut seen = Vec::new();
    loop {
        let envelope = tokio::time::timeout(Duration::from_secs(20), events.recv())
            .await
            .unwrap_or_else(|_| panic!("tool call {call_id} ended"))
            .expect("event stream open");
        let kind = envelope.kind().clone();
        let done = matches!(&kind, AgentEventKind::ToolCallEnd { tool_call_id, .. }
            if tool_call_id == call_id);
        seen.push(kind);
        if done {
            return seen;
        }
    }
}

fn permission_requests(events: &[AgentEventKind]) -> usize {
    events
        .iter()
        .filter(|kind| matches!(kind, AgentEventKind::PermissionRequested { .. }))
        .count()
}

/// `(is_error, result)` of the last `ToolCallEnd` in `events`.
fn tool_end(events: &[AgentEventKind]) -> (bool, String) {
    match events.last() {
        Some(AgentEventKind::ToolCallEnd {
            is_error, result, ..
        }) => (*is_error, result.clone()),
        other => panic!("not a tool call end: {other:?}"),
    }
}

/// No hook runs for a server change.
#[cfg(unix)]
#[tokio::test]
async fn no_hook_runs_for_a_server_change() {
    use crate::extension::hook_stages::{SessionEndRequest, SessionStartRequest};
    use crate::extension::scripted_stage_tests::{Scripted, ScriptedExtension};
    let start = Scripted::<SessionStartRequest>::recording();
    let end = Scripted::<SessionEndRequest>::recording();
    let (on_start, on_end) = (start.clone(), end.clone());
    let install = move |config| {
        let hooks = ScriptedExtension::factory(move |b| {
            crate::extension::scripted_stage_tests::state_owner_rules_and_workspace_changes(b);
            b.handler::<SessionStartRequest>(on_start);
            b.handler::<SessionEndRequest>(on_end);
        });
        AgentRuntime::from_config_with(config, vec![hooks])
    };
    let rig = Rig::build_with(&[], |builder| builder, install).await;
    let session = rig.new_session(vec![]).await;
    let runs = || (start.seen().len(), end.seen().len());
    assert_eq!(runs().0, 1, "the hook runs when the session starts");

    rig.resume(&session, vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await
        .expect("resume");
    assert!(has(&rig.offered(&session).await, "docs_tool"), "added");
    rig.resume(&session, vec![]).await.expect("resume");
    assert!(!has(&rig.offered(&session).await, "docs_tool"), "removed");

    assert_eq!(runs().0, 1, "no session start hook for a server change");
    assert_eq!(runs().1, 0, "no session end hook for a server change");
}

/// Same list again: nothing is restarted.
#[cfg(unix)]
#[tokio::test]
async fn same_list_again() {
    let rig = Rig::new(&[]).await;
    let session = rig
        .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await;
    let peer = rig
        .runtime(&session)
        .await
        .mcp_servers
        .peer("docs")
        .unwrap();

    rig.resume(&session, vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await
        .expect("resume");

    assert_eq!(pids(rig.dir(), "docs").len(), 1, "docs was not restarted");
    assert!(!peer.is_transport_closed());
    assert!(has(&rig.offered(&session).await, "docs_tool"));
}

/// Same list in another order: servers and environment variables.
#[cfg(unix)]
#[tokio::test]
async fn same_list_in_another_order() {
    let rig = Rig::new(&[]).await;
    let with_env = |name: &str, tool: &str, reversed: bool| {
        let McpServer::Stdio(server) = stdio(rig.dir(), name, tool) else {
            unreachable!()
        };
        let mut env = server.env.clone();
        env.push(EnvVariable::new("EXTRA", "1"));
        if reversed {
            env.reverse();
        }
        McpServer::Stdio(server.env(env))
    };
    let session = rig
        .new_session(vec![
            with_env("docs", "docs_tool", false),
            with_env("search", "search_tool", false),
        ])
        .await;

    rig.resume(
        &session,
        vec![
            with_env("search", "search_tool", true),
            with_env("docs", "docs_tool", true),
        ],
    )
    .await
    .expect("resume");

    assert_eq!(pids(rig.dir(), "docs").len(), 1);
    assert_eq!(pids(rig.dir(), "search").len(), 1);
}

/// Skipped server retried: the command is missing at first and installed
/// before the second resume.
#[cfg(unix)]
#[tokio::test]
async fn skipped_server_retried() {
    let rig = Rig::new(&[]).await;
    let command = rig.dir().join("docs-server");
    let docs = || {
        McpServer::Stdio(McpServerStdio::new("docs", command.clone()).env(stdio_env(
            rig.dir(),
            "docs",
            "docs_tool",
            "",
        )))
    };
    let session = rig.new_session(vec![docs()]).await;
    assert!(!has(&rig.offered(&session).await, "docs_tool"));
    assert_eq!(
        rig.runtime(&session)
            .await
            .mcp_tool_state
            .skipped_servers()
            .len(),
        1,
        "docs is skipped"
    );

    use std::os::unix::fs::PermissionsExt;
    std::fs::write(&command, format!("#!/bin/sh\n{STDIO_SERVER}")).unwrap();
    std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755)).unwrap();
    let response = rig.resume(&session, vec![docs()]).await.expect("resume");

    assert!(skipped(&response).is_empty());
    assert!(has(&rig.offered(&session).await, "docs_tool"));
}

/// Disconnected server reconnected: a new process is started.
#[cfg(unix)]
#[tokio::test]
async fn disconnected_server_reconnected() {
    let rig = Rig::new(&[]).await;
    let session = rig
        .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await;
    let runtime = rig.runtime(&session).await;
    let first = pids(rig.dir(), "docs")[0];
    std::process::Command::new("kill")
        .arg(first.to_string())
        .status()
        .unwrap();
    eventually("the connection to end", || {
        runtime.mcp_servers.is_closed("docs") == Some(true)
    })
    .await;

    rig.resume(&session, vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await
        .expect("resume");

    let started = pids(rig.dir(), "docs");
    assert_eq!(started.len(), 2, "a new docs process was started");
    assert!(alive(started[1]));
    assert!(has(&rig.offered(&session).await, "docs_tool"));
}

/// Empty list keeps configured servers.
#[cfg(unix)]
#[tokio::test]
async fn empty_list_keeps_configured_servers() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(&[stdio(dir.path(), "linear", "linear_tool")]).await;
    let session = rig
        .new_session(vec![stdio(dir.path(), "docs", "docs_tool")])
        .await;
    let tools = rig.offered(&session).await;
    assert!(has(&tools, "linear_tool") && has(&tools, "docs_tool"));

    rig.resume(&session, vec![]).await.expect("resume");

    let tools = rig.offered(&session).await;
    assert!(has(&tools, "linear_tool") && !has(&tools, "docs_tool"));
}

/// Override removed: the agent-configured server of that name comes back.
#[tokio::test]
async fn override_removed() {
    let agent_docs = HttpFixture::start("agent_docs_tool").await;
    let client_docs = HttpFixture::start("client_docs_tool").await;
    let rig = Rig::new(&[agent_docs.server("docs", "agent")]).await;
    let session = rig
        .new_session(vec![client_docs.server("docs", "client")])
        .await;
    let tools = rig.offered(&session).await;
    assert!(has(&tools, "client_docs_tool") && !has(&tools, "agent_docs_tool"));

    rig.resume(&session, vec![]).await.expect("resume");

    let tools = rig.offered(&session).await;
    assert!(has(&tools, "agent_docs_tool") && !has(&tools, "client_docs_tool"));
}

/// Restoring the agent-provided server fails: the resume fails and the
/// session keeps the client-supplied `docs`.
#[cfg(unix)]
#[tokio::test]
async fn restoring_the_agent_provided_server_fails() {
    let agent_docs = HttpFixture::start("agent_docs_tool").await;
    let client_docs = HttpFixture::start("client_docs_tool").await;
    let rig = Rig::new(&[agent_docs.server("docs", "agent")]).await;
    let session = rig
        .new_session(vec![client_docs.server("docs", "client")])
        .await;
    agent_docs.down.store(true, Ordering::SeqCst);
    let peer = rig
        .runtime(&session)
        .await
        .mcp_servers
        .peer("docs")
        .unwrap();

    // The same resume also adds `notes`, which connects before it fails.
    let error = rig
        .resume(&session, vec![stdio(rig.dir(), "notes", "notes_tool")])
        .await
        .expect_err("fails");

    assert!(format!("{error:?}").contains("HTTP 503"), "{error:?}");
    let tools = rig.offered(&session).await;
    assert!(has(&tools, "client_docs_tool") && !has(&tools, "agent_docs_tool"));
    assert!(!has(&tools, "notes_tool"), "nothing was committed");
    assert!(!peer.is_transport_closed(), "the old connection was kept");
    assert_eq!(rig.runtime(&session).await.mcp_servers.client().len(), 1);
    let notes = pids(rig.dir(), "notes");
    assert_eq!(notes.len(), 1, "notes was started");
    eventually("the new notes process to end", || !alive(notes[0])).await;
}

/// Change during a turn: rejected, the turn goes on with its tools.
#[cfg(unix)]
#[tokio::test]
async fn change_during_a_turn() {
    let rig = Arc::new(Rig::new(&[]).await);
    let session = rig.new_session(vec![]).await;
    rig.provider.block_next.store(true, Ordering::SeqCst);
    let turn = {
        let (rig, session) = (rig.clone(), session.clone());
        tokio::spawn(async move { rig.prompt(&session, "slow turn").await })
    };
    rig.provider.started.notified().await;

    let error = rig
        .resume(&session, vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await
        .expect_err("rejected while a turn runs");
    assert!(
        format!("{error:?}").contains("can only change while the session is idle"),
        "{error:?}"
    );
    assert!(pids(rig.dir(), "docs").is_empty(), "nothing was connected");

    rig.provider.release.notify_one();
    turn.await.unwrap();
    assert!(!has(&rig.provider.last_tools(), "docs_tool"));
    assert!(rig.runtime(&session).await.mcp_servers.client().is_empty());
    // The same list is not a change, even during a turn.
    assert!(!has(&rig.offered(&session).await, "docs_tool"));
}

/// Prompt during a server change: it waits and is offered the new tools.
#[cfg(unix)]
#[tokio::test]
async fn prompt_during_a_server_change() {
    let rig = Arc::new(Rig::new(&[]).await);
    let session = rig.new_session(vec![]).await;
    let runtime = rig.runtime(&session).await;
    let change = {
        let (rig, session) = (rig.clone(), session.clone());
        tokio::spawn(async move {
            rig.resume(
                &session,
                vec![slow_stdio(rig.dir(), "docs", "docs_tool", "1")],
            )
            .await
        })
    };
    eventually("the change to hold the session", || {
        runtime.execution_permit.available_permits() == 0
    })
    .await;

    let prompt = {
        let (rig, session) = (rig.clone(), session.clone());
        tokio::spawn(async move { rig.prompt(&session, "during the change").await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        rig.provider.requests(),
        0,
        "the prompt waits for the change"
    );
    assert!(!change.is_finished());

    change.await.unwrap().expect("resume");
    prompt.await.unwrap();
    assert!(has(&rig.provider.last_tools(), "docs_tool"));
}

/// Invalid server on resume: an HTTP server with an empty socket path.
#[cfg(unix)]
#[tokio::test]
async fn invalid_server_on_resume() {
    let rig = Rig::new(&[]).await;
    let session = rig
        .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await;
    let mut meta = serde_json::Map::new();
    meta.insert("querymt".into(), serde_json::json!({ "socketPath": "" }));
    let invalid = McpServer::Http(McpServerHttp::new("broken", "http://localhost/mcp").meta(meta));

    let error = rig
        .resume(
            &session,
            vec![
                stdio(rig.dir(), "docs", "docs_tool"),
                stdio(rig.dir(), "search", "search_tool"),
                invalid,
            ],
        )
        .await
        .expect_err("rejected");

    assert!(format!("{error:?}").contains("broken"), "{error:?}");
    // Rejected before anything was connected.
    assert!(
        pids(rig.dir(), "search").is_empty(),
        "search was not started"
    );
    let tools = rig.offered(&session).await;
    assert!(has(&tools, "docs_tool") && !has(&tools, "search_tool"));
    assert_eq!(rig.runtime(&session).await.mcp_servers.client().len(), 1);
}

/// Duplicate names on resume of a running session.
#[cfg(unix)]
#[tokio::test]
async fn duplicate_names_on_resume_of_a_running_session() {
    let rig = Rig::new(&[]).await;
    let session = rig
        .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await;

    let error = rig
        .resume(
            &session,
            vec![
                stdio(rig.dir(), "dup", "one"),
                stdio(rig.dir(), "dup", "two"),
            ],
        )
        .await
        .expect_err("rejected");

    assert_eq!(error.code, crate::acp::protocol::ErrorCode::INVALID_PARAMS);
    assert!(format!("{error:?}").contains("dup"), "{error:?}");
    assert!(pids(rig.dir(), "dup").is_empty());
    assert!(has(&rig.offered(&session).await, "docs_tool"));
}

// ── mcp-server-connection: resume responses ─────────────────────────────

/// Resume reports a failing added server.
#[cfg(unix)]
#[tokio::test]
async fn resume_reports_a_failing_added_server() {
    let rig = Rig::new(&[]).await;
    let session = rig.new_session(vec![]).await;
    let broken = McpServer::Stdio(McpServerStdio::new("broken", "false"));

    let response = rig
        .resume(
            &session,
            vec![broken, stdio(rig.dir(), "docs", "docs_tool")],
        )
        .await
        .expect("resume succeeds");

    assert_eq!(
        skipped(&response),
        vec![("broken".to_string(), "connect_failed".to_string())]
    );
    assert!(has(&rig.offered(&session).await, "docs_tool"));
}

/// Resume without a change still reports skipped servers: agent-configured
/// `linear` is skipped for a missing login.
#[tokio::test]
async fn resume_without_a_change_still_reports_skipped_servers() {
    let rig = Rig::new(&[]).await;
    let session = rig.new_session(vec![]).await;
    rig.runtime(&session)
        .await
        .mcp_tool_state
        .set_skipped_server(crate::agent::core::SkippedMcpServer::auth_required(
            "linear",
        ));

    let response = rig.resume(&session, vec![]).await.expect("resume");

    assert_eq!(
        skipped(&response),
        vec![("linear".to_string(), "auth_required".to_string())]
    );
    let clean = Rig::new(&[]).await;
    let session = clean.new_session(vec![]).await;
    assert!(skipped(&clean.resume(&session, vec![]).await.unwrap()).is_empty());
}

// ── session-mcp-servers: load ───────────────────────────────────────────

/// Reopen with an empty list: `session/load` of a running session keeps its
/// client-supplied servers.
#[cfg(unix)]
#[tokio::test]
async fn reopen_with_an_empty_list() {
    let rig = Rig::new(&[]).await;
    let session = rig
        .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await;

    rig.handle
        .load_session(LoadSessionRequest::new(session.clone(), rig.dir()).mcp_servers(vec![]))
        .await
        .expect("load");

    assert!(has(&rig.offered(&session).await, "docs_tool"));
    assert_eq!(pids(rig.dir(), "docs").len(), 1);
}

/// Reload after the session was unloaded: the load starts it with the
/// request's servers.
#[cfg(unix)]
#[tokio::test]
async fn reload_after_the_session_was_unloaded() {
    let rig = Rig::new(&[]).await;
    let session = rig.new_session(vec![]).await;
    rig.handle
        .close_session(CloseSessionRequest::new(session.clone()))
        .await
        .expect("close");
    assert!(
        crate::agent::session_registry::live_session(&rig.handle.registry, &session)
            .await
            .is_none()
    );

    rig.handle
        .load_session(
            LoadSessionRequest::new(session.clone(), rig.dir()).mcp_servers(vec![stdio(
                rig.dir(),
                "docs",
                "docs_tool",
            )]),
        )
        .await
        .expect("load");

    assert!(has(&rig.offered(&session).await, "docs_tool"));
}

// ── querymt/session/tools lookup ────────────────────────────────────────

/// `querymt/session/tools` through the handle's extension entry point.
pub async fn tools_request(
    handle: &AgentRuntime,
    session: &str,
) -> Result<crate::control::tool_inventory::ToolInventoryResponse, Error> {
    let params = serde_json::json!({ "sessionId": session });
    let response = handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/session/tools",
            Arc::from(serde_json::value::RawValue::from_string(params.to_string()).unwrap()),
        ))
        .await?;
    Ok(serde_json::from_str(response.0.get()).expect("an inventory"))
}

mod access {
    use super::*;
    use crate::profile_host::{
        ProfileMetadata, ProfileRuntimeHost, ProfileRuntimeView, ProfileSource,
        SessionProfileBinding,
    };

    /// Session not loaded: a stored session that is not running is `-32002`
    /// and the request does not start it.
    #[cfg(unix)]
    #[tokio::test]
    async fn session_not_loaded() {
        let rig = Rig::new(&[]).await;
        let session = rig
            .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
            .await;
        assert!(
            !rig.handle.unload_session_if_idle(&session).await.unwrap(),
            "the idle session is unloaded"
        );

        let error = tools_request(&rig.handle, &session)
            .await
            .expect_err("a session that is not running has no inventory");

        assert_eq!(i32::from(error.code), -32002);
        assert!(
            crate::agent::session_registry::live_session(&rig.handle.registry, &session)
                .await
                .is_none(),
            "the session stays unloaded"
        );
        assert_eq!(
            pids(rig.dir(), "docs").len(),
            1,
            "no server was started again"
        );
    }

    /// A profile host that has one runtime (`alpha`, run by `handle`) and
    /// binds every session to it. `builds` counts `runtime_for_profile`
    /// calls, which build a runtime in the real host.
    struct OneProfile {
        view: Arc<ProfileRuntimeView>,
        builds: Arc<std::sync::atomic::AtomicUsize>,
    }

    fn binding(view: &ProfileRuntimeView) -> SessionProfileBinding {
        view.metadata.session_binding()
    }

    #[async_trait]
    impl ProfileRuntimeHost for OneProfile {
        async fn list_profiles(&self) -> anyhow::Result<Vec<ProfileMetadata>> {
            Ok(vec![self.view.metadata.clone()])
        }
        async fn active_profile_id(&self) -> String {
            self.view.metadata.id.clone()
        }
        async fn set_active_profile(&self, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
        async fn active_runtime(&self) -> anyhow::Result<Arc<ProfileRuntimeView>> {
            Ok(self.view.clone())
        }
        async fn runtime_for_profile(&self, _: &str) -> anyhow::Result<Arc<ProfileRuntimeView>> {
            self.builds
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(self.view.clone())
        }
        async fn bind_session_to_runtime(
            &self,
            _: &str,
            runtime: &ProfileRuntimeView,
        ) -> anyhow::Result<SessionProfileBinding> {
            Ok(binding(runtime))
        }
        async fn set_session_binding(
            &self,
            _: &str,
            _: SessionProfileBinding,
        ) -> anyhow::Result<()> {
            Ok(())
        }
        async fn session_binding(&self, _: &str) -> Option<SessionProfileBinding> {
            Some(binding(&self.view))
        }
        async fn adopt_unbound_session(
            &self,
            _: &str,
        ) -> anyhow::Result<Option<SessionProfileBinding>> {
            Ok(None)
        }
        async fn materialized_runtimes(&self) -> Vec<Arc<ProfileRuntimeView>> {
            vec![self.view.clone()]
        }
        async fn mcp_servers(&self) -> Vec<(String, McpServerConfig)> {
            Vec::new()
        }
        async fn workspace_profiles(&self) -> Vec<(String, crate::config::WorkspaceSettings)> {
            Vec::new()
        }
        async fn forget_session_binding(&self, _: &str) -> Option<SessionProfileBinding> {
            None
        }
        async fn shutdown(&self) {}
    }

    /// Session of a profile: the session runs in the profile's runtime, not in
    /// the connection's own registry. The lookup only observes built runtimes
    /// and never asks the host for one (which would build it).
    fn route_to_profile(connection: &Rig, profile: &Rig) -> Arc<std::sync::atomic::AtomicUsize> {
        let view = Arc::new(ProfileRuntimeView {
            metadata: ProfileMetadata {
                id: "alpha".into(),
                name: "alpha".into(),
                description: None,
                tags: Vec::new(),
                source: ProfileSource::Embedded {
                    key: "alpha".into(),
                },
                config_kind: None,
                fingerprint: None,
            },
            handle: profile.handle.clone(),
            provider_lock: None,
        });
        let builds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let host: crate::agent::handle::ProfileRuntime = Arc::new(OneProfile {
            view,
            builds: builds.clone(),
        });
        connection.handle.profiles.store(Arc::new(Some(host)));
        builds
    }

    #[tokio::test]
    async fn unusable_catalog_is_isolated_on_profile_load() {
        use super::native_catalog_tests::CatalogPeer;
        use crate::acp::protocol::McpServerAcp;
        use crate::agent::native_mcp::NativeMcpScope;

        let connection = Rig::new(&[]).await;
        let profile = Rig::new(&[]).await;
        route_to_profile(&connection, &profile);
        let session = profile.new_session(vec![]).await;
        profile
            .handle
            .close_session(CloseSessionRequest::new(session.clone()))
            .await
            .unwrap();
        let mut events = profile.handle.subscribe_events();
        let scope = NativeMcpScope::new(
            Arc::new(CatalogPeer::default()),
            tokio_util::sync::CancellationToken::new(),
        );
        let request = LoadSessionRequest::new(session.clone(), profile.dir()).mcp_servers(vec![
            McpServer::Acp(McpServerAcp::new("broken", "version")),
            McpServer::Acp(McpServerAcp::new("healthy", "healthy")),
        ]);
        let response = connection
            .handle
            .load_session_scoped(request, Some(&scope))
            .await
            .unwrap();
        let meta = serde_json::to_value(response.meta).unwrap();
        let skipped = &meta[querymt_agent_core::meta::QUERYMT_META_NAMESPACE]["skippedMcpServers"];
        assert_eq!(skipped[0]["server_name"], "broken");
        assert_eq!(skipped[0]["kind"], "connect_failed");
        assert!(std::iter::from_fn(|| events.try_recv().ok()).any(
            |event| matches!(event.kind(), AgentEventKind::McpServerAuthRequired {
            server_name, kind: querymt_agent_core::events::SkippedMcpKind::ConnectFailed, ..
        } if server_name == "broken")
        ));
        let runtime = profile.runtime(&session).await;
        assert!(
            runtime
                .mcp_tool_state
                .native_catalog_tools("broken")
                .is_none()
        );
        assert!(
            runtime
                .mcp_tool_state
                .native_catalog_tools("healthy")
                .is_some()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn session_of_a_profile() {
        let connection = Rig::new(&[]).await;
        let profile = Rig::new(&[]).await;
        let builds = route_to_profile(&connection, &profile);
        let session = profile
            .new_session(vec![stdio(profile.dir(), "docs", "docs_tool")])
            .await;
        assert!(
            crate::agent::session_registry::live_session(&connection.handle.registry, &session)
                .await
                .is_none(),
            "the connection does not run the session itself"
        );

        let listed = tools_request(&connection.handle, &session)
            .await
            .expect("the inventory of the profile's session");

        assert!(listed.tools.iter().any(|tool| tool.name == "docs_tool"));
        assert!(listed.servers.iter().any(|server| server.name == "docs"));
        assert_eq!(
            builds.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "no profile runtime was built"
        );
    }
}

// ── toolsChanged ────────────────────────────────────────────────────────

mod tools_changed {
    use super::*;

    /// Server tool list changed during a session: the server announces a new
    /// tool while the session is idle; clients hear of it without a prompt.
    #[cfg(unix)]
    #[tokio::test]
    async fn server_tool_list_changed_during_a_session() {
        let rig = Rig::new(&[]).await;
        let trigger = rig.dir().join("trigger");
        let tool_file = rig.dir().join("tool");
        std::fs::write(&tool_file, "new_tool").unwrap();
        let mut env = stdio_env(rig.dir(), "docs", "old_tool", "");
        env.push(EnvVariable::new("TRIGGER", trigger.display().to_string()));
        env.push(EnvVariable::new(
            "TOOL_FILE",
            tool_file.display().to_string(),
        ));
        let docs = McpServer::Stdio(
            McpServerStdio::new("docs", "sh")
                .args(vec!["-c".to_string(), ANNOUNCING_SERVER.to_string()])
                .env(env),
        );
        let session = rig.new_session(vec![docs]).await;
        let mut client = rig.config.subscribe_events();
        let runtime = rig.runtime(&session).await;
        assert!(runtime.mcp_tool_state.load().tools.contains_key("old_tool"));

        std::fs::write(&trigger, "").unwrap();

        next_tools_changed(&mut client, &session).await;
        assert_eq!(rig.provider.requests(), 0, "no prompt was sent");
        let tools = runtime.mcp_tool_state.load();
        assert!(tools.tools.contains_key("new_tool") && !tools.tools.contains_key("old_tool"));
    }
}

// ── Sessions hosted on another node (design D4) ─────────────────────────

// ── session-tool-inventory scenarios ────────────────────────────────────

mod inventory {
    use super::*;
    use crate::control::tool_inventory::{
        ServerOrigin, ServerStatus, ToolInventoryResponse, ToolSource,
    };
    use querymt_agent_core::events::SkippedMcpKind;

    async fn inventory(rig: &Rig, session: &str) -> ToolInventoryResponse {
        rig.session_ref(session)
            .await
            .local()
            .expect("a local session")
            .tool_inventory()
            .await
            .expect("inventory")
    }

    fn server<'a>(
        inventory: &'a ToolInventoryResponse,
        name: &str,
    ) -> &'a crate::control::tool_inventory::InventoryServer {
        inventory
            .servers
            .iter()
            .find(|server| server.name == name)
            .unwrap_or_else(|| panic!("server `{name}` is listed"))
    }

    #[tokio::test]
    async fn admission_is_not_delegated_to_providers() {
        use crate::acp::protocol::NewSessionRequest;
        use crate::agent::core::ToolPolicy;
        use crate::agent::native_mcp::NativeMcpScope;
        use crate::control::tool_inventory::LeftOutReason;
        use tokio_util::sync::CancellationToken;

        let restricted = |strict| {
            move |builder: AgentConfigBuilder| {
                builder
                    .with_tool_policy(ToolPolicy::BuiltInOnly)
                    .with_allowed_tools(["read_tool".parse().unwrap()])
                    .with_denied_tools(["project.blocked".parse().unwrap()])
                    .with_strict_mcp_tools(strict)
            }
        };
        let peer = Arc::new(NativeFixture {
            extra_tool: Some("blocked"),
            ..Default::default()
        });
        let lifetime = CancellationToken::new();
        let scope = NativeMcpScope::new(peer.clone(), lifetime.clone());
        let rig = Rig::build(&[], restricted(false)).await;
        let request =
            |rig: &Rig| NewSessionRequest::new(rig.dir()).mcp_servers(NativeFixture::servers());
        let session = rig
            .handle
            .new_session_scoped(request(&rig), Some(&scope))
            .await
            .unwrap()
            .session_id
            .to_string();
        let listed = inventory(&rig, &session).await;
        assert_eq!(server(&listed, "project").origin, ServerOrigin::Client);
        assert_eq!(server(&listed, "project").tool_count, 2);
        assert!(
            listed
                .tools
                .iter()
                .any(|tool| tool.name == "inspect_project")
        );
        assert!(
            listed
                .left_out
                .iter()
                .any(|tool| tool.name == "blocked" && tool.reason == LeftOutReason::Denied)
        );
        let mut events = rig.handle.subscribe_events();
        rig.provider
            .call_next("native", "inspect_project", serde_json::json!({}));
        rig.provider
            .call_next("denied", "blocked", serde_json::json!({}));
        rig.prompt(&session, "call the allowed and denied tools")
            .await;
        assert_eq!(
            tool_end(&until_tool_end(&mut events, "native").await),
            (false, "inspected".into())
        );

        let independent = rig.new_session(vec![]).await;
        let attachment = rig
            .handle
            .attach_native_mcp_provider(&independent, &scope, NativeFixture::servers().remove(0))
            .await
            .expect("an independent attachment gets the ordinary allow-list exemption");
        let listed = inventory(&rig, &independent).await;
        assert_eq!(server(&listed, "project").origin, ServerOrigin::Client);
        assert!(
            listed
                .tools
                .iter()
                .any(|tool| tool.name == "inspect_project")
        );
        assert!(
            listed
                .left_out
                .iter()
                .any(|tool| tool.name == "blocked" && tool.reason == LeftOutReason::Denied)
        );
        rig.provider
            .call_next("independent", "inspect_project", serde_json::json!({}));
        rig.prompt(&independent, "call the independent tool").await;
        assert_eq!(
            tool_end(&until_tool_end(&mut events, "independent").await),
            (false, "inspected".into())
        );
        rig.handle
            .detach_native_mcp_provider(&independent, &scope, &attachment)
            .await
            .unwrap();
        assert!(inventory(&rig, &independent).await.servers.is_empty());
        rig.provider
            .call_next("detached", "inspect_project", serde_json::json!({}));
        rig.prompt(&independent, "call the detached tool").await;
        assert!(!has(&rig.provider.last_tools(), "inspect_project"));

        let denied = Rig::build(&[], |builder| {
            restricted(false)(builder).with_denied_tools(["project.*".parse().unwrap()])
        })
        .await;
        let denied_session = denied.new_session(vec![]).await;
        let error = denied
            .handle
            .attach_native_mcp_provider(&denied_session, &scope, NativeFixture::servers().remove(0))
            .await
            .unwrap_err();
        assert_eq!(i32::from(error.code), -32002);
        assert!(inventory(&denied, &denied_session).await.servers.is_empty());

        let strict = Rig::build(&[], restricted(true)).await;
        let error = strict
            .handle
            .new_session_scoped(request(&strict), Some(&scope))
            .await
            .unwrap_err();
        assert_eq!(i32::from(error.code), -32602);
        let strict_session = strict.new_session(vec![]).await;
        let error = strict
            .handle
            .attach_native_mcp_provider(&strict_session, &scope, NativeFixture::servers().remove(0))
            .await
            .unwrap_err();
        assert_eq!(i32::from(error.code), -32002);
        assert!(inventory(&strict, &strict_session).await.servers.is_empty());
        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().unwrap();
            let base = Rig::build(
                &[stdio(dir.path(), "project", "base_tool")],
                restricted(false),
            )
            .await;
            let error = base
                .handle
                .new_session_scoped(request(&base), Some(&scope))
                .await
                .unwrap_err();
            assert_eq!(
                i32::from(error.code),
                -32602,
                "a base override cannot bypass policy"
            );
        }
        assert_eq!(
            *peer.operations.lock(),
            ["discover", "list", "call", "discover", "list", "call"]
        );
        lifetime.cancel();
        let listed = inventory(&rig, &session).await;
        assert_eq!(
            server(&listed, "project").status,
            ServerStatus::Disconnected
        );
        assert_eq!(server(&listed, "project").tool_count, 0);
        assert!(
            listed
                .tools
                .iter()
                .all(|tool| tool.name != "inspect_project")
        );
    }

    #[tokio::test]
    async fn admission_is_not_delegated_to_providers_even_for_an_allowed_server() {
        use crate::control::tool_inventory::LeftOutReason;

        let rig = Rig::build(&[], |builder| {
            builder
                .with_allowed_tools(["project.*".parse().unwrap()])
                .with_denied_tools(["project.blocked".parse().unwrap()])
        })
        .await;
        let session = rig.new_session(vec![]).await;
        let peer = Arc::new(NativeFixture {
            extra_tool: Some("blocked"),
            ..Default::default()
        });
        rig.handle
            .attach_native_mcp_provider(&session, &peer.scope(), NativeFixture::servers().remove(0))
            .await
            .unwrap();
        let listed = inventory(&rig, &session).await;
        assert_eq!(server(&listed, "project").origin, ServerOrigin::Client);
        assert!(
            listed
                .left_out
                .iter()
                .any(|tool| { tool.name == "blocked" && tool.reason == LeftOutReason::Denied })
        );
        rig.provider
            .call_next("blocked", "blocked", serde_json::json!({}));
        rig.prompt(&session, "the provider advertised a denied tool")
            .await;
        let offered = rig.provider.last_tools();
        assert!(has(&offered, "inspect_project"));
        assert!(!has(&offered, "blocked"));
        assert_eq!(*peer.operations.lock(), ["discover", "list"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn native_name_collisions_respect_precedence() {
        use crate::acp::protocol::NewSessionRequest;
        use crate::control::tool_inventory::LeftOutReason;

        let rig = Rig::build(&[], |builder| {
            builder.with_denied_tools(["read_tool".parse().unwrap()])
        })
        .await;
        for native_first in [false, true] {
            let peer = Arc::new(NativeFixture {
                extra_tool: Some("read_tool"),
                ..Default::default()
            });
            let scope = peer.scope();
            let mut declarations = NativeFixture::servers();
            declarations.push(stdio(rig.dir(), "docs", "inspect_project"));
            if !native_first {
                declarations.reverse();
            }
            let session = rig
                .handle
                .new_session_scoped(
                    NewSessionRequest::new(rig.dir()).mcp_servers(declarations),
                    Some(&scope),
                )
                .await
                .unwrap()
                .session_id
                .to_string();
            let (winner, loser, text) = if native_first {
                ("project", "docs", "inspected")
            } else {
                ("docs", "project", "ran on docs")
            };
            let listed = inventory(&rig, &session).await;
            assert_eq!(server(&listed, "project").tool_count, 2);
            let tool = listed
                .tools
                .iter()
                .find(|tool| tool.name == "inspect_project")
                .unwrap();
            assert_eq!(tool.source, ToolSource::mcp(winner));
            assert!(
                listed
                    .left_out
                    .iter()
                    .any(|tool| tool.name == "inspect_project"
                        && tool.source == ToolSource::mcp(loser)
                        && tool.reason == LeftOutReason::Shadowed
                        && tool.shadowed_by == Some(ToolSource::mcp(winner)))
            );
            assert!(listed.left_out.iter().any(|tool| tool.name == "read_tool"
                && tool.source == ToolSource::mcp("project")
                && tool.reason == LeftOutReason::Shadowed
                && tool.shadowed_by == Some(ToolSource::builtin())));
            assert!(listed.tools.iter().all(|tool| tool.name != "read_tool"));

            let mut events = rig.handle.subscribe_events();
            rig.provider
                .call_next("winner", "inspect_project", serde_json::json!({}));
            rig.provider
                .call_next("shadowed", "read_tool", serde_json::json!({}));
            rig.prompt(&session, "call the winner").await;
            assert_eq!(
                tool_end(&until_tool_end(&mut events, "winner").await),
                (false, text.into())
            );
            assert_eq!(
                peer.operations
                    .lock()
                    .iter()
                    .filter(|op| **op == "call")
                    .count(),
                usize::from(native_first)
            );
        }
    }

    /// Inventory matches the next turn: the names the inventory lists are
    /// the `tools` of the next model request.
    #[cfg(unix)]
    #[tokio::test]
    async fn inventory_matches_the_next_turn() {
        let rig = Rig::new(&[]).await;
        let session = rig
            .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
            .await;

        let listed = inventory(&rig, &session).await;
        let mut names: Vec<_> = listed.tools.iter().map(|tool| tool.name.clone()).collect();
        names.sort();
        let offered = rig.offered(&session).await;

        assert_eq!(names, offered);
        assert!(has(&names, "docs_tool") && has(&names, "shell"));
        let docs_tool = listed
            .tools
            .iter()
            .find(|tool| tool.name == "docs_tool")
            .unwrap();
        assert_eq!(docs_tool.source, ToolSource::mcp("docs"));
        assert_eq!(docs_tool.description, "fixture");
    }

    /// D14: an agent whose `tools` list has no MCP entries still offers the
    /// tools of a server a client attaches, until it is detached; the
    /// inventory agrees with the model request. `strict_tools` opts out.
    #[cfg(unix)]
    #[tokio::test]
    async fn attached_server_with_an_allow_list() {
        use crate::agent::core::ToolPolicy;
        let restricted = |strict: bool| {
            move |builder: AgentConfigBuilder| {
                builder
                    .with_tool_policy(ToolPolicy::BuiltInOnly)
                    .with_allowed_tools(["read_tool".parse().unwrap()])
                    .with_strict_mcp_tools(strict)
            }
        };

        let rig = Rig::build(&[], restricted(false)).await;
        let session = rig.new_session(vec![]).await;
        assert!(!has(&rig.offered(&session).await, "docs_tool"));

        rig.resume(&session, vec![stdio(rig.dir(), "docs", "docs_tool")])
            .await
            .expect("attach");
        let offered = rig.offered(&session).await;
        assert!(has(&offered, "docs_tool") && has(&offered, "read_tool"));
        assert!(
            !has(&offered, "shell"),
            "the allow list still limits built-ins"
        );
        let listed = inventory(&rig, &session).await;
        let mut names: Vec<_> = listed.tools.iter().map(|tool| tool.name.clone()).collect();
        names.sort();
        assert_eq!(names, offered);

        rig.resume(&session, vec![]).await.expect("detach");
        assert!(!has(&rig.offered(&session).await, "docs_tool"));

        let strict = Rig::build(&[], restricted(true)).await;
        let session = strict
            .new_session(vec![stdio(strict.dir(), "docs", "docs_tool")])
            .await;
        assert!(!has(&strict.offered(&session).await, "docs_tool"));
    }

    /// A call runs the tool offered for its name, on the source that claimed
    /// it: a source the policy excludes claims no name and runs nothing.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_call_runs_the_offered_tool() {
        use crate::agent::core::ToolPolicy;
        /// `(is_error, text)` of the stored result of a call of `tool` in a
        /// new turn (a call rejected before it runs emits no tool events).
        async fn call(rig: &Rig, session: &str, id: &str, tool: &str) -> (bool, String) {
            use querymt_agent_core::model::MessagePart;
            rig.provider.call_next(id, tool, serde_json::json!({}));
            rig.prompt(session, "call it").await;
            let history = rig
                .config
                .provider
                .history_store()
                .get_history(session)
                .await
                .unwrap();
            history
                .iter()
                .flat_map(|message| message.parts.iter())
                .find_map(|part| match part {
                    MessagePart::ToolResult {
                        call_id,
                        is_error,
                        content,
                        ..
                    } if call_id == id => Some((
                        *is_error,
                        content
                            .iter()
                            .filter_map(|part| match part {
                                querymt::chat::ToolResultPart::Text { text } => Some(text.as_str()),
                                _ => None,
                            })
                            .collect(),
                    )),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("a result of {id} is stored"))
        }

        // Built-in tools only: the agent's `fs` is excluded, the attached
        // `docs` is not, and both provide `search`.
        let dir = tempfile::tempdir().unwrap();
        let rig = Rig::build(
            &[
                stdio(dir.path(), "fs", "search"),
                stdio(dir.path(), "wiki", "wiki_tool"),
            ],
            |builder| builder.with_tool_policy(ToolPolicy::BuiltInOnly),
        )
        .await;
        let session = rig
            .new_session(vec![stdio(dir.path(), "docs", "search")])
            .await;
        let offered = rig.offered(&session).await;
        assert!(has(&offered, "search") && !has(&offered, "wiki_tool"));
        let (is_error, result) = call(&rig, &session, "c1", "search").await;
        assert!(!is_error && result.contains("ran on docs"), "{result}");
        let (is_error, result) = call(&rig, &session, "c2", "wiki_tool").await;
        assert!(is_error && result.contains("not available"), "{result}");

        // Provider tools only: the built-in `read_tool` claims no name, so the
        // attached server's `read_tool` is offered and runs.
        let rig = Rig::build(&[], |builder| {
            builder.with_tool_policy(ToolPolicy::ProviderOnly)
        })
        .await;
        let session = rig
            .new_session(vec![stdio(rig.dir(), "docs", "read_tool")])
            .await;
        let (is_error, result) = call(&rig, &session, "c3", "read_tool").await;
        assert!(!is_error && result.contains("ran on docs"), "{result}");

        // An MCP tool named like the built-in `question` is scheduled as what
        // it is: its result is no clarification answer.
        let session = rig
            .new_session(vec![stdio(rig.dir(), "ask", "question")])
            .await;
        let (is_error, result) = call(&rig, &session, "c4", "question").await;
        assert!(!is_error && result.contains("ran on ask"), "{result}");
        let intents = rig
            .config
            .provider
            .history_store()
            .list_intent_snapshots(&session)
            .await
            .unwrap();
        assert!(
            intents
                .iter()
                .all(|intent| intent.source != "clarification_answer"),
            "{intents:?}"
        );
    }

    /// Connected and skipped servers: an agent-provided server, a connected
    /// client server, a client server that failed to start and an agent
    /// server that needs a login.
    #[cfg(unix)]
    #[tokio::test]
    async fn connected_and_skipped_servers() {
        let dir = tempfile::tempdir().unwrap();
        let rig = Rig::new(&[
            stdio(dir.path(), "fs", "fs_tool"),
            stdio(dir.path(), "linear", "linear_tool"),
        ])
        .await;
        let broken = McpServer::Stdio(McpServerStdio::new("broken", "/nonexistent/qmt-command"));
        let session = rig
            .new_session(vec![stdio(dir.path(), "docs", "docs_tool"), broken])
            .await;
        // `linear` needs a login: the session left it out.
        let runtime = rig.runtime(&session).await;
        runtime.mcp_tool_state.remove_server("linear");
        runtime.mcp_tool_state.set_skipped_server(
            crate::control::notifications::SkippedMcpServer::auth_required("linear"),
        );

        let listed = inventory(&rig, &session).await;

        let names: Vec<_> = listed.servers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["fs", "linear", "docs", "broken"], "session order");
        let fs = server(&listed, "fs");
        assert_eq!(
            (fs.origin, fs.status, fs.tool_count),
            (ServerOrigin::Agent, ServerStatus::Connected, 1)
        );
        let linear = server(&listed, "linear");
        assert_eq!(
            (linear.origin, linear.status, linear.skip_kind),
            (
                ServerOrigin::Agent,
                ServerStatus::Skipped,
                Some(SkippedMcpKind::AuthRequired)
            )
        );
        assert_eq!(linear.tool_count, 0);
        let docs = server(&listed, "docs");
        assert_eq!(
            (docs.origin, docs.status, docs.tool_count),
            (ServerOrigin::Client, ServerStatus::Connected, 1)
        );
        let broken = server(&listed, "broken");
        assert_eq!(
            (broken.origin, broken.status, broken.skip_kind),
            (
                ServerOrigin::Client,
                ServerStatus::Skipped,
                Some(SkippedMcpKind::ConnectFailed)
            )
        );
        assert!(broken.error.is_some());
    }

    /// Disconnected server: the process of a connected stdio server exits.
    #[cfg(unix)]
    #[tokio::test]
    async fn disconnected_server() {
        let rig = Rig::new(&[]).await;
        let session = rig
            .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
            .await;
        let runtime = rig.runtime(&session).await;
        assert_eq!(
            server(&inventory(&rig, &session).await, "docs").status,
            ServerStatus::Connected
        );
        std::process::Command::new("kill")
            .arg(pids(rig.dir(), "docs")[0].to_string())
            .status()
            .unwrap();
        eventually("the connection to end", || {
            runtime.mcp_servers.is_closed("docs") == Some(true)
        })
        .await;

        let listed = inventory(&rig, &session).await;

        assert_eq!(server(&listed, "docs").status, ServerStatus::Disconnected);
    }

    /// Secrets are not reported: an argument and an environment value of a
    /// client-supplied stdio server.
    #[cfg(unix)]
    #[tokio::test]
    async fn secrets_are_not_reported() {
        let rig = Rig::new(&[]).await;
        let mut env = stdio_env(rig.dir(), "docs", "docs_tool", "");
        env.push(EnvVariable::new("API_KEY", "secret123"));
        let docs = McpServer::Stdio(
            McpServerStdio::new("docs", "sh")
                .args(vec![
                    "-c".to_string(),
                    STDIO_SERVER.to_string(),
                    "docs".to_string(),
                    "--token=abc123".to_string(),
                ])
                .env(env),
        );
        let session = rig.new_session(vec![docs]).await;

        let listed = inventory(&rig, &session).await;

        assert_eq!(server(&listed, "docs").status, ServerStatus::Connected);
        let wire = serde_json::to_string(&listed).unwrap();
        assert!(
            !wire.contains("abc123") && !wire.contains("secret123"),
            "{wire}"
        );
    }
}
