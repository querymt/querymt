use super::*;

impl AgentsStore {
    /// A credential changed: re-read the auth state, and every provider's
    /// account (the agent dropped its cached answers).
    pub fn after_auth_change(&mut self, id: &str, cx: &mut Context<Self>) {
        self.refresh_extras(id, cx);
        self.reload_accounts_after_auth_change(id, cx);
    }

    pub fn set_api_key(&mut self, id: &str, provider: &str, key: String, cx: &mut Context<Self>) {
        let params = json!({ "provider": provider, "api_key": key });
        self.ext(
            id,
            &format!("key:{provider}"),
            "_querymt/auth/setApiToken",
            params,
            cx,
            |s, id, _, cx| s.after_auth_change(id, cx),
        );
    }

    pub fn clear_api_key(&mut self, id: &str, provider: &str, cx: &mut Context<Self>) {
        let params = json!({ "provider": provider });
        self.ext(
            id,
            &format!("key:{provider}"),
            "_querymt/auth/clearApiToken",
            params,
            cx,
            |s, id, _, cx| s.after_auth_change(id, cx),
        );
    }

    /// Preferred credential source (`querymt/auth/setMethod`); `auto` clears it.
    pub fn set_auth_method(
        &mut self,
        id: &str,
        provider: &str,
        method: &str,
        cx: &mut Context<Self>,
    ) {
        let params = json!({ "provider": provider, "method": if method == "auto" { Value::Null } else { json!(method) } });
        self.ext(
            id,
            &format!("method:{provider}"),
            "_querymt/auth/setMethod",
            params,
            cx,
            |s, id, _, cx| s.after_auth_change(id, cx),
        );
    }

    pub fn logout_provider(&mut self, id: &str, provider: &str, cx: &mut Context<Self>) {
        let params = json!({ "provider": provider });
        self.ext(
            id,
            &format!("oauth:{provider}"),
            "_querymt/auth/logout",
            params,
            cx,
            |s, id, _, cx| s.after_auth_change(id, cx),
        );
    }

    /// Start OAuth: opens the authorization URL; redirect flows then wait for a pasted code.
    pub fn start_oauth(&mut self, id: &str, provider: &str, cx: &mut Context<Self>) {
        let provider_name = provider.to_string();
        let params = json!({ "provider": provider });
        self.ext(
            id,
            &format!("oauth:{provider}"),
            "_querymt/auth/start",
            params,
            cx,
            move |s, id, res, cx| {
                let Ok(v) = res else { return };
                if let Some(url) = v.get("authorization_url").and_then(Value::as_str) {
                    cx.open_url(url);
                }
                let flow_id = v
                    .get("flow_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let needs_code = v.get("flow_kind").and_then(Value::as_str) != Some("device_poll");
                if let Some(rt) = s.runtime.get_mut(id) {
                    rt.auth_state.oauth = Some(OAuthFlow {
                        provider: provider_name,
                        flow_id,
                        needs_code,
                    });
                }
            },
        );
    }

    /// Finish OAuth with the pasted callback URL/code (empty for device flows).
    pub fn complete_oauth(&mut self, id: &str, response: String, cx: &mut Context<Self>) {
        let Some(flow) = self
            .runtime
            .get(id)
            .and_then(|r| r.auth_state.oauth.clone())
        else {
            return;
        };
        let params = json!({ "flow_id": flow.flow_id, "response": response });
        let tag = format!("oauth:{}", flow.provider);
        self.ext(
            id,
            &tag,
            "_querymt/auth/complete",
            params,
            cx,
            |s, id, res, cx| {
                if res.is_ok()
                    && let Some(rt) = s.runtime.get_mut(id)
                {
                    rt.auth_state.oauth = None;
                }
                s.after_auth_change(id, cx);
            },
        );
    }

    pub fn cancel_oauth(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(rt) = self.runtime.get_mut(id) {
            rt.auth_state.oauth = None;
            cx.notify();
        }
    }
}
