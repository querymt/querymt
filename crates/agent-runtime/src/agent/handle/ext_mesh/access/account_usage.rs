//! A model grant authorizes a limited projection, not the local account payload.
use super::*;
use crate::agent::remote::RemoteNodeManager;
use crate::auth::service::{ProviderAccountState, ProviderAccountStatus};
use crate::error::AgentError;
use querymt_remote::mesh_ingress::{InboundAccess, InboundDelivery, InboundRouter, PeerRequest};
use querymt_remote::peer_access::quota::QuotaStore;
use std::time::Duration;

const DEADLINE: Duration = Duration::from_secs(15);

#[derive(Deserialize, Serialize)]
struct GetProviderAccountUsage {
    provider_id: String,
    model_id: String,
}

impl kameo::remote::RemoteMessage<GetProviderAccountUsage> for RemoteNodeManager {
    const REMOTE_ID: &'static str = "querymt::GetProviderAccountUsage.v1";
}

#[derive(Deserialize, Serialize)]
struct Usage {
    fetched_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    plan: Option<String>,
    limits: Vec<querymt::plugin::UsageLimit>,
}

impl GetProviderAccountUsage {
    fn listed(&self, inventory: &crate::model_inventory::ModelInventory) -> bool {
        self.model_id != "*"
            && inventory
                .local_snapshot_entries_blocking()
                .iter()
                .any(|e| e.provider == self.provider_id && e.model == self.model_id)
    }

    async fn guarded_read(
        &self,
        key: &PeerGrantKey,
        protocol: SharingProtocol,
        inventory: &crate::model_inventory::ModelInventory,
        store: &dyn QuotaStore,
        fetch: impl std::future::Future<Output = Option<ProviderAccountStatus>>,
    ) -> Option<Usage> {
        let allowed = || async {
            protocol == SharingProtocol::V1
                && self.listed(inventory)
                && store.grant(key).await.is_ok_and(|state| {
                    state
                        .grant
                        .allows_model(protocol, &self.provider_id, &self.model_id)
                })
        };
        if !allowed().await {
            return None;
        }
        let status = fetch.await?;
        if !allowed().await {
            return None;
        }
        self.project(status, time::OffsetDateTime::now_utc().unix_timestamp())
    }

    fn project(&self, status: ProviderAccountStatus, now: i64) -> Option<Usage> {
        let fetched_at = status.fetched_at?;
        if status.status != ProviderAccountState::Ok
            || status.provider != self.provider_id
            || !(0..60).contains(&now.checked_sub(fetched_at)?)
        {
            return None;
        }
        let account = status.account?;
        let limits: Vec<_> = account
            .limits
            .into_iter()
            .filter(|l| {
                l.scope.is_none()
                    && l.resets_at.is_none_or(|end| end > now)
                    && l.used_percent.is_finite()
                    && l.used_percent >= 0.
            })
            .collect();
        (account.plan.is_some() || !limits.is_empty()).then_some(Usage {
            fetched_at,
            plan: account.plan,
            limits,
        })
    }
}

// Hosted inference overlays the host defaults; catalog listing overlays only the
// active provider's base URL. Unknown custom options may select a different account.
fn same_account_binding(defaults: &querymt::LLMParams, provider: &str) -> bool {
    let same_provider = defaults.provider.as_deref() == Some(provider);
    (defaults.base_url.is_none() || same_provider)
        && defaults
            .custom
            .as_ref()
            .is_none_or(|custom| custom.keys().all(|key| key == "base_url" && same_provider))
}

pub(super) fn register(
    router: &InboundRouter,
    actor: &kameo::actor::ActorRef<RemoteNodeManager>,
    agent: &LocalAgentHandle,
    store: Arc<dyn QuotaStore>,
) {
    let config = agent.config.clone();
    let accounts = agent.oauth_service.clone();
    let inventory = agent.model_inventory.clone();
    router.register::<RemoteNodeManager, GetProviderAccountUsage, _, _, _, _>(
        actor.id(),
        InboundDelivery::V1Ask,
        InboundAccess::PeerAccess,
        move |peer: PeerRequest, request: GetProviderAccountUsage| {
            let (accounts, store, inventory) = (accounts.clone(), store.clone(), inventory.clone());
            let binding_matches =
                same_account_binding(config.provider.initial_params(), &request.provider_id);
            async move {
                let read = async {
                    if !binding_matches {
                        return None;
                    }
                    request
                        .guarded_read(
                            peer.key(),
                            peer.protocol(),
                            &inventory,
                            store.as_ref(),
                            async {
                                accounts
                                    .provider_accounts(Some(&request.provider_id), false)
                                    .await
                                    .ok()?
                                    .pop()
                            },
                        )
                        .await
                };
                Ok::<_, AgentError>(tokio::time::timeout(DEADLINE, read).await.ok().flatten())
            }
        },
    );
}

pub(super) async fn read(agent: &LocalAgentHandle, req: ExtRequest) -> Result<ExtResponse, Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Params {
        node_id: String,
        provider_id: String,
        model_id: String,
    }
    let Params {
        node_id,
        provider_id,
        model_id,
    } = parse(&req)?;
    let peer = NodeId::parse(&node_id).map_err(|_| invalid())?;
    if provider_id.trim().is_empty() || model_id.trim().is_empty() {
        return Err(invalid());
    }
    let mesh = agent
        .mesh()
        .filter(|m| m.quota_store().is_some())
        .ok_or_else(Error::method_not_found)?;
    if mesh.peer_id() == peer.as_peer_id() {
        return Err(invalid());
    }
    let request = GetProviderAccountUsage {
        provider_id,
        model_id,
    };
    let usage = tokio::time::timeout(DEADLINE, async {
        let manager = agent.find_node_manager(&node_id).await.ok()?;
        if manager.id().peer_id() != Some(peer.as_peer_id()) {
            return None;
        }
        querymt_remote::request_timeout::ask_sharing_v1::<_, _, Option<Usage>, AgentError>(
            &mesh, &manager, &request, DEADLINE,
        )
        .await
        .ok()
        .flatten()
    })
    .await
    .ok()
    .flatten();
    let mut out =
        json!({"node_id":node_id,"provider_id":request.provider_id,"model_id":request.model_id});
    if let Some(usage) = usage {
        out["usage"] = json!(usage);
    }
    ext_json_response(&out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use querymt::plugin::{CreditBalance, ProviderAccount, UsageLimit};

    #[tokio::test]
    async fn only_the_current_grantee_may_read_even_if_policy_changes_during_fetch() {
        use crate::model_inventory::catalog_fixture::CatalogFixture;
        use querymt_remote::peer_access::GrantStore;
        let (config, _fixture, dir) = CatalogFixture::config().await;
        let agent = LocalAgentHandle::from_config(config);
        let inventory = &agent.model_inventory;
        inventory.ensure_local_refresh().await.wait().await;
        let store = querymt_remote::MeshAccessStore::new(
            querymt_remote::MeshStateStore::shared(&dir.path().join("policy.json")).unwrap(),
        );
        let id = || NodeId::from_peer_id(libp2p::PeerId::random());
        let key = PeerGrantKey {
            host: id(),
            peer: id(),
        };
        let req = GetProviderAccountUsage {
            provider_id: "fixture".into(),
            model_id: "old-model".into(),
        };
        let selected = PeerGrant::Custom {
            sessions: false,
            filesystem: false,
            shell: false,
            providers: vec![ProviderGrant {
                provider_id: req.provider_id.clone(),
                models: ModelSelection::Selected {
                    model_ids: vec![req.model_id.clone()],
                },
            }],
        };
        let state = store
            .replace_grant(&key, Uuid::nil(), selected)
            .await
            .unwrap();
        let sample = || ProviderAccountStatus {
            provider: "fixture".into(),
            status: ProviderAccountState::Ok,
            account: Some(ProviderAccount::new().with_plan("fixture tier")),
            fetched_at: Some(time::OffsetDateTime::now_utc().unix_timestamp()),
            error: None,
        };
        let denied = PeerGrantKey {
            host: key.host.clone(),
            peer: id(),
        };
        assert!(
            req.guarded_read(&denied, SharingProtocol::V1, inventory, &store, async {
                panic!("read a denied account")
            })
            .await
            .is_none()
        );
        assert!(
            req.guarded_read(&key, SharingProtocol::Legacy, inventory, &store, async {
                panic!("queried on legacy")
            })
            .await
            .is_none()
        );
        assert!(
            req.guarded_read(&key, SharingProtocol::V1, inventory, &store, async {
                Some(sample())
            })
            .await
            .is_some()
        );
        let revoked = req
            .guarded_read(&key, SharingProtocol::V1, inventory, &store, async {
                store
                    .replace_grant(&key, state.revision, PeerGrant::None)
                    .await
                    .unwrap();
                Some(sample())
            })
            .await;
        assert!(revoked.is_none());
    }

    #[test]
    fn a_host_override_must_apply_to_the_catalog_binding_too() {
        let mut defaults = querymt::LLMParams::default();
        assert!(same_account_binding(&defaults, "first"));
        defaults.provider = Some("first".into());
        defaults.base_url = Some("https://fixture.invalid".into());
        assert!(same_account_binding(&defaults, "first"));
        assert!(!same_account_binding(&defaults, "second"));
        defaults.custom = Some([("tenant".into(), json!("other"))].into());
        assert!(!same_account_binding(&defaults, "first"));
    }

    #[test]
    fn projection_preserves_age_and_excludes_private_and_unrelated_fields() {
        let request = GetProviderAccountUsage {
            provider_id: "p".into(),
            model_id: "model".into(),
        };
        let mut account = ProviderAccount::new()
            .with_plan("tier")
            .with_credits(CreditBalance::new().with_balance("private balance"));
        account.push_limit(UsageLimit::new("shared", 31.).with_resets_at(150));
        account.push_limit(UsageLimit::new("expired", 98.).with_resets_at(100));
        account.push_limit(UsageLimit::new("unrelated", 90.).with_scope("display name"));
        let entry = ProviderAccountStatus {
            provider: "p".into(),
            status: ProviderAccountState::Ok,
            account: Some(account),
            fetched_at: Some(90),
            error: Some("private detail".into()),
        };
        let reply = request.project(entry.clone(), 100).unwrap();
        assert_eq!(
            json!(reply),
            json!({"fetched_at":90,"plan":"tier","limits":[{"id":"shared","used_percent":31.0,"resets_at":150,"reached":false}]})
        );
        assert!(request.project(entry.clone(), 150).is_none());
        assert!(
            request
                .project(
                    ProviderAccountStatus {
                        provider: "other".into(),
                        ..entry
                    },
                    100
                )
                .is_none()
        );
    }
}
