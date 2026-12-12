use super::*;

impl AgentsStore {
    pub fn create_invite(
        &mut self,
        id: &str,
        ttl: &str,
        max_uses: Option<u64>,
        mesh_name: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let mut params = json!({ "ttl": ttl });
        if let Some(n) = max_uses {
            params["max_uses"] = json!(n);
        }
        if let Some(name) = mesh_name.filter(|n| !n.trim().is_empty()) {
            params["mesh_name"] = json!(name);
        }
        // Not through `ext`: a failure belongs to the Invite dialog (which
        // keeps its choices), not to the page's error banner.
        let Some(rt) = self.runtime.get_mut(id) else {
            return;
        };
        let Some(rpc) = rt.connection.rpc.clone() else {
            rt.mesh_state.invite_error = Some("The agent is not connected.".into());
            cx.notify();
            return;
        };
        rt.mesh_state.invite_error = None;
        rt.pending.insert("invite".into());
        rt.mesh_state.invite_request += 1;
        let (generation, id, request) = (
            rt.connection.generation,
            id.to_string(),
            rt.mesh_state.invite_request,
        );
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = rpc.request("_querymt/mesh/createInvite", params).await;
            let _ = this.update(cx, |s, cx| {
                let Some(rt) = s.live(&id, generation) else {
                    return;
                };
                // The dialog that asked was closed: the invite exists (its
                // row can show the link) but is not shown, nor its failure.
                let current = rt.mesh_state.invite_request == request;
                if current {
                    rt.pending.remove("invite");
                }
                match result {
                    Ok(v) => {
                        let url = v.get("url").and_then(Value::as_str).map(str::to_owned);
                        if let (Some(url), Some(invite)) =
                            (url.clone(), v.get("invite_id").and_then(Value::as_str))
                        {
                            rt.mesh_state.invite_links.insert(invite.to_owned(), url);
                        }
                        if current {
                            rt.mesh_state.last_invite = url;
                        }
                        s.refresh_extras(&id, cx);
                    }
                    Err(err) if current => rt.mesh_state.invite_error = Some(err),
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// A single-use invite named after this machine (its host name, as the
    /// agent reports it): what the Invite dialog creates.
    pub fn create_invite_here(&mut self, id: &str, ttl: &str, cx: &mut Context<Self>) {
        let name = self
            .runtime
            .get(id)
            .and_then(|rt| rt.mesh_state.mesh.as_ref())
            .and_then(|m| m.hostname.clone());
        self.create_invite(id, ttl, Some(1), name, cx);
    }

    /// Make the link of a pending invite the one to show again. Whether this
    /// app session created that invite (the agent's list has no links).
    pub fn show_invite_link(&mut self, id: &str, invite_id: &str, cx: &mut Context<Self>) -> bool {
        let Some(rt) = self.runtime.get_mut(id) else {
            return false;
        };
        let Some(url) = rt.mesh_state.invite_links.get(invite_id).cloned() else {
            return false;
        };
        rt.mesh_state.last_invite = Some(url);
        rt.mesh_state.invite_error = None;
        cx.notify();
        true
    }

    /// Forget the last create failure (the dialog was closed or retried).
    pub fn clear_invite_error(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(rt) = self.runtime.get_mut(id) {
            rt.mesh_state.invite_error = None;
            cx.notify();
        }
    }

    pub fn revoke_invite(&mut self, id: &str, invite_id: &str, cx: &mut Context<Self>) {
        let params = json!({ "invite_id": invite_id });
        self.ext(
            id,
            &format!("revoke:{invite_id}"),
            "_querymt/mesh/revokeInvite",
            params,
            cx,
            |s, id, _, cx| s.refresh_extras(id, cx),
        );
    }

    /// Forget the shown invite, and the answer of one still being created:
    /// the Invite dialog closed or opens afresh.
    pub fn dismiss_invite(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(rt) = self.runtime.get_mut(id) {
            rt.mesh_state.last_invite = None;
            rt.mesh_state.invite_request += 1;
            rt.pending.remove("invite");
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Create invite` asks for a single-use invite named after this machine,
    /// and the link can be shown again from its pending row.
    #[gpui_kit::test]
    fn creating_an_invite_sends_name_ttl_and_one_use(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let mut store = automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test("test-agent");
        store.runtime_mut_for_test("test-agent").mesh_state.mesh = Some(MeshStatus {
            enabled: true,
            hostname: Some("studio.local".into()),
            ..Default::default()
        });
        let store = cx.new(|_| store);
        store.update(cx, |s, cx| s.create_invite_here("test-agent", "24h", cx));
        cx.run_until_parked();
        let request = next_request(&requests);
        assert_eq!(request["method"], "_querymt/mesh/createInvite");
        assert_eq!(
            request["params"],
            json!({ "ttl": "24h", "max_uses": 1, "mesh_name": "studio.local" })
        );
        rpc.handle(
            &json!({ "id": request["id"], "result": { "url": "qmt://mesh/join/T", "invite_id": "i1" } })
                .to_string(),
        );
        cx.run_until_parked();
        store.update(cx, |s, cx| {
            let rt = s.runtime("test-agent").unwrap();
            assert_eq!(
                rt.mesh_state.last_invite.as_deref(),
                Some("qmt://mesh/join/T")
            );
            s.dismiss_invite("test-agent", cx);
            assert!(s.show_invite_link("test-agent", "i1", cx));
            assert!(!s.show_invite_link("test-agent", "older", cx));
            assert_eq!(
                s.runtime("test-agent")
                    .unwrap()
                    .mesh_state
                    .last_invite
                    .as_deref(),
                Some("qmt://mesh/join/T")
            );
        });
    }

    /// The Invite dialog was closed while an invite was being created: its
    /// answers (a link or a failure) do not show in the next dialog, which
    /// starts on its form, but the created invite's link can be shown again.
    #[gpui_kit::test]
    fn a_closed_invite_dialogs_answer_stays_out_of_the_next(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let mut store = automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test("test-agent");
        let store = cx.new(|_| store);
        for answer in [
            json!({ "result": { "url": "qmt://mesh/join/T", "invite_id": "i1" } }),
            json!({ "error": { "code": -32000, "message": "mesh is full" } }),
        ] {
            store.update(cx, |s, cx| s.create_invite_here("test-agent", "24h", cx));
            cx.run_until_parked();
            // Past the re-read that followed the created invite.
            let request = std::iter::from_fn(|| requests.try_recv().ok())
                .map(|m| serde_json::from_str::<Value>(&m).unwrap())
                .find(|m| m["method"] == "_querymt/mesh/createInvite")
                .expect("the create request");
            // Closed, then opened again before the answer.
            store.update(cx, |s, cx| s.dismiss_invite("test-agent", cx));
            let mut reply = answer.clone();
            reply["id"] = request["id"].clone();
            rpc.handle(&reply.to_string());
            cx.run_until_parked();
            store.read_with(cx, |s, _| {
                let rt = s.runtime("test-agent").unwrap();
                assert_eq!(rt.mesh_state.last_invite, None);
                assert_eq!(rt.mesh_state.invite_error, None);
                assert!(!s.is_pending("test-agent", "invite"));
            });
        }
        assert!(store.update(cx, |s, cx| s.show_invite_link("test-agent", "i1", cx)));
    }

    /// A refused invite is reported to the dialog, not the page, and the
    /// request is not pending any more.
    #[gpui_kit::test]
    fn a_failed_invite_keeps_the_choices(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let mut store = automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test("test-agent");
        let store = cx.new(|_| store);
        store.update(cx, |s, cx| s.create_invite_here("test-agent", "168h", cx));
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| s.is_pending("test-agent", "invite")));
        let request = next_request(&requests);
        rpc.handle(
            &json!({ "id": request["id"], "error": { "code": -32000, "message": "mesh is full" } })
                .to_string(),
        );
        cx.run_until_parked();
        store.read_with(cx, |s, _| {
            let rt = s.runtime("test-agent").unwrap();
            assert_eq!(rt.mesh_state.invite_error.as_deref(), Some("mesh is full"));
            assert_eq!(rt.action_error, None, "not on the page banner");
            assert_eq!(rt.mesh_state.last_invite, None);
            assert!(!s.is_pending("test-agent", "invite"));
        });
        // Trying again clears the old reason while it runs.
        store.update(cx, |s, cx| s.create_invite_here("test-agent", "168h", cx));
        assert_eq!(
            store.read_with(cx, |s, _| s
                .runtime("test-agent")
                .unwrap()
                .mesh_state
                .invite_error
                .clone()),
            None
        );
    }
}
