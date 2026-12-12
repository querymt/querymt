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
mod tests;
