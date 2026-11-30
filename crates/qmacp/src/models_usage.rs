//! `models --usage`: the usage behind each listed model, as the model picker
//! groups it.
//!
//! Provider-level usage applies to every model of a provider: this node's own
//! provider account, or, for a mesh peer's provider, the peer's host account
//! and the provider-wide quotas of the peer's grant. Model-level usage is only
//! a grant quota set on that one model. It is this node's view: what a session
//! started here would spend.
//!
//! Every source is optional. A server or peer that does not offer one (an
//! older install, no mesh, no access) leaves it out and is noted in
//! `usageUnavailable`; the model list itself is never withheld.

use std::collections::{BTreeMap, BTreeSet};

use futures_util::future::join_all;
use qmacp::{client::AcpClient, session::extension_payload};
use serde_json::{Value, json};

const CAPABILITIES: &str = "querymt/capabilities";
const LOCAL_ACCOUNTS: &str = "querymt/auth/account";
const PEER_ACCESS: &str = "querymt/mesh/getPeerAccess";
const HOST_ACCOUNT: &str = "querymt/mesh/providerAccountUsage";
const MESH_ACCESS_VERSION: u64 = 1;

/// What this server can answer, from its advertised capabilities.
struct Support {
    local_accounts: bool,
    peer_access: bool,
    host_account: bool,
}

impl Support {
    fn of(caps: &Value) -> Self {
        let method = |name: &str| {
            caps["methods"]
                .as_array()
                .is_some_and(|methods| methods.iter().any(|m| m == name))
        };
        Self {
            local_accounts: caps.pointer("/features/auth_account") == Some(&json!(true))
                && method(LOCAL_ACCOUNTS),
            peer_access: caps["mesh_access_version"].as_u64() == Some(MESH_ACCESS_VERSION)
                && method(PEER_ACCESS),
            host_account: method(HOST_ACCOUNT),
        }
    }
}

fn unavailable(source: &str, reason: &str) -> Value {
    json!({ "source": source, "reason": reason })
}

/// Adds `providerUsage`, per-model `modelUsage` and `usageUnavailable` to a
/// `querymt/models` payload, for the models it lists.
pub(crate) async fn attach(client: &AcpClient, mut payload: Value) -> Value {
    let models: Vec<Value> = payload["models"].as_array().cloned().unwrap_or_default();
    let mut missing = Vec::new();
    let support = match client.extension(CAPABILITIES, json!({})).await {
        Ok(caps) => Support::of(&extension_payload(&caps)),
        Err(_) => {
            missing.push(unavailable("capabilities", "request_failed"));
            Support {
                local_accounts: false,
                peer_access: false,
                host_account: false,
            }
        }
    };

    let node = |m: &Value| {
        m["node_id"]
            .as_str()
            .filter(|n| !n.is_empty())
            .map(str::to_owned)
    };
    let provider = |m: &Value| m["provider"].as_str().map(str::to_owned);
    let local: BTreeSet<String> = models
        .iter()
        .filter(|m| node(m).is_none())
        .filter_map(provider)
        .collect();
    // Peer -> provider -> a model of it to ask about.
    let mut remote: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for m in &models {
        if let (Some(peer), Some(provider), Some(model)) =
            (node(m), provider(m), m["model"].as_str())
        {
            let entry = remote.entry(peer).or_default().entry(provider);
            if model != "*" {
                entry.or_insert_with(|| model.to_owned());
            }
        }
    }

    let (accounts, grants, hosts) = futures_util::join!(
        local_accounts(client, &support, &local, &mut missing),
        peer_grants(client, &support, remote.keys()),
        host_accounts(client, &support, &remote),
    );
    let mut provider_usage: Vec<Value> = accounts;

    let mut grant_quotas: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for (peer, grant) in grants {
        match grant {
            Ok(quotas) => {
                grant_quotas.insert(peer, quotas);
            }
            Err(reason) => {
                let mut note = unavailable("meshGrant", reason);
                note["nodeId"] = json!(peer);
                missing.push(note);
            }
        }
    }
    let mut host_usage: BTreeMap<(String, String), Value> = BTreeMap::new();
    for ((peer, provider), host) in hosts {
        match host {
            Ok(usage) => {
                host_usage.insert((peer, provider), usage);
            }
            Err(reason) => {
                let mut note = unavailable("hostAccount", reason);
                note["nodeId"] = json!(peer);
                note["provider"] = json!(provider);
                missing.push(note);
            }
        }
    }

    for (peer, providers) in &remote {
        let quotas = grant_quotas.get(peer);
        for provider in providers.keys() {
            let shared: Vec<&Value> = quotas
                .into_iter()
                .flatten()
                .filter(|q| {
                    q["scope"]["provider_id"] == *provider && q["scope"]["model_id"].is_null()
                })
                .collect();
            // `null`: the peer shares no account for it.
            let host = host_usage
                .get(&(peer.clone(), provider.clone()))
                .filter(|usage| !usage.is_null());
            if shared.is_empty() && host.is_none() {
                continue;
            }
            let mut entry = json!({ "provider": provider, "nodeId": peer });
            if let Some(host) = host {
                entry["hostAccount"] = host.clone();
            }
            if !shared.is_empty() {
                entry["grantQuotas"] = json!(shared);
            }
            provider_usage.push(entry);
        }
    }

    if let Some(listed) = payload["models"].as_array_mut() {
        for m in listed {
            let (Some(peer), Some(provider)) = (node(m), provider(m)) else {
                continue;
            };
            let own: Vec<&Value> = grant_quotas
                .get(&peer)
                .into_iter()
                .flatten()
                .filter(|q| {
                    q["scope"]["provider_id"] == provider.as_str()
                        && q["scope"]["model_id"] == m["model"]
                        && m["model"] != "*"
                })
                .collect();
            if !own.is_empty() {
                m["modelUsage"] = json!({ "grantQuotas": own });
            }
        }
    }
    payload["providerUsage"] = json!(provider_usage);
    payload["usageUnavailable"] = json!(missing);
    payload
}

/// This node's own account for each listed local provider.
async fn local_accounts(
    client: &AcpClient,
    support: &Support,
    providers: &BTreeSet<String>,
    missing: &mut Vec<Value>,
) -> Vec<Value> {
    if providers.is_empty() {
        return Vec::new();
    }
    if !support.local_accounts {
        missing.push(unavailable("localAccounts", "not_supported"));
        return Vec::new();
    }
    let Ok(response) = client.extension(LOCAL_ACCOUNTS, json!({})).await else {
        missing.push(unavailable("localAccounts", "request_failed"));
        return Vec::new();
    };
    extension_payload(&response)["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| {
            a["provider"]
                .as_str()
                .is_some_and(|p| providers.contains(p))
        })
        .map(|a| json!({ "provider": a["provider"], "account": a }))
        .collect()
}

/// The active quotas each peer's grant to this node carries.
async fn peer_grants<'a>(
    client: &AcpClient,
    support: &Support,
    peers: impl Iterator<Item = &'a String>,
) -> Vec<(String, Result<Vec<Value>, &'static str>)> {
    let reads = peers.map(|peer| async move {
        if !support.peer_access {
            return (peer.clone(), Err("not_supported"));
        }
        let params = json!({ "version": MESH_ACCESS_VERSION, "peer_id": peer });
        let Ok(response) = client.extension(PEER_ACCESS, params).await else {
            return (peer.clone(), Err("request_failed"));
        };
        let access = extension_payload(&response);
        if access["version"].as_u64() != Some(MESH_ACCESS_VERSION) || access["peer_id"] != *peer {
            return (peer.clone(), Err("invalid_response"));
        }
        let incoming = &access["incoming"];
        let quotas = match incoming["status"].as_str() {
            Some("granted") => match incoming["quotas"].as_array() {
                Some(quotas) => Ok(quotas
                    .iter()
                    .filter(|q| q["active"] == true)
                    .cloned()
                    .collect()),
                None => Err("invalid_response"),
            },
            Some("denied") => Err("denied"),
            Some("legacy" | "incompatible") => Err("not_supported"),
            Some("unavailable") => Err("request_failed"),
            _ => Err("invalid_response"),
        };
        (peer.clone(), quotas)
    });
    join_all(reads).await
}

/// Each peer's host account for each of its listed providers; `null` when the
/// peer shares none.
async fn host_accounts(
    client: &AcpClient,
    support: &Support,
    remote: &BTreeMap<String, BTreeMap<String, String>>,
) -> Vec<((String, String), Result<Value, &'static str>)> {
    let reads = remote.iter().flat_map(|(peer, providers)| {
        providers.iter().map(move |(provider, model)| async move {
            let key = (peer.clone(), provider.clone());
            if !support.host_account {
                return (key, Err("not_supported"));
            }
            let params = json!({ "node_id": peer, "provider_id": provider, "model_id": model });
            let Ok(response) = client.extension(HOST_ACCOUNT, params.clone()).await else {
                return (key, Err("request_failed"));
            };
            let answer = extension_payload(&response);
            let bound = ["node_id", "provider_id", "model_id"]
                .iter()
                .all(|k| answer.get(*k).is_some() && answer[*k] == params[*k]);
            if !bound {
                return (key, Err("invalid_response"));
            }
            (key, Ok(answer.get("usage").cloned().unwrap_or(Value::Null)))
        })
    });
    join_all(reads).await
}
