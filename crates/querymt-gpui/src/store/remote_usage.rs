//! Usage for models served by a mesh peer. Never consult local provider accounts.
//!
//! A peer's budget has two levels. The host's provider account and the
//! grant's provider-wide quotas apply to every model of that provider, so the
//! picker shows them once, on the provider's heading. A quota the grant sets
//! on one model belongs to that model's row alone.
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
/// The host's account usage for one provider, read through one of its models.
#[derive(Clone, Debug, Default)]
pub(super) struct CachedHost {
    requested: f64,
    value: Option<HostUsage>,
}
/// Provider -> the host's account usage for it.
pub(super) type HostCache = HashMap<String, CachedHost>;

#[derive(Clone, Debug)]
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

/// Which part of a remote budget to collect.
#[derive(Clone, Copy)]
enum Part<'a> {
    /// Shared by every model of the provider: the host's account and the
    /// grant's provider-wide quotas.
    Provider,
    /// Only the quotas the grant sets on this model.
    Model(&'a str),
    /// Both: the whole budget of the model a session uses.
    All(&'a str),
}

fn fresh(at: f64, now: f64) -> bool {
    (0.0..STALE_AFTER_MS).contains(&(now - at))
}
fn select(
    state: &PeerSharing,
    peer: &str,
    provider: &str,
    part: Part,
    now: f64,
) -> Option<RemoteUsage> {
    let access = state.access.as_ref()?;
    if access.peer_id != peer {
        return None;
    }
    let Incoming::Granted { effective, quotas } = access.incoming.as_ref()? else {
        return None;
    };
    let model = match part {
        Part::Provider => None,
        Part::Model(m) | Part::All(m) => Some(m).filter(|m| *m != "*"),
    };
    let provider_level = !matches!(part, Part::Model(_));
    if effective.mode == AccessMode::Custom
        && !effective.providers.iter().any(|p| {
            p.provider_id == provider
                && match (&p.models, part) {
                    (ModelSelection::All, _) | (_, Part::Provider) => true,
                    (ModelSelection::Selected { model_ids }, _) => {
                        model.is_some_and(|m| model_ids.iter().any(|id| id == m))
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
            && q.scope.provider_id == provider
            && match q.scope.model_id.as_deref() {
                None => provider_level,
                Some(m) => model == Some(m),
            }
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
        .get(provider)
        .filter(|_| provider_level)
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
const MIN_READ_INTERVAL_MS: f64 = 3_000.;

fn next_grant_read(sharing: &PeerSharing) -> f64 {
    if sharing.loading {
        return f64::INFINITY;
    }
    let last_attempt = sharing.last_attempt_ms.unwrap_or(f64::NEG_INFINITY);
    if sharing.error.is_some() {
        return last_attempt + STALE_AFTER_MS;
    }
    let Some(verified) = sharing.verified_at_ms else {
        return last_attempt + MIN_READ_INTERVAL_MS;
    };
    let expiry = verified + STALE_AFTER_MS;
    let resets = match sharing.access.as_ref().and_then(|a| a.incoming.as_ref()) {
        Some(Incoming::Granted { quotas, .. }) => quotas.as_slice(),
        _ => &[],
    };
    resets
        .iter()
        .filter(|q| q.active)
        .filter_map(|q| q.usage.next_reset_at.as_deref().and_then(parse_rfc3339_ms))
        .filter(|&reset| reset > verified)
        .fold(expiry, f64::min)
        .max(last_attempt + MIN_READ_INTERVAL_MS)
}

fn next_host_read(cached: &CachedHost) -> f64 {
    let Some(usage) = &cached.value else {
        return cached.requested + STALE_AFTER_MS;
    };
    let fetched = usage.fetched_at as f64 * 1000.;
    let expiry = fetched.min(cached.requested) + STALE_AFTER_MS;
    usage
        .limits
        .iter()
        .filter_map(|limit| limit.resets_at.map(|reset| reset as f64 * 1000.))
        .filter(|&reset| reset > cached.requested)
        .fold(expiry, f64::min)
        .max(cached.requested + MIN_READ_INTERVAL_MS)
}

impl AgentsStore {
    fn remote(&self, agent: &str, peer: &str, provider: &str, part: Part) -> Option<RemoteUsage> {
        if !self.runtime(agent)?.is_connected() {
            return None;
        }
        select(
            self.peer_sharing(agent, peer)?,
            peer,
            provider,
            part,
            now_ms(),
        )
    }
    /// The whole budget of a remote model: what a session using it spends.
    pub(crate) fn remote_usage(&self, agent: &str, m: &Model) -> Option<RemoteUsage> {
        let peer = m.node_id.as_deref()?;
        self.remote(agent, peer, &m.provider, Part::All(&m.model))
    }
    /// What every model of `provider` on `peer` shares.
    pub(crate) fn remote_provider_usage(
        &self,
        agent: &str,
        peer: &str,
        provider: &str,
    ) -> Option<RemoteUsage> {
        self.remote(agent, peer, provider, Part::Provider)
    }
    /// Only what the grant sets on this one model.
    pub(crate) fn remote_model_usage(&self, agent: &str, m: &Model) -> Option<RemoteUsage> {
        let peer = m.node_id.as_deref()?;
        self.remote(agent, peer, &m.provider, Part::Model(&m.model))
    }
    pub(crate) fn load_remote_usage(&mut self, id: &str, models: &[Model], cx: &mut Context<Self>) {
        let now = now_ms();
        if !models.iter().any(|m| m.node_id.is_some()) || !self.mesh_access_supported(id) {
            return;
        }
        let mut next = f64::INFINITY;
        for m in models {
            let Some(peer) = m.node_id.as_deref() else {
                continue;
            };
            let grant = self
                .peer_sharing(id, peer)
                .map_or(f64::NEG_INFINITY, next_grant_read);
            if grant <= now {
                self.load_peer_sharing(id, peer, cx);
            } else {
                next = next.min(grant);
            }
            let Some(rt) = self.runtime.get_mut(id) else {
                continue;
            };
            if !rt.is_connected() || !rt.supports_method(METHOD) || m.model == "*" {
                continue;
            }
            let Some(rpc) = rt.connection.rpc.clone() else {
                continue;
            };
            let host = &mut rt
                .mesh_state
                .sharing
                .entry(peer.into())
                .or_default()
                .host_usage;
            // One read per provider: its account is the same for every model.
            let key = (m.provider.clone(), m.model.clone());
            if let Some(at) = host.get(&key.0).map(next_host_read).filter(|&at| at > now) {
                next = next.min(at);
                continue;
            }
            host.insert(
                key.0.clone(),
                CachedHost {
                    requested: now,
                    value: None,
                },
            );
            let (id, peer, generation) = (id.to_owned(), peer.to_owned(), rt.connection.generation);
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
                        .and_then(|rt| rt.mesh_state.sharing.get_mut(&peer))
                        .and_then(|s| s.host_usage.get_mut(&key.0))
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
            rt.connection.tasks.push(task);
            rt.connection.tasks.retain(|t| !t.is_ready());
        }
        // Wake at the first reset, expiry or retry, not on a UI tick. The wake
        // itself never reads the network; only a still-visible surface can do so.
        if next.is_finite()
            && let Some(rt) = self.runtime.get_mut(id)
            && rt.is_connected()
            && rt
                .mesh_state
                .remote_usage_wake
                .as_ref()
                .is_none_or(|(at, _)| next < *at)
        {
            let (id, generation) = (id.to_owned(), rt.connection.generation);
            let delay = std::time::Duration::from_millis((next - now).ceil() as u64);
            let task = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(delay).await;
                let _ = this.update(cx, |store, cx| {
                    if let Some(rt) = store.live(&id, generation) {
                        rt.mesh_state.remote_usage_wake = None;
                        cx.notify();
                    }
                });
            });
            rt.mesh_state.remote_usage_wake = Some((next, task));
        }
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    use super::*;

    pub(crate) const PEER: &str = "fixture-peer";

    fn quota(model: Option<&str>, known: u64) -> serde_json::Value {
        let mut scope = json!({ "provider_id": "provider" });
        if let Some(model) = model {
            scope["model_id"] = json!(model);
        }
        json!({
            "scope": scope,
            "active": true,
            "limit": { "kind": "finite", "limit_tokens": "100", "window": "manual" },
            "usage": {
                "known_tokens": known.to_string(), "estimated_tokens": "1",
                "reserved_tokens": "2", "available_tokens": 97u64.saturating_sub(known).to_string(),
                "has_unknown_usage": false
            }
        })
    }

    /// One local model, and three models of one provider on a synthetic peer.
    /// The provider shares a host account (42%) and a provider-wide grant
    /// quota (33%); `model-0` has its own quota (24%), `model-1` none and
    /// `model-2` a used-up one. No network requests or credentials.
    pub(crate) fn seed(store: &mut AgentsStore, id: &str, now: f64) {
        super::super::launch::add_models_for_test(
            store,
            json!([{"id":"local/reference","label":"Local reference","provider":"local","model":"reference"}]),
        );
        let rows: Vec<_> = ["Own quota", "Provider limits only", "Own quota used up"]
            .iter()
            .enumerate()
            .map(|(i, name)| {
                json!({"id": format!("provider/model-{i}"), "label": name, "provider": "provider",
                    "model": format!("model-{i}"), "node_id": PEER,
                    "node_label": "inference-gpu-worker-07.eu-central-1.research.example.test"})
            })
            .collect();
        super::super::launch::add_models_for_test(store, json!(rows));
        let s = store
            .runtime_mut_for_test(id)
            .mesh_state
            .sharing
            .entry(PEER.into())
            .or_default();
        let quotas = [
            quota(None, 30),
            quota(Some("model-0"), 21),
            quota(Some("model-2"), 97),
        ];
        s.access = Some(
            serde_json::from_value(json!({"version": 1, "peer_id": PEER,
                "outgoing": {"revision": "0", "grant": {"mode": "none"}, "quotas": []},
                "incoming": {"status": "granted", "effective": {"mode": "custom",
                    "filesystem": false, "shell": false, "sessions": false,
                    "providers": [{"provider_id": "provider", "models": {"mode": "all"}}]},
                    "quotas": quotas}}))
            .unwrap(),
        );
        s.verified_at_ms = Some(now);
        s.host_usage.insert(
            "provider".into(),
            CachedHost {
                requested: now,
                value: Some(HostUsage {
                    plan: Some("Pro".into()),
                    fetched_at: (now / 1000.) as i64,
                    limits: vec![
                        UsageLimit::new("weekly", 42.).with_resets_at((now / 1000.) as i64 + 7200),
                    ],
                }),
            },
        );
    }

    /// Host account and provider-wide quotas belong to the provider, not to
    /// each model; a model's row has only what the grant sets on it. A
    /// session's model still counts both.
    #[test]
    fn provider_and_model_budgets_stay_apart() {
        let mut store = super::super::automations::schedule_ui_fixture();
        let now = 1_000_000.;
        seed(&mut store, "test-agent", now);
        let s = store.peer_sharing("test-agent", PEER).unwrap();
        let headline = |u: Option<RemoteUsage>| {
            let (source, limit) = u.expect("usage").headline.expect("a headline");
            (source, limit.used_percent.round(), limit.reached)
        };

        let provider = select(s, PEER, "provider", Part::Provider, now);
        let details = provider.clone().unwrap().details;
        assert_eq!(headline(provider), ("Host account".into(), 42., false));
        assert!(
            details
                .iter()
                .any(|l| l.starts_with("Mesh grant · all provider models"))
        );
        assert!(!details.iter().any(|l| l.contains("model-0")));

        let own = |m: &str| select(s, PEER, "provider", Part::Model(m), now);
        assert_eq!(headline(own("model-0")), ("Mesh grant".into(), 24., false));
        assert!(own("model-1").is_none(), "no quota of its own");
        assert_eq!(headline(own("model-2")), ("Mesh grant".into(), 100., true));
        assert!(
            !own("model-0")
                .unwrap()
                .details
                .iter()
                .any(|l| l.starts_with("Host"))
        );

        let all = |m: &str| select(s, PEER, "provider", Part::All(m), now);
        assert_eq!(
            headline(all("model-1")),
            ("Host account".into(), 42., false)
        );
        assert_eq!(headline(all("model-2")), ("Mesh grant".into(), 100., true));

        // Another peer, another provider, or stale: nothing.
        assert!(select(s, "other", "provider", Part::Provider, now).is_none());
        assert!(select(s, PEER, "other", Part::Provider, now).is_none());
        assert!(select(s, PEER, "provider", Part::Provider, now + STALE_AFTER_MS).is_none());
    }

    #[test]
    fn refresh_waits_for_expiry_reset_or_failure_cooldown() {
        let mut store = super::super::automations::schedule_ui_fixture();
        let now = 1_000_000.;
        seed(&mut store, "test-agent", now);
        let rt = store.runtime_mut_for_test("test-agent");
        let sharing = rt.mesh_state.sharing.get_mut(PEER).unwrap();
        assert_eq!(next_grant_read(sharing), now + STALE_AFTER_MS);
        let host = sharing.host_usage.get_mut("provider").unwrap();
        assert_eq!(next_host_read(host), now + STALE_AFTER_MS);
        host.value.as_mut().unwrap().limits[0].resets_at = Some(1_025);
        assert_eq!(next_host_read(host), now + 25_000.);
        sharing.last_attempt_ms = Some(now + 4_000.);
        sharing.error = Some("peer unavailable".into());
        assert_eq!(next_grant_read(sharing), now + 4_000. + STALE_AFTER_MS);
        sharing.loading = true;
        assert_eq!(next_grant_read(sharing), f64::INFINITY);
    }

    #[test]
    fn each_source_expires_independently_but_denial_hides_both() {
        let mut store = super::super::automations::schedule_ui_fixture();
        let now = 1_000_000.;
        seed(&mut store, "test-agent", now);
        let mut s = store.peer_sharing("test-agent", PEER).unwrap().clone();
        let source = |s: &PeerSharing| {
            let usage = select(s, PEER, "provider", Part::Provider, now)?;
            Some(usage.headline?.0)
        };
        s.verified_at_ms = Some(now - STALE_AFTER_MS);
        assert_eq!(source(&s).as_deref(), Some("Host account"));
        s.verified_at_ms = Some(now);
        let host = s.host_usage.get_mut("provider").unwrap();
        host.value.as_mut().unwrap().fetched_at -= 60;
        assert_eq!(source(&s).as_deref(), Some("Mesh grant"));
        for incoming in [
            Incoming::Denied,
            Incoming::Incompatible,
            Incoming::Unavailable,
        ] {
            s.access.as_mut().unwrap().incoming = Some(incoming);
            assert!(source(&s).is_none());
        }
    }

    /// The host's account is read once per provider, whichever of its models
    /// asks; an answer is kept only when it names the peer, provider and
    /// model asked about; an agent without the method is never asked.
    #[gpui_kit::test]
    fn host_usage_is_read_once_per_provider(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        const HOST: &str = "12D3KooWPeer";
        let mut store = super::super::automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test("test-agent");
        store
            .runtime_mut_for_test("test-agent")
            .connection
            .capabilities = Some(json!({
            "mesh_access_version": 1,
            "methods": [super::super::mesh_access::GET, super::METHOD],
        }));
        let rows = [("p", "a"), ("p", "b"), ("q", "c"), ("r", "d")].map(
            |(p, m)| json!({"id": format!("{p}/{m}"), "provider": p, "model": m, "node_id": HOST}),
        );
        super::super::launch::add_models_for_test(&mut store, json!(rows));
        let store = cx.new(|_| store);
        let remote = |s: &AgentsStore| -> Vec<Model> {
            let on_peer = |m: &&Model| m.node_id.as_deref() == Some(HOST);
            let models = s.models("test-agent").iter().filter(on_peer);
            models.cloned().collect()
        };
        let drain = || {
            std::iter::from_fn(|| requests.try_recv().ok())
                .map(|r| serde_json::from_str::<serde_json::Value>(&r).unwrap())
                .collect::<Vec<_>>()
        };
        let reply = |request: &serde_json::Value, result: serde_json::Value| {
            rpc.handle(&json!({ "id": request["id"], "result": result }).to_string());
        };

        let first = store.read_with(cx, |s, _| remote(s)[..3].to_vec());
        store.update(cx, |s, cx| s.load_remote_usage("test-agent", &first, cx));
        cx.run_until_parked();
        let sent = drain();
        let reads: Vec<_> = sent
            .iter()
            .filter(|r| r["method"] == format!("_{}", super::METHOD))
            .collect();
        let asked: Vec<_> = reads.iter().map(|r| r["params"].clone()).collect();
        assert_eq!(
            asked,
            [("p", "a"), ("q", "c")]
                .map(|(p, m)| json!({"node_id": HOST, "provider_id": p, "model_id": m}))
        );
        let access = sent
            .iter()
            .find(|r| r["method"] == "_querymt/mesh/getPeerAccess")
            .expect("the grant is read alongside");
        reply(
            access,
            json!({"version": 1, "peer_id": HOST,
                "outgoing": {"revision": "0", "grant": {"mode": "none"}, "quotas": []},
                "incoming": {"status": "granted", "effective": {"mode": "full", "filesystem": false,
                    "shell": false, "sessions": false, "providers": []}, "quotas": []}}),
        );
        let now = crate::store::accounts::now_secs();
        let usage = json!({"fetched_at": now, "plan": "Pro",
            "limits": [{"id": "weekly", "used_percent": 40.0, "resets_at": now + 3600, "reached": false}]});
        reply(
            reads[0],
            json!({"node_id": HOST, "provider_id": "p", "model_id": "a", "usage": usage}),
        );
        // Answered for another model than asked: not kept.
        reply(
            reads[1],
            json!({"node_id": HOST, "provider_id": "q", "model_id": "a", "usage": usage}),
        );
        cx.run_until_parked();

        store.read_with(cx, |s, _| {
            let shown = s
                .remote_provider_usage("test-agent", HOST, "p")
                .expect("host usage");
            let (source, limit) = shown.headline.expect("a headline");
            assert_eq!(
                (source.as_str(), limit.used_percent),
                ("Host account", 40.0)
            );
            assert!(shown.details.contains(&"Host account · Pro".to_string()));
            assert!(s.remote_provider_usage("test-agent", HOST, "q").is_none());
            // The account is the provider's: no model row repeats it.
            assert!(s.remote_model_usage("test-agent", &first[1]).is_none());
            // A session on `p/b` still spends it.
            assert!(s.remote_usage("test-agent", &first[1]).is_some());
        });

        // Fresh answers and the fresh grant are reused.
        store.update(cx, |s, cx| s.load_remote_usage("test-agent", &first, cx));
        cx.run_until_parked();
        assert!(drain().is_empty());

        // An agent without the method: another provider is not read.
        store.update(cx, |s, cx| {
            s.runtime_mut_for_test("test-agent").connection.capabilities = Some(
                json!({"mesh_access_version": 1, "methods": [super::super::mesh_access::GET]}),
            );
            let last = remote(s)[3..].to_vec();
            s.load_remote_usage("test-agent", &last, cx);
        });
        cx.run_until_parked();
        let methods: Vec<_> = drain().into_iter().map(|r| r["method"].clone()).collect();
        assert!(!methods.contains(&json!(format!("_{}", super::METHOD))));
    }
}
