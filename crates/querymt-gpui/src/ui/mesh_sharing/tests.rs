use serde_json::{Value, json};

use super::super::{Page, QmtApp};
use super::Op;
use crate::store::mesh_access::{GET, PeerGrant, SET_ACCESS, Write};

struct Harness {
    handle: gpui_kit::AnyWindowHandle,
    app: gpui_kit::Entity<QmtApp>,
    rpc: std::rc::Rc<crate::rpc::RpcClient>,
    requests: async_channel::Receiver<String>,
}

impl Harness {
    fn next(&self) -> Value {
        serde_json::from_str(&self.requests.try_recv().expect("a request")).unwrap()
    }

    fn reply(&self, request: &Value, body: Value, cx: &mut gpui_kit::TestAppContext) {
        let mut message = json!({ "id": request["id"] });
        if body.get("code").is_some() {
            message["error"] = body;
        } else {
            message["result"] = body;
        }
        self.rpc.handle(&message.to_string());
        cx.run_until_parked();
    }

    fn render(&self, cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        use gpui_kit::test::TestWindowExt as _;
        cx.update_window(self.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
    }
}

fn access(revision: &str, grant: Value) -> Value {
    json!({
        "version": 1, "peer_id": "peer-a-id",
        "outgoing": { "revision": revision, "grant": grant, "quotas": [] },
        "incoming": { "status": "unavailable" },
        "shareable_catalog": [{ "provider_id": "codex", "models": [
            { "model_id": "gpt-6.2-sol", "finite_quota_supported": true } ] }]
    })
}

/// The Mesh page of an agent with mesh access v1 and one peer, `peer-a`,
/// whose sharing has loaded (No access, revision `r1`) and is open.
fn harness(cx: &mut gpui_kit::TestAppContext) -> Harness {
    use gpui_kit::AppContext as _;
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
    });
    let mut store = crate::store::launch::peer_fixture();
    let (rpc, requests) = store.rpc_for_test("test-agent");
    // A peer with a saved policy, so its row and panel render.
    store
        .runtime_mut_for_test("test-agent")
        .mesh_state
        .managed_peers = vec!["peer-a-id".into()];
    store
        .runtime_mut_for_test("test-agent")
        .connection
        .capabilities = Some(json!({
        "features": { "mesh": true },
        "mesh_access_version": 1,
        "methods": [GET, SET_ACCESS],
    }));
    let store = cx.update(|cx| cx.new(|_| store));
    let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
        cx.new(|cx| QmtApp::new(store, window, cx))
    });
    let h = Harness {
        handle,
        app,
        rpc,
        requests,
    };
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            app.page = Page::Mesh;
            app.mesh.sharing.open = Some("peer-a-id".into());
            app.store.update(cx, |s, cx| {
                s.load_peer_sharing("test-agent", "peer-a-id", cx)
            });
        })
    });
    cx.run_until_parked();
    let read = h.next();
    assert_eq!(read["method"], "_querymt/mesh/getPeerAccess");
    h.reply(&read, access("r1", json!({ "mode": "none" })), cx);
    h.render(cx);
    h
}

#[gpui_kit::test]
fn full_access_saves_and_clears_the_draft(cx: &mut gpui_kit::TestAppContext) {
    let h = harness(cx);
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            app.edit_draft("peer-a-id", cx, |d| d.set_mode("full"));
            assert!(app.mesh.sharing.drafts["peer-a-id"].can_save());
        })
    });
    h.render(cx);
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            let grant = app.mesh.sharing.drafts["peer-a-id"].grant.clone();
            app.sharing_write(
                "test-agent",
                "peer-a-id",
                Op::Grant,
                &Write::Grant(grant),
                cx,
            );
        })
    });
    cx.run_until_parked();
    let write = h.next();
    assert_eq!(write["method"], "_querymt/mesh/setPeerAccess");
    assert_eq!(write["params"]["expected_revision"], "r1");
    assert_eq!(write["params"]["grant"], json!({ "mode": "full" }));
    h.reply(
        &write,
        json!({ "version": 1, "peer_id": "peer-a-id", "outgoing": {
            "revision": "r2", "grant": { "mode": "full" }, "quotas": [] } }),
        cx,
    );
    h.render(cx);
    cx.update(|cx| {
        let app = h.app.read(cx);
        assert!(
            app.mesh.sharing.drafts.is_empty(),
            "saved: the draft is gone"
        );
        let saved = app
            .store
            .read(cx)
            .peer_sharing("test-agent", "peer-a-id")
            .and_then(|s| s.access.clone())
            .unwrap();
        assert_eq!(saved.outgoing.grant, PeerGrant::Full);
    });
}

#[gpui_kit::test]
fn a_stale_save_shows_what_changed(cx: &mut gpui_kit::TestAppContext) {
    let h = harness(cx);
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            app.edit_draft("peer-a-id", cx, |d| d.set_mode("custom"));
            app.edit_draft("peer-a-id", cx, |d| d.set_sessions(true));
            let grant = app.mesh.sharing.drafts["peer-a-id"].grant.clone();
            app.sharing_write(
                "test-agent",
                "peer-a-id",
                Op::Grant,
                &Write::Grant(grant),
                cx,
            );
        })
    });
    cx.run_until_parked();
    let write = h.next();
    h.reply(
        &write,
        json!({ "code": -32000, "message": "grant revision changed", "data": {
            "code": "mesh_access_conflict", "expected_revision": "r1", "actual_revision": "r9" } }),
        cx,
    );
    // Another client granted Full meanwhile: read back, never retried.
    let read = h.next();
    assert_eq!(read["method"], "_querymt/mesh/getPeerAccess");
    h.reply(&read, access("r9", json!({ "mode": "full" })), cx);
    h.render(cx);
    assert!(h.requests.try_recv().is_err(), "no automatic retry");
    cx.update(|cx| {
        let app = h.app.read(cx);
        let draft = &app.mesh.sharing.drafts["peer-a-id"];
        assert_eq!(
            draft.changed_elsewhere,
            vec!["Access changed from No access to Full access."]
        );
        assert!(!draft.can_save(), "the owner decides first");
        let error = &app.mesh.sharing.errors[&("peer-a-id".to_string(), Op::Grant)];
        assert!(error.starts_with("Not saved: sharing for this peer changed elsewhere."));
        assert!(error.contains("No access to Full access"));
    });
}

#[gpui_kit::test]
fn providers_are_added_and_models_picked_in_the_modal(cx: &mut gpui_kit::TestAppContext) {
    let h = harness(cx);
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            app.edit_draft("peer-a-id", cx, |d| d.set_mode("custom"));
            // Custom starts with no provider: the list shows only what is shared.
            assert!(matches!(
                &app.mesh.sharing.drafts["peer-a-id"].grant,
                PeerGrant::Custom { providers, .. } if providers.is_empty()
            ));
            app.edit_draft("peer-a-id", cx, |d| {
                d.set_provider("codex", true, &["codex".to_string()])
            });
        })
    });
    h.render(cx);
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            app.mesh.sharing.models_modal = Some(("peer-a-id".into(), "codex".into()));
            cx.notify();
        })
    });
    h.render(cx);
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            app.edit_draft("peer-a-id", cx, |d| d.set_all_models("codex", false, &[]));
            app.edit_draft("peer-a-id", cx, |d| d.toggle_model("codex", "gpt-6.2-sol"));
            assert!(app.mesh.sharing.close_editor(), "Escape closes the picker");
            assert!(app.mesh.sharing.models_modal.is_none());
        })
    });
    h.render(cx);
    cx.update(|cx| {
        let app = h.app.read(cx);
        assert_eq!(
            crate::store::mesh_access::grant_summary(&app.mesh.sharing.drafts["peer-a-id"].grant),
            "codex (gpt-6.2-sol)"
        );
    });
}

#[gpui_kit::test]
fn the_shell_switch_is_saved_and_read_back(cx: &mut gpui_kit::TestAppContext) {
    let h = harness(cx);
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            app.edit_draft("peer-a-id", cx, |d| d.set_mode("custom"));
            app.edit_draft("peer-a-id", cx, |d| d.set_shell(true));
            let grant = app.mesh.sharing.drafts["peer-a-id"].grant.clone();
            app.sharing_write(
                "test-agent",
                "peer-a-id",
                Op::Grant,
                &Write::Grant(grant),
                cx,
            );
        })
    });
    h.render(cx);
    cx.run_until_parked();
    let write = h.next();
    let grant = json!({ "mode": "custom", "sessions": true, "filesystem": true,
                        "shell": true, "providers": [] });
    assert_eq!(write["params"]["grant"], grant);
    h.reply(
        &write,
        json!({ "version": 1, "peer_id": "peer-a-id", "outgoing": {
            "revision": "r2", "grant": grant, "quotas": [] } }),
        cx,
    );
    h.render(cx);
    cx.update(|cx| {
        let app = h.app.read(cx);
        assert!(
            app.mesh.sharing.drafts.is_empty(),
            "saved: the draft is gone"
        );
        let saved = app
            .store
            .read(cx)
            .peer_sharing("test-agent", "peer-a-id")
            .and_then(|s| s.access.clone())
            .unwrap();
        assert_eq!(
            crate::store::mesh_access::grant_summary(&saved.outgoing.grant),
            "Sessions, files, shell"
        );
    });
}

use super::{Hold, in_provider_row};
use crate::store::mesh_access::{
    GrantDraft, ModelSelection, PeerQuota, ProviderGrant, QuotaScope, ShareableProvider,
};

/// The saved state moves on before the next frame (`peer-a`, a read
/// replying `access`), so the draft has not followed it yet.
fn moved_on(h: &Harness, access: Value, cx: &mut gpui_kit::TestAppContext) {
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            app.store.update(cx, |s, cx| {
                s.load_peer_sharing("test-agent", "peer-a-id", cx)
            })
        })
    });
    cx.run_until_parked();
    let read = h.next();
    h.reply(&read, access, cx);
}

/// Off the Mesh page: no frame lets the draft follow a change before
/// Save does (the moment between a change arriving and the next frame).
fn no_frames(h: &Harness, cx: &mut gpui_kit::TestAppContext) {
    cx.update(|cx| h.app.update(cx, |app, _| app.page = Page::Inbox));
}

fn custom_draft(h: &Harness, cx: &mut gpui_kit::TestAppContext) {
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            app.edit_draft("peer-a-id", cx, |d| d.set_mode("custom"));
            app.edit_draft("peer-a-id", cx, |d| d.set_sessions(true));
        })
    });
}

fn save_grant(h: &Harness, cx: &mut gpui_kit::TestAppContext) {
    cx.update(|cx| {
        h.app
            .update(cx, |app, cx| app.save_grant("test-agent", "peer-a-id", cx))
    });
    cx.run_until_parked();
}

/// Save names the revision the draft was made from. A newer one with
/// the same grant (a limit changed) is followed; a newer grant is not
/// overwritten.
#[gpui_kit::test]
fn save_names_the_revision_the_draft_follows(cx: &mut gpui_kit::TestAppContext) {
    let h = harness(cx);
    custom_draft(&h, cx);
    no_frames(&h, cx);
    moved_on(&h, access("r2", json!({ "mode": "none" })), cx);
    save_grant(&h, cx);
    let write = h.next();
    assert_eq!(write["method"], "_querymt/mesh/setPeerAccess");
    assert_eq!(write["params"]["expected_revision"], "r2");
}

#[gpui_kit::test]
fn save_does_not_overwrite_a_grant_it_has_not_shown(cx: &mut gpui_kit::TestAppContext) {
    let h = harness(cx);
    custom_draft(&h, cx);
    no_frames(&h, cx);
    moved_on(&h, access("r2", json!({ "mode": "full" })), cx);
    save_grant(&h, cx);
    assert!(h.requests.try_recv().is_err(), "nothing written");
    cx.update(|cx| {
        let draft = &h.app.read(cx).mesh.sharing.drafts["peer-a-id"];
        assert!(!draft.changed_elsewhere.is_empty());
        assert!(!draft.can_save());
    });
}

fn sol() -> QuotaScope {
    QuotaScope::model("codex", "gpt-6.2-sol")
}

/// Custom: codex with gpt-6.2-sol, so its limit line is on the page.
fn codex_shared() -> Value {
    json!({ "mode": "custom", "sessions": false, "filesystem": false, "shell": false,
            "providers": [{ "provider_id": "codex",
                "models": { "mode": "selected", "model_ids": ["gpt-6.2-sol"] } }] })
}

/// Open the limit editor for `sol` with nothing set, and type 5 (M).
fn edit_limit(h: &Harness, cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;
    cx.update_window(h.handle, |_, window, cx| {
        h.app.update(cx, |app, cx| {
            app.open_quota_editor("peer-a-id", sol(), None, window, cx);
            app.mesh
                .sharing
                .amount
                .update(cx, |s, cx| s.set_value("5", window, cx));
        })
    })
    .unwrap();
}

/// The limit changed elsewhere while its editor was open: nothing is
/// saved until the owner has seen it, then the change is based on it.
#[gpui_kit::test]
fn a_limit_changed_while_editing_is_shown_first(cx: &mut gpui_kit::TestAppContext) {
    let h = harness(cx);
    moved_on(&h, access("r1b", codex_shared()), cx);
    edit_limit(&h, cx);
    let mut theirs = access("r2", codex_shared());
    theirs["outgoing"]["quotas"] = json!([{
        "scope": { "provider_id": "codex", "model_id": "gpt-6.2-sol" },
        "limit": { "kind": "finite", "limit_tokens": "2000000", "window": "daily" },
        "active": true,
        "usage": { "known_tokens": "1500000", "estimated_tokens": "0",
                   "has_unknown_usage": false }
    }]);
    moved_on(&h, theirs, cx);
    cx.update(|cx| h.app.update(cx, |app, cx| app.save_quota(cx)));
    cx.run_until_parked();
    assert!(h.requests.try_recv().is_err(), "nothing written");
    cx.update(|cx| {
        let app = h.app.read(cx);
        let error = &app.mesh.sharing.errors[&("peer-a-id".to_string(), Op::Quota(sol()))];
        assert!(
            error.contains("changed elsewhere and is now 2M tokens a day"),
            "{error}"
        );
    });
    // Saved again: an update of that limit, which keeps its usage.
    cx.update(|cx| h.app.update(cx, |app, cx| app.save_quota(cx)));
    cx.run_until_parked();
    let write = h.next();
    assert_eq!(write["method"], "_querymt/mesh/setPeerQuota");
    assert_eq!(write["params"]["operation"], "update");
}

/// Another agent's page starts afresh, and a write started for the
/// previous one does not touch it.
#[gpui_kit::test]
fn another_agent_starts_afresh(cx: &mut gpui_kit::TestAppContext) {
    let h = harness(cx);
    custom_draft(&h, cx);
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            app.stop_sharing("test-agent", "peer-a-id", cx)
        })
    });
    cx.run_until_parked();
    let write = h.next();
    let base = crate::store::mesh_access::Outgoing {
        source: None,
        revision: "o1".into(),
        grant: PeerGrant::None,
        quotas: Vec::new(),
    };
    cx.update(|cx| {
        h.app.update(cx, |app, _| {
            // Off the Mesh page, so no frame switches back meanwhile.
            app.page = Page::Inbox;
            app.mesh.sharing.sync("other-agent", &Default::default());
            assert!(app.mesh.sharing.drafts.is_empty());
            assert!(app.mesh.sharing.busy.is_empty());
            // The other agent's draft for a peer with the same ID.
            let mut draft = GrantDraft::new(&base);
            draft.set_mode("full");
            app.mesh.sharing.drafts.insert("peer-a-id".into(), draft);
        })
    });
    h.reply(
        &write,
        json!({ "version": 1, "peer_id": "peer-a-id", "outgoing": {
            "revision": "r2", "grant": { "mode": "none" }, "quotas": [] } }),
        cx,
    );
    cx.update(|cx| {
        let app = h.app.read(cx);
        assert!(
            app.mesh.sharing.drafts.contains_key("peer-a-id"),
            "untouched"
        );
    });
}

/// No edits while Stop sharing runs: its success would drop them.
#[gpui_kit::test]
fn no_edits_while_stopping(cx: &mut gpui_kit::TestAppContext) {
    let h = harness(cx);
    moved_on(&h, access("r2", codex_shared()), cx);
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            app.stop_sharing("test-agent", "peer-a-id", cx);
            app.edit_draft("peer-a-id", cx, |d| d.set_mode("full"));
            assert!(!app.mesh.sharing.drafts.contains_key("peer-a-id"));
        })
    });
}

/// Stop sharing refused: the owner's draft is still there.
#[gpui_kit::test]
fn a_refused_stop_keeps_the_draft(cx: &mut gpui_kit::TestAppContext) {
    let h = harness(cx);
    custom_draft(&h, cx);
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            app.stop_sharing("test-agent", "peer-a-id", cx)
        })
    });
    cx.run_until_parked();
    let write = h.next();
    h.reply(
        &write,
        json!({ "code": -32000, "message": "mesh access store unavailable",
                "data": { "code": "mesh_access_unavailable" } }),
        cx,
    );
    cx.update(|cx| {
        let app = h.app.read(cx);
        assert!(app.mesh.sharing.drafts.contains_key("peer-a-id"));
        assert!(
            app.mesh
                .sharing
                .errors
                .contains_key(&("peer-a-id".to_string(), Op::Stop))
        );
    });
}

/// A provider no longer offered here cannot be dropped while a save
/// runs: that save would not include it.
#[gpui_kit::test]
fn an_unavailable_provider_waits_for_the_save(cx: &mut gpui_kit::TestAppContext) {
    let h = harness(cx);
    moved_on(
        &h,
        access(
            "r2",
            json!({ "mode": "custom", "sessions": false, "filesystem": false,
                    "shell": false, "providers": [
                        { "provider_id": "gone", "models": { "mode": "all" } } ] }),
        ),
        cx,
    );
    custom_draft(&h, cx);
    save_grant(&h, cx);
    let _write = h.next();
    h.render(cx);
    let mut vcx = gpui_kit::VisualTestContext::from_window(h.handle, cx);
    let at = vcx
        .debug_bounds("drop-provider-gone")
        .expect("the unavailable provider")
        .center();
    vcx.simulate_click(at, gpui_kit::Modifiers::none());
    cx.update(|cx| {
        let draft = &h.app.read(cx).mesh.sharing.drafts["peer-a-id"];
        assert!(matches!(&draft.grant, PeerGrant::Custom { providers, .. }
            if providers.iter().any(|p| p.provider_id == "gone")));
    });
}

/// A refresh failed: the last read stays, with a note and a retry.
#[gpui_kit::test]
fn a_failed_refresh_says_so(cx: &mut gpui_kit::TestAppContext) {
    let h = harness(cx);
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            app.store.update(cx, |s, cx| {
                s.load_peer_sharing("test-agent", "peer-a-id", cx)
            })
        })
    });
    cx.run_until_parked();
    let read = h.next();
    h.reply(
        &read,
        json!({ "code": -32000, "message": "mesh access store unavailable",
                "data": { "code": "mesh_access_unavailable" } }),
        cx,
    );
    h.render(cx);
    let shown = gpui_kit::VisualTestContext::from_window(h.handle, cx)
        .debug_bounds("sharing-refresh-error")
        .is_some();
    assert!(shown);
}

/// Editors close with what they belong to: the limit editor with its
/// peer, the models dialog without the peer's access.
#[gpui_kit::test]
fn editors_close_when_their_content_goes(cx: &mut gpui_kit::TestAppContext) {
    let h = harness(cx);
    moved_on(&h, access("r1b", codex_shared()), cx);
    edit_limit(&h, cx);
    h.render(cx);
    assert!(cx.update(|cx| h.app.read(cx).mesh.sharing.edit.is_some()));
    cx.update(|cx| h.app.update(cx, |app, _| app.mesh.sharing.open = None));
    h.render(cx);
    assert!(cx.update(|cx| h.app.read(cx).mesh.sharing.edit.is_none()));
    cx.update(|cx| {
        h.app.update(cx, |app, _| {
            app.mesh.sharing.models_modal = Some(("peer-unknown".into(), "codex".into()));
        })
    });
    h.render(cx);
    assert!(cx.update(|cx| !h.app.read(cx).mesh.sharing.editor_open()));
}

/// Each finite limit is in one place: its provider's block when that can
/// draw it, else Saved limits.
#[test]
fn each_limit_has_one_place() {
    let catalog: Vec<ShareableProvider> = serde_json::from_value(json!([
        { "provider_id": "codex", "models": [
            { "model_id": "gpt-6.2-sol", "finite_quota_supported": true },
            { "model_id": "gpt-6.2-luna", "finite_quota_supported": true } ] }
    ]))
    .unwrap();
    let grant = |models: ModelSelection| PeerGrant::Custom {
        sessions: false,
        filesystem: false,
        shell: false,
        providers: vec![
            ProviderGrant {
                provider_id: "codex".into(),
                models,
            },
            ProviderGrant {
                provider_id: "gone".into(),
                models: ModelSelection::All,
            },
        ],
    };
    let picked = grant(ModelSelection::Selected {
        model_ids: vec!["gpt-6.2-sol".into(), "gpt-6.2-retired".into()],
    });
    let here = |scope: QuotaScope| in_provider_row(&catalog, &picked, &scope);
    assert!(here(QuotaScope::provider("codex")));
    assert!(here(QuotaScope::model("codex", "gpt-6.2-sol")));
    // Not picked, not offered here, or its provider not offered here.
    assert!(!here(QuotaScope::model("codex", "gpt-6.2-luna")));
    assert!(!here(QuotaScope::model("codex", "gpt-6.2-retired")));
    assert!(!here(QuotaScope::provider("gone")));
    assert!(!here(QuotaScope::provider("openai")));
    let all = grant(ModelSelection::All);
    assert!(in_provider_row(
        &catalog,
        &all,
        &QuotaScope::model("codex", "gpt-6.2-luna")
    ));
    assert!(!in_provider_row(
        &catalog,
        &PeerGrant::Full,
        &QuotaScope::provider("codex")
    ));
}

/// `codex_shared` with a daily limit on gpt-6.2-sol holding `reserved`.
fn with_limit(revision: &str, reserved: u64) -> Value {
    let mut a = access(revision, codex_shared());
    a["outgoing"]["quotas"] = json!([{
        "scope": { "provider_id": "codex", "model_id": "gpt-6.2-sol" },
        "limit": { "kind": "finite", "limit_tokens": "2000000", "window": "daily" },
        "active": true,
        "usage": { "known_tokens": "100", "estimated_tokens": "0",
                   "has_unknown_usage": false, "reserved_tokens": reserved.to_string(),
                   "window_started_at": "2026-11-29T00:00:00Z" }
    }]);
    a
}

/// A reset refused while a request used the limit: the notice ends when
/// a read after the refusal shows nothing held, even when the state the
/// app had already showed nothing held.
#[gpui_kit::test]
fn the_busy_notice_ends_on_a_fresh_read(cx: &mut gpui_kit::TestAppContext) {
    let h = harness(cx);
    moved_on(&h, with_limit("r2", 0), cx);
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            app.sharing_write(
                "test-agent",
                "peer-a-id",
                Op::Reset(sol()),
                &Write::Reset(sol()),
                cx,
            )
        })
    });
    cx.run_until_parked();
    let reset = h.next();
    h.reply(
        &reset,
        json!({ "code": -32000, "message": "quota in use", "data": {
            "code": "mesh_quota_in_flight",
            "scope": { "provider_id": "codex", "model_id": "gpt-6.2-sol" } } }),
        cx,
    );
    let key = ("peer-a-id".to_string(), Op::Reset(sol()));
    h.render(cx);
    assert!(cx.update(|cx| h.app.read(cx).mesh.sharing.busy_refusals.contains_key(&key)));
    // The read after the refusal: still held.
    let read = h.next();
    h.reply(&read, with_limit("r2", 4000), cx);
    h.render(cx);
    assert!(cx.update(|cx| h.app.read(cx).mesh.sharing.errors.contains_key(&key)));
    // Released without settling anything: the notice goes.
    moved_on(&h, with_limit("r2", 0), cx);
    h.render(cx);
    cx.update(|cx| {
        let app = h.app.read(cx);
        assert!(!app.mesh.sharing.busy_refusals.contains_key(&key));
        assert!(!app.mesh.sharing.errors.contains_key(&key));
    });
    // Released before the first read after another refusal: that read
    // already ends it.
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            app.sharing_write(
                "test-agent",
                "peer-a-id",
                Op::Reset(sol()),
                &Write::Reset(sol()),
                cx,
            )
        })
    });
    cx.run_until_parked();
    let reset = h.next();
    h.reply(
        &reset,
        json!({ "code": -32000, "message": "quota in use", "data": {
            "code": "mesh_quota_in_flight" } }),
        cx,
    );
    let read = h.next();
    h.reply(&read, with_limit("r2", 0), cx);
    h.render(cx);
    assert!(cx.update(|cx| !h.app.read(cx).mesh.sharing.errors.contains_key(&key)));
}

/// The busy notice lasts while the refused request holds tokens.
#[test]
fn the_busy_notice_follows_the_held_tokens() {
    let quota = |used: u64, reserved: u64, window: &str| -> PeerQuota {
        serde_json::from_value(json!({
            "scope": { "provider_id": "codex" },
            "limit": { "kind": "finite", "limit_tokens": "1000", "window": "daily" },
            "active": true,
            "usage": { "known_tokens": used.to_string(), "estimated_tokens": "0",
                       "has_unknown_usage": false,
                       "reserved_tokens": reserved.to_string(),
                       "window_started_at": window }
        }))
        .unwrap()
    };
    // Refused when reads up to 1 were done: read 1 is the old state.
    let mut hold = Hold::new(2);
    assert!(!hold.follow(Some(&quota(10, 0, "d1")), 1), "not fresh");
    // The first fresh read shows the reservation: it is watched.
    assert!(!hold.follow(Some(&quota(10, 50, "d1")), 2));
    // Settled in part, tokens still held: not over.
    assert!(!hold.follow(Some(&quota(20, 30, "d1")), 3));
    // Released without settling anything: over.
    assert!(hold.clone().follow(Some(&quota(20, 0, "d1")), 4));
    // A new window, or the limit gone: over.
    assert!(hold.clone().follow(Some(&quota(20, 30, "d2")), 4));
    assert!(hold.clone().follow(None, 4));
    // Released before the first fresh read (the old state showed nothing
    // held either): that read ends it.
    let mut early = Hold::new(2);
    assert!(!early.follow(Some(&quota(10, 0, "d1")), 1));
    assert!(early.follow(Some(&quota(10, 0, "d1")), 2));
}

// ---- the machine dialog (redesign-gpui-mesh-page 4.1, 4.2)

fn bounds(
    h: &Harness,
    cx: &mut gpui_kit::TestAppContext,
    id: &'static str,
) -> Option<gpui_kit::Bounds<gpui_kit::Pixels>> {
    gpui_kit::VisualTestContext::from_window(h.handle, cx).debug_bounds(id)
}

/// The dialog is as tall as its content, never past its limit; an
/// unsaved change brings the save bar, which stays inside it.
#[gpui_kit::test]
fn the_dialog_fits_its_content_up_to_its_limit(cx: &mut gpui_kit::TestAppContext) {
    let h = harness(cx);
    h.render(cx);
    let empty = bounds(&h, cx, "machine-dialog").expect("the dialog");
    assert!(
        empty.size.height < gpui_kit::px(super::MODAL_H - 100.),
        "No access fits its few rows: {empty:?}"
    );
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            app.edit_draft("peer-a-id", cx, |d| d.set_mode("custom"));
        })
    });
    h.render(cx);
    let custom = bounds(&h, cx, "machine-dialog").expect("the dialog");
    assert!(custom.size.height > empty.size.height, "grows with Custom");
    assert!(custom.size.height <= gpui_kit::px(super::MODAL_H));
    let bar = bounds(&h, cx, "machine-save-bar").expect("the save bar");
    assert!(
        bar.bottom() <= custom.bottom() + gpui_kit::px(1.),
        "inside the dialog"
    );
}

/// The Full warning wraps inside the dialog instead of running past its
/// edge, where the end of the sentence could not be read.
#[gpui_kit::test]
fn full_warning_wraps_inside_the_dialog(cx: &mut gpui_kit::TestAppContext) {
    let h = harness(cx);
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            app.edit_draft("peer-a-id", cx, |d| d.set_mode("full"));
        })
    });
    h.render(cx);
    let warning = bounds(&h, cx, "full-warning").expect("the Full warning");
    // The box is as wide as the dialog either way, so its width shows
    // nothing: text that does not wrap stays on one line (about 40px
    // with padding) and runs past its right edge.
    assert!(
        warning.size.height > gpui_kit::px(50.),
        "one line: {warning:?}"
    );
}

fn close_top(h: &Harness, cx: &mut gpui_kit::TestAppContext) -> bool {
    cx.update(|cx| h.app.update(cx, |app, cx| app.close_topmost(cx)))
}

/// The page with the machine dialog closed (the harness opens it).
fn closed(h: &Harness, cx: &mut gpui_kit::TestAppContext) {
    cx.update(|cx| h.app.update(cx, |app, _| app.mesh.sharing.open = None));
    h.render(cx);
}

#[gpui_kit::test]
fn a_machine_opens_in_a_dialog_and_escape_returns_focus(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;
    let h = harness(cx);
    closed(&h, cx);
    assert!(bounds(&h, cx, "machine-dialog").is_none());
    let row = bounds(&h, cx, "peer-row-peer-a-id").expect("the machine's row");
    let mut vcx = gpui_kit::VisualTestContext::from_window(h.handle, cx);
    vcx.simulate_click(row.center(), gpui_kit::Modifiers::none());
    vcx.run_until_parked();
    h.render(cx);
    // The dialog is over the page; the list keeps its row.
    assert!(bounds(&h, cx, "machine-dialog").is_some());
    assert!(bounds(&h, cx, "peer-row-peer-a-id").is_some());
    assert!(close_top(&h, cx), "Escape closes the dialog");
    h.render(cx);
    assert!(bounds(&h, cx, "machine-dialog").is_none());
    assert!(bounds(&h, cx, "peer-row-peer-a-id").is_some());
    let focused = cx
        .update_window(h.handle, |_, window, cx| {
            h.app.update(cx, |app, cx| {
                app.mesh
                    .sharing
                    .row_focus_for_test("peer-a-id", cx)
                    .is_focused(window)
            })
        })
        .unwrap();
    assert!(focused, "focus is back on the row");
}

#[gpui_kit::test]
fn a_plain_machine_row_gets_the_focus_back(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;
    let h = harness(cx);
    // An agent without mesh access v1: the plain list.
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            app.store.update(cx, |s, _| {
                let rt = s.runtime_mut_for_test("test-agent");
                rt.connection.capabilities = Some(json!({ "features": { "mesh": true } }));
                if !rt.mesh_state.mesh_nodes.iter().any(|n| n.id == "peer-a-id") {
                    rt.mesh_state
                        .mesh_nodes
                        .push(crate::store::types::mesh::MeshNode {
                            id: "peer-a-id".into(),
                            label: "thor".into(),
                            active_sessions: 0,
                            capabilities: Vec::new(),
                            transport: String::new(),
                        });
                }
            });
            app.mesh.sharing.open_machine("peer-a-id");
        })
    });
    h.render(cx);
    assert!(close_top(&h, cx), "Escape closes the dialog");
    h.render(cx);
    let focused = cx
        .update_window(h.handle, |_, window, cx| {
            h.app.update(cx, |app, cx| {
                app.mesh
                    .sharing
                    .row_focus_for_test("peer-a-id", cx)
                    .is_focused(window)
            })
        })
        .unwrap();
    assert!(focused, "focus is back on the plain row");
}

#[gpui_kit::test]
fn escape_closes_only_the_top_layer(cx: &mut gpui_kit::TestAppContext) {
    let h = harness(cx);
    cx.update(|cx| {
        h.app.update(cx, |app, _| {
            app.mesh.action = Some(super::super::mesh::MeshAction::Revoke {
                agent: "test-agent".into(),
                invite_id: "i1".into(),
                name: "studio.local".into(),
            });
            app.mesh.sharing.models_modal = Some(("peer-a-id".into(), "codex".into()));
        })
    });
    let open = |cx: &mut gpui_kit::TestAppContext| {
        cx.update(|cx| h.app.read(cx).mesh.sharing.open.is_some())
    };
    // The confirmation closes first, and only it.
    assert!(close_top(&h, cx));
    assert!(cx.update(|cx| h.app.read(cx).mesh.action.is_none()));
    assert!(open(cx) && cx.update(|cx| h.app.read(cx).mesh.sharing.models_modal.is_some()));
    // Then the models dialog, then the machine dialog.
    assert!(close_top(&h, cx));
    assert!(cx.update(|cx| h.app.read(cx).mesh.sharing.models_modal.is_none()));
    assert!(open(cx));
    assert!(close_top(&h, cx));
    assert!(!open(cx));
}

#[gpui_kit::test]
fn show_their_sessions_includes_the_peer(cx: &mut gpui_kit::TestAppContext) {
    let h = harness(cx);
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            app.store
                .update(cx, |s, cx| s.set_show_remote_sessions(true, cx))
        })
    });
    h.render(cx);
    assert!(bounds(&h, cx, "machine-sessions-disabled-reason").is_none());
    let switch = bounds(&h, cx, "machine-show-sessions").expect("the switch");
    let mut vcx = gpui_kit::VisualTestContext::from_window(h.handle, cx);
    vcx.simulate_click(switch.center(), gpui_kit::Modifiers::none());
    vcx.run_until_parked();
    let included = cx.update(|cx| {
        h.app
            .read(cx)
            .store
            .read(cx)
            .prefs()
            .remote_session_peers
            .contains(&"peer-a-id".to_string())
    });
    assert!(included);
}

#[gpui_kit::test]
fn their_sessions_switch_says_why_it_is_disabled(cx: &mut gpui_kit::TestAppContext) {
    let h = harness(cx);
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            app.store
                .update(cx, |s, cx| s.set_show_remote_sessions(false, cx))
        })
    });
    h.render(cx);
    assert!(bounds(&h, cx, "machine-sessions-disabled-reason").is_some());
    let switch = bounds(&h, cx, "machine-show-sessions").expect("the switch");
    let mut vcx = gpui_kit::VisualTestContext::from_window(h.handle, cx);
    vcx.simulate_click(switch.center(), gpui_kit::Modifiers::none());
    vcx.run_until_parked();
    let included = cx.update(|cx| {
        h.app
            .read(cx)
            .store
            .read(cx)
            .prefs()
            .remote_session_peers
            .is_empty()
    });
    assert!(included, "a disabled switch changes nothing");
}

#[gpui_kit::test]
fn an_unsaved_draft_survives_closing_the_dialog(cx: &mut gpui_kit::TestAppContext) {
    let h = harness(cx);
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            app.edit_draft("peer-a-id", cx, |d| d.set_mode("full"));
        })
    });
    h.render(cx);
    assert!(close_top(&h, cx));
    h.render(cx);
    assert!(bounds(&h, cx, "machine-dialog").is_none());
    assert!(cx.update(|cx| h.app.read(cx).mesh.sharing.drafts.contains_key("peer-a-id")));
    assert!(
        bounds(&h, cx, "peer-unsaved-peer-a-id").is_some(),
        "the row says it has unsaved changes"
    );
    // Reopened: the draft is still there.
    cx.update(|cx| {
        h.app
            .update(cx, |app, _| app.mesh.sharing.open_machine("peer-a-id"))
    });
    h.render(cx);
    assert!(cx.update(|cx| h.app.read(cx).mesh.sharing.drafts["peer-a-id"].can_save()));
}

#[gpui_kit::test]
fn choosing_custom_does_not_move_the_machine_dialog(cx: &mut gpui_kit::TestAppContext) {
    let h = harness(cx);
    let before = bounds(&h, cx, "machine-dialog").expect("the dialog");
    cx.update(|cx| {
        h.app.update(cx, |app, cx| {
            app.edit_draft("peer-a-id", cx, |d| d.set_mode("custom"));
        })
    });
    h.render(cx);
    let after = bounds(&h, cx, "machine-dialog").expect("the dialog");
    assert_eq!(
        (after.origin, after.size.width),
        (before.origin, before.size.width),
        "grows downward only"
    );
}

/// Sharing a long list of models: whatever the window and the interface size,
/// the dialog keeps inside the window with its close button, search and Done,
/// and only the list scrolls.
#[gpui_kit::test]
fn the_models_dialog_fits_a_small_window(cx: &mut gpui_kit::TestAppContext) {
    use crate::ui::test_window::{fit, scroll};
    use gpui_kit::{AppContext as _, px};
    let h = harness(cx);
    let models: Vec<Value> = (0..40)
        .map(|i| json!({ "model_id": format!("model-{i:02}"), "finite_quota_supported": true }))
        .collect();
    h.app.update(cx, |app, cx| {
        app.store.update(cx, |s, _| {
            let access = json!({ "version": 1, "peer_id": "peer-a-id",
                "outgoing": { "revision": "r1", "grant": codex_shared(), "quotas": [] },
                "incoming": { "status": "unavailable" },
                "shareable_catalog": [{ "provider_id": "codex", "models": models }] });
            s.runtime_mut_for_test("test-agent")
                .mesh_state
                .sharing
                .get_mut("peer-a-id")
                .unwrap()
                .access = serde_json::from_value(access).unwrap();
        });
    });
    for at in [
        (16., 1300., 860.),
        (16., 900., 560.),
        (24., 900., 560.),
        (28., 900., 560.),
        (32., 900., 700.),
        (32., 1300., 860.),
    ] {
        cx.update_window(h.handle, |_, window, cx| {
            h.app.update(cx, |app, cx| {
                app.open_models_modal("peer-a-id", "codex", window, cx)
            })
        })
        .unwrap();
        fit(cx, h.handle, &h.app, at);
        let (ui, width, height) = at;
        let part = |cx: &mut gpui_kit::TestAppContext, id: &'static str| {
            bounds(&h, cx, id).unwrap_or_else(|| panic!("{at:?}: {id}"))
        };
        let card = part(cx, "share-models-card");
        assert!(
            card.left() >= px(0.)
                && card.top() >= px(0.)
                && card.right() <= px(width)
                && card.bottom() <= px(height),
            "{at:?}: {card:?}"
        );
        if at == (16., 1300., 860.) {
            assert_eq!(card.size, gpui_kit::size(px(520.), px(600.)));
        }
        let fixed = [
            "share-models-close",
            "share-models-search",
            "share-models-done",
        ];
        let before = fixed.map(|id| part(cx, id));
        for (id, b) in fixed.iter().zip(before) {
            assert!(b.is_contained_within(&card), "{at:?}: {id} at {b:?}");
        }
        let list = part(cx, "share-models-list");
        assert!(list.top() >= before[1].bottom() && list.bottom() <= before[2].top());
        assert!(list.size.height >= px(ui * 3.), "{at:?}: {list:?}");

        // The last model is reached, and only the list moved.
        scroll(cx, h.handle, list.center(), 9000.);
        let last = part(cx, "share-model-39");
        assert!(
            last.is_contained_within(&list),
            "{at:?}: {last:?} in {list:?}"
        );
        assert_eq!(before, fixed.map(|id| part(cx, id)));
        gpui_kit::VisualTestContext::from_window(h.handle, cx)
            .simulate_click(last.center(), gpui_kit::Modifiers::none());
        cx.update(|cx| {
            h.app.update(cx, |app, _| {
                let draft = app.mesh.sharing.drafts.remove("peer-a-id").unwrap();
                let picked = serde_json::to_string(&draft.grant).unwrap();
                assert!(picked.contains("model-39"), "{at:?}: {picked}");
            })
        });
        h.render(cx);
        gpui_kit::VisualTestContext::from_window(h.handle, cx)
            .simulate_click(before[2].center(), gpui_kit::Modifiers::none());
        cx.update(|cx| assert!(h.app.read(cx).mesh.sharing.models_modal.is_none(), "{at:?}"));
    }
}
