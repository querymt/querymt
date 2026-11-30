//! Usage for one explicitly routed model. Never consult local provider accounts.
use super::accounts::{STALE_AFTER_MS, UsageLevel, limit_label, percent_label, resets_label};
use super::mesh_access::{
    AccessMode, Incoming, ModelSelection, PeerSharing, QuotaLimit, QuotaWindow, usage_fraction,
    usage_line,
};
use super::{AgentsStore, Model};
use crate::util::{now_ms, parse_rfc3339_ms};
use gpui_kit::Context;
use querymt::plugin::UsageLimit;
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;

const METHOD: &str = "querymt/mesh/providerAccountUsage";
#[derive(Clone, Debug, Deserialize)]
pub(super) struct HostUsage {
    fetched_at: i64,
    limits: Vec<UsageLimit>,
    plan: Option<String>,
}
#[derive(Clone, Debug, Default)]
pub(super) struct CachedHost {
    requested: f64,
    value: Option<HostUsage>,
}
pub(super) type HostCache = HashMap<(String, String), CachedHost>;

pub(crate) struct RemoteUsage {
    pub headline: Option<(String, UsageLimit)>,
    pub details: Vec<String>,
}
impl RemoteUsage {
    fn consider(&mut self, source: &str, limit: UsageLimit) {
        if self.headline.as_ref().is_none_or(|(_, prev)| {
            limit
                .reached
                .cmp(&prev.reached)
                .then_with(|| limit.used_percent.total_cmp(&prev.used_percent))
                .is_gt()
        }) {
            self.headline = Some((source.into(), limit));
        }
    }
    pub fn level(&self) -> Option<UsageLevel> {
        self.headline.as_ref().map(|(_, l)| UsageLevel::of(l))
    }
}

fn fresh(at: f64, now: f64) -> bool {
    (0.0..STALE_AFTER_MS).contains(&(now - at))
}
fn select(state: &PeerSharing, model: &Model, now: f64) -> Option<RemoteUsage> {
    let access = state.access.as_ref()?;
    if model.node_id.as_deref() != Some(&access.peer_id) {
        return None;
    }
    let Incoming::Granted { effective, quotas } = access.incoming.as_ref()? else {
        return None;
    };
    if effective.mode == AccessMode::Custom
        && !effective.providers.iter().any(|p| {
            p.provider_id == model.provider
                && match &p.models {
                    ModelSelection::All => true,
                    ModelSelection::Selected { model_ids } => {
                        model.model != "*" && model_ids.contains(&model.model)
                    }
                }
        })
    {
        return None;
    }
    let mut out = RemoteUsage {
        headline: None,
        details: vec![],
    };
    for q in quotas.iter().filter(|q| {
        state.error.is_none()
            && state.verified_at_ms.is_some_and(|at| fresh(at, now))
            && effective.mode == AccessMode::Custom
            && q.active
            && q.scope.provider_id == model.provider
            && q.scope
                .model_id
                .as_ref()
                .is_none_or(|m| model.model != "*" && m == &model.model)
    }) {
        let QuotaLimit::Finite { window, .. } = q.limit else {
            continue;
        };
        let reset = q.usage.next_reset_at.as_deref().and_then(parse_rfc3339_ms);
        if (window != QuotaWindow::Manual && reset.is_none())
            || reset.is_some_and(|s| s <= now)
            || q.usage.available_tokens.is_none()
            || q.usage.reserved_tokens.is_none()
        {
            continue;
        }
        out.details.push(format!(
            "Mesh grant · {} · {}: {}",
            q.scope.label(),
            window.label(),
            usage_line(q, now)
        ));
        if !q.usage.has_unknown_usage || q.exhausted() {
            let mut limit = UsageLimit::new(q.scope.key(), f64::from(usage_fraction(q)?) * 100.)
                .with_reached(q.exhausted());
            limit.resets_at = reset.map(|s| (s / 1000.) as i64);
            out.consider("Mesh grant", limit);
        }
    }
    if let Some(host) = state
        .host_usage
        .get(&(model.provider.clone(), model.model.clone()))
        .and_then(|c| c.value.as_ref())
        .filter(|s| fresh(s.fetched_at as f64 * 1000., now))
    {
        if let Some(plan) = &host.plan {
            out.details.push(format!("Host account · {plan}"));
        }
        for limit in &host.limits {
            if limit.scope.is_some() || limit.resets_at.is_some_and(|s| s as f64 * 1000. <= now) {
                continue;
            }
            let mut line = format!(
                "Host account · {}: {}",
                limit_label(limit),
                percent_label(limit.used_percent)
            );
            if let Some(r) = resets_label(limit.resets_at, (now / 1000.) as i64) {
                line.push_str(" · ");
                line.push_str(&r);
            }
            out.details.push(line);
            out.consider("Host account", limit.clone());
        }
    }
    (!out.details.is_empty()).then_some(out)
}
impl AgentsStore {
    pub(crate) fn remote_usage(&self, agent: &str, m: &Model) -> Option<RemoteUsage> {
        if !self.runtime(agent)?.is_connected() {
            return None;
        }
        select(
            self.peer_sharing(agent, m.node_id.as_deref()?)?,
            m,
            now_ms(),
        )
    }
    pub(crate) fn load_remote_usage(&mut self, id: &str, models: &[Model], cx: &mut Context<Self>) {
        let now = now_ms();
        if !models.iter().any(|m| m.node_id.is_some()) || !self.mesh_access_supported(id) {
            return;
        }
        // Wake observers, not the network: only surfaces still displaying remote
        // models request another read. One timer serves all rows on this agent.
        const WAKE: &str = "remote-usage-clock";
        if let Some(rt) = self.runtime.get_mut(id)
            && rt.is_connected()
            && rt.pending.insert(WAKE.into())
        {
            let (id, generation) = (id.to_owned(), rt.generation);
            rt.tasks.push(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(1))
                    .await;
                let _ = this.update(cx, |s, cx| {
                    if let Some(rt) = s.live(&id, generation) {
                        rt.pending.remove(WAKE);
                        cx.notify();
                    }
                });
            }));
            rt.tasks.retain(|t| !t.is_ready());
        }
        for m in models {
            let Some(peer) = m.node_id.as_deref() else {
                continue;
            };
            if !self
                .peer_sharing(id, peer)
                .is_some_and(|s| s.loading || s.last_attempt_ms.is_some_and(|at| now-at<3000.) || s.verified_at_ms.is_some_and(|t| fresh(t, now)) && !s.access.as_ref().and_then(|a|a.incoming.as_ref()).is_some_and(|a|matches!(a,Incoming::Granted{quotas,..} if quotas.iter().any(|q| q.active && q.usage.next_reset_at.as_deref().and_then(parse_rfc3339_ms).is_some_and(|end| end<=now && end>s.verified_at_ms.unwrap_or_default())))))
            {
                self.load_peer_sharing(id, peer, cx);
            }
            let Some(rt) = self.runtime.get_mut(id) else {
                continue;
            };
            if !rt.is_connected() || !rt.supports_method(METHOD) || m.model == "*" {
                continue;
            }
            let Some(rpc) = rt.rpc.clone() else {
                continue;
            };
            let host = &mut rt.sharing.entry(peer.into()).or_default().host_usage;
            let key = (m.provider.clone(), m.model.clone());
            if host.get(&key).is_some_and(|c| {
                now - c.requested < 3000.
                    || c.value.as_ref().map_or_else(
                        || fresh(c.requested, now),
                        |v| {
                            fresh(v.fetched_at as f64 * 1000., now)
                                && !v.limits.iter().any(|l| {
                                    l.resets_at.is_some_and(|end| {
                                        (end as f64 * 1000.) <= now
                                            && (end as f64 * 1000.) > c.requested
                                    })
                                })
                        },
                    )
            }) {
                continue;
            }
            host.insert(
                key.clone(),
                CachedHost {
                    requested: now,
                    value: None,
                },
            );
            let (id, peer, generation) = (id.to_owned(), peer.to_owned(), rt.generation);
            let task = cx.spawn(async move |this, cx| {
                let answer = rpc
                    .request(
                        &format!("_{METHOD}"),
                        json!({"node_id":peer,"provider_id":key.0,"model_id":key.1}),
                    )
                    .await
                    .ok();
                let _ = this.update(cx, |store, cx| {
                    let Some(entry) = store
                        .live(&id, generation)
                        .and_then(|rt| rt.sharing.get_mut(&peer))
                        .and_then(|s| s.host_usage.get_mut(&key))
                        .filter(|e| e.requested == now)
                    else {
                        return;
                    };
                    entry.value = answer
                        .filter(|v| {
                            v["node_id"].as_str() == Some(&peer)
                                && v["provider_id"].as_str() == Some(&key.0)
                                && v["model_id"].as_str() == Some(&key.1)
                        })
                        .and_then(|mut v| serde_json::from_value(v["usage"].take()).ok());
                    cx.notify();
                });
            });
            rt.tasks.push(task);
            rt.tasks.retain(|t| !t.is_ready());
        }
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    use super::*;
    // All four rows are on one synthetic peer; no network requests or credentials.
    // One local row is listed first so both layouts can be compared in one picker.
    pub(crate) fn seed(store: &mut AgentsStore, id: &str, now: f64) {
        super::super::launch::add_models_for_test(
            store,
            json!([{"id":"local/reference","label":"Local reference","provider":"local","model":"reference"}]),
        );
        let models = ["Grant only", "Host only", "Both sources", "Blocked"];
        let rows: Vec<_> = models.iter().enumerate().map(|(i,name)|json!({"id":format!("provider/model-{i}"),"label":name,"provider":"provider","model":format!("model-{i}"),"node_id":"fixture-peer","node_label":"inference-gpu-worker-07.eu-central-1.research.example.test"})).collect();
        super::super::launch::add_models_for_test(store, json!(rows));
        let s = store
            .runtime_mut_for_test(id)
            .sharing
            .entry("fixture-peer".into())
            .or_default();
        let quotas:Vec<_>=[(0,21),(2,35),(3,52)].into_iter().map(|(i,n)|json!({"scope":{"provider_id":"provider","model_id":format!("model-{i}")},"active":true,"limit":{"kind":"finite","limit_tokens":"100","window":"manual"},"usage":{"known_tokens":n.to_string(),"estimated_tokens":"1","reserved_tokens":"2","available_tokens":(97-n).to_string(),"has_unknown_usage":false}})).collect();
        s.access=Some(serde_json::from_value(json!({"version":1,"peer_id":"fixture-peer","outgoing":{"revision":"0","grant":{"mode":"none"},"quotas":[]},"incoming":{"status":"granted","effective":{"mode":"custom","filesystem":false,"shell":false,"sessions":false,"providers":[{"provider_id":"provider","models":{"mode":"all"}}]},"quotas":quotas}})).unwrap());
        s.verified_at_ms = Some(now);
        for (i, v) in [(1, 42.), (2, 86.), (3, 12.)] {
            s.host_usage.insert(
                ("provider".into(), format!("model-{i}")),
                CachedHost {
                    requested: now,
                    value: Some(HostUsage {
                        plan: Some("Pro".into()),
                        fetched_at: (now / 1000.) as i64,
                        limits: vec![
                            UsageLimit::new("weekly", v)
                                .with_reached(i == 3)
                                .with_resets_at((now / 1000.) as i64 + 7200),
                        ],
                    }),
                },
            );
        }
    }
    /// Each remote model is read once while its answer is fresh; an answer is
    /// kept only for the peer, provider and model it was asked about; an agent
    /// without the method is never asked.
    #[gpui_kit::test]
    fn host_usage_is_read_once_and_kept_only_for_its_binding(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        const PEER: &str = "12D3KooWPeer";
        let mut store = super::super::automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test("test-agent");
        store.runtime_mut_for_test("test-agent").capabilities = Some(json!({
            "mesh_access_version": 1,
            "methods": [super::super::mesh_access::GET, super::METHOD],
        }));
        super::super::launch::add_models_for_test(
            &mut store,
            json!(
                ["a", "b", "c"].map(|m| json!({"id": format!("p/{m}"), "provider": "p",
                "model": m, "node_id": PEER}))
            ),
        );
        let store = cx.new(|_| store);
        let remote = |s: &AgentsStore| -> Vec<Model> {
            let on_peer = |m: &&Model| m.node_id.as_deref() == Some(PEER);
            s.models("test-agent")
                .iter()
                .filter(on_peer)
                .cloned()
                .collect()
        };
        let models =
            |cx: &mut gpui_kit::TestAppContext| store.read_with(cx, |s, _| remote(s)[..2].to_vec());
        let drain = || {
            std::iter::from_fn(|| requests.try_recv().ok())
                .map(|r| serde_json::from_str::<serde_json::Value>(&r).unwrap())
                .collect::<Vec<_>>()
        };
        let reply = |request: &serde_json::Value, result: serde_json::Value| {
            rpc.handle(&json!({ "id": request["id"], "result": result }).to_string());
        };

        let first = models(cx);
        store.update(cx, |s, cx| s.load_remote_usage("test-agent", &first, cx));
        cx.run_until_parked();
        let sent = drain();
        let reads: Vec<_> = sent
            .iter()
            .filter(|r| r["method"] == format!("_{}", super::METHOD))
            .collect();
        assert_eq!(
            reads
                .iter()
                .map(|r| r["params"].clone())
                .collect::<Vec<_>>(),
            ["a", "b"].map(|m| json!({"node_id": PEER, "provider_id": "p", "model_id": m}))
        );
        let access = sent
            .iter()
            .find(|r| r["method"] == "_querymt/mesh/getPeerAccess")
            .expect("the grant is read alongside");
        reply(
            access,
            json!({"version": 1, "peer_id": PEER,
            "outgoing": {"revision": "0", "grant": {"mode": "none"}, "quotas": []},
            "incoming": {"status": "granted", "effective": {"mode": "custom",
                "filesystem": false, "shell": false, "sessions": false,
                "providers": [{"provider_id": "p", "models": {"mode": "all"}}]}, "quotas": []}}),
        );
        let now = crate::store::accounts::now_secs();
        let usage = json!({"fetched_at": now, "plan": "Pro",
            "limits": [{"id": "weekly", "used_percent": 40.0, "resets_at": now + 3600, "reached": false}]});
        reply(
            reads[0],
            json!({"node_id": PEER, "provider_id": "p", "model_id": "a", "usage": usage}),
        );
        // Answered for another model: not filed under `b`.
        reply(
            reads[1],
            json!({"node_id": PEER, "provider_id": "p", "model_id": "a", "usage": usage}),
        );
        cx.run_until_parked();

        store.read_with(cx, |s, _| {
            let shown = s.remote_usage("test-agent", &first[0]).expect("host usage");
            let (source, limit) = shown.headline.expect("a headline");
            assert_eq!(
                (source.as_str(), limit.used_percent),
                ("Host account", 40.0)
            );
            assert!(shown.details.contains(&"Host account · Pro".to_string()));
            assert!(s.remote_usage("test-agent", &first[1]).is_none());
        });

        // Fresh answers and the fresh grant are reused.
        store.update(cx, |s, cx| s.load_remote_usage("test-agent", &first, cx));
        cx.run_until_parked();
        assert!(drain().is_empty());

        // An agent without the method: a new model is not read.
        store.update(cx, |s, cx| {
            s.runtime_mut_for_test("test-agent").capabilities = Some(
                json!({"mesh_access_version": 1, "methods": [super::super::mesh_access::GET]}),
            );
            let third = remote(s)[2..].to_vec();
            s.load_remote_usage("test-agent", &third, cx);
        });
        cx.run_until_parked();
        assert!(
            drain()
                .iter()
                .all(|r| r["method"] != format!("_{}", super::METHOD))
        );
    }

    #[test]
    fn each_source_expires_independently_but_denial_hides_both() {
        let mut store = super::super::automations::schedule_ui_fixture();
        let now = 1_000_000.;
        seed(&mut store, "test-agent", now);
        let model = store
            .models("test-agent")
            .iter()
            .find(|m| m.model == "model-2")
            .unwrap();
        let mut s = store
            .peer_sharing("test-agent", "fixture-peer")
            .unwrap()
            .clone();
        s.verified_at_ms = Some(now - STALE_AFTER_MS);
        let selected = select(&s, model, now).unwrap();
        assert_eq!(selected.headline.unwrap().0, "Host account");
        assert!(!selected.details.iter().any(|l| l.starts_with("Mesh grant")));
        s.verified_at_ms = Some(now);
        let entry = s
            .host_usage
            .values_mut()
            .find(|c| {
                c.value
                    .as_ref()
                    .is_some_and(|v| v.limits[0].used_percent == 86.)
            })
            .unwrap();
        entry.value.as_mut().unwrap().fetched_at -= 60;
        assert_eq!(
            select(&s, model, now).unwrap().headline.unwrap().0,
            "Mesh grant"
        );
        for incoming in [
            Incoming::Denied,
            Incoming::Legacy,
            Incoming::Incompatible,
            Incoming::Unavailable,
        ] {
            s.access.as_mut().unwrap().incoming = Some(incoming);
            assert!(select(&s, model, now).is_none());
        }
    }

    #[test]
    fn source_and_reset_follow_model_and_peer_not_provider_name() {
        let mut store = super::super::automations::schedule_ui_fixture();
        let id = "test-agent";
        let now = 1_000_000.;
        seed(&mut store, id, now);
        let s = store.peer_sharing(id, "fixture-peer").unwrap();
        for (i, (source, pct, blocked)) in [
            ("Mesh grant", 24., false),
            ("Host account", 42., false),
            ("Host account", 86., false),
            ("Host account", 12., true),
        ]
        .into_iter()
        .enumerate()
        {
            let model = store
                .models(id)
                .iter()
                .find(|m| m.model == format!("model-{i}"))
                .unwrap();
            let result = select(s, model, now).unwrap();
            let (label, limit) = result.headline.unwrap();
            assert_eq!(label, source);
            assert!((limit.used_percent - pct).abs() < 0.001);
            assert_eq!(limit.reached, blocked);
            assert_eq!(limit.resets_at.is_some(), i != 0);
            assert!(select(s, model, now + STALE_AFTER_MS).is_none());
            let mut other = model.clone();
            other.node_id = Some("other".into());
            assert!(select(s, &other, now).is_none());
        }
    }
}
