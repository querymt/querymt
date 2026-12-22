use super::remote_mesh::RemoteMeshExt as _;
use super::utils::ext_json_response;
use super::*;

pub(crate) trait ExtMeshInternalExt {
    async fn handle_ext_mesh_status(&self) -> Result<ExtResponse, Error>;
    async fn handle_ext_mesh_join(&self, req: ExtRequest) -> Result<ExtResponse, Error>;
    async fn handle_ext_mesh_inspect_invite(&self, req: ExtRequest) -> Result<ExtResponse, Error>;
    async fn handle_ext_mesh_leave(&self, req: ExtRequest) -> Result<ExtResponse, Error>;
    async fn handle_ext_mesh_nodes(&self) -> Result<ExtResponse, Error>;
    fn has_mesh_access_store(&self) -> bool;
    async fn handle_ext_mesh_access(&self, req: ExtRequest) -> Result<ExtResponse, Error>;
    async fn handle_ext_mesh_create_invite(&self, req: ExtRequest) -> Result<ExtResponse, Error>;
    async fn handle_ext_mesh_list_invites(&self) -> Result<ExtResponse, Error>;
    async fn handle_ext_mesh_revoke_invite(&self, req: ExtRequest) -> Result<ExtResponse, Error>;
}

impl ExtMeshInternalExt for AgentRuntime {
    async fn handle_ext_mesh_status(&self) -> Result<ExtResponse, Error> {
        ext_json_response(&crate::control::mesh::status(self).await)
    }

    async fn handle_ext_mesh_join(&self, req: ExtRequest) -> Result<ExtResponse, Error> {
        let parsed: crate::control::mesh::MeshJoinRequest = serde_json::from_str(req.params.get())
            .map_err(|e| {
                Error::invalid_params().data(serde_json::json!({"error": e.to_string()}))
            })?;
        let response = crate::control::mesh::join(self, parsed).await?;
        ext_json_response(&response)
    }

    async fn handle_ext_mesh_inspect_invite(&self, req: ExtRequest) -> Result<ExtResponse, Error> {
        let parsed: crate::control::mesh::InspectMeshInviteRequest =
            serde_json::from_str(req.params.get()).map_err(|e| {
                Error::invalid_params().data(serde_json::json!({"error": e.to_string()}))
            })?;
        let response = crate::control::mesh::inspect_invite(self, parsed).await?;
        ext_json_response(&response)
    }

    async fn handle_ext_mesh_leave(&self, req: ExtRequest) -> Result<ExtResponse, Error> {
        let parsed: crate::control::mesh::LeaveMeshRequest = serde_json::from_str(req.params.get())
            .map_err(|e| {
                Error::invalid_params().data(serde_json::json!({"error": e.to_string()}))
            })?;
        let response = crate::control::mesh::leave(self, parsed).await?;
        ext_json_response(&response)
    }

    async fn handle_ext_mesh_nodes(&self) -> Result<ExtResponse, Error> {
        let nodes = crate::control::mesh::list_nodes(self).await;
        if let Some(mesh) = self.mesh() {
            let store = mesh.quota_store();
            let host = querymt_remote::NodeId::from_peer_id(*mesh.peer_id());
            let peers = store
                .managed_peers(&host)
                .await
                .map_err(|e| access::grant_error(&e))?;
            let ids: Vec<_> = peers.iter().map(ToString::to_string).collect();
            return ext_json_response(
                &serde_json::json!({"nodes": nodes.nodes, "managed_peer_ids": ids}),
            );
        }
        ext_json_response(&nodes)
    }

    fn has_mesh_access_store(&self) -> bool {
        self.mesh().is_some()
    }

    async fn handle_ext_mesh_access(&self, req: ExtRequest) -> Result<ExtResponse, Error> {
        access::dispatch(self, req).await
    }

    async fn handle_ext_mesh_create_invite(&self, req: ExtRequest) -> Result<ExtResponse, Error> {
        let parsed: crate::control::mesh::CreateMeshInviteRequest =
            serde_json::from_str(req.params.get()).map_err(|e| {
                Error::invalid_params().data(serde_json::json!({"error": e.to_string()}))
            })?;
        let response = crate::control::mesh::create_invite(self, parsed).await?;
        ext_json_response(&response)
    }

    async fn handle_ext_mesh_list_invites(&self) -> Result<ExtResponse, Error> {
        let response = crate::control::mesh::list_invites(self).await?;
        ext_json_response(&response)
    }

    async fn handle_ext_mesh_revoke_invite(&self, req: ExtRequest) -> Result<ExtResponse, Error> {
        let parsed: crate::control::mesh::RevokeMeshInviteRequest =
            serde_json::from_str(req.params.get()).map_err(|e| {
                Error::invalid_params().data(serde_json::json!({"error": e.to_string()}))
            })?;
        let response = crate::control::mesh::revoke_invite(self, parsed).await?;
        ext_json_response(&response)
    }
}

pub(crate) use access::{model_node_reports_access, register_peer_access_read};

mod access {
    use super::*;
    use crate::handle::remote_sessions::RemoteSessionsExt as _;
    use querymt_remote::{
        NodeId,
        peer_access::{
            GrantSource, GrantStoreError, ModelSelection, PeerGrant, PeerGrantKey, ProviderGrant,
            quota::{
                AccessEdit, QuotaEdit, QuotaError, QuotaLimit, QuotaScope, QuotaStatus, QuotaWindow,
            },
        },
    };
    use serde::{Deserialize, Serialize, de::DeserializeOwned};
    use serde_json::json;
    use typeshare::typeshare;
    use uuid::Uuid;

    #[typeshare]
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct GetMeshPeerAccessRequest {
        version: u32,
        peer_id: String,
    }

    #[typeshare]
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SetMeshPeerAccessRequest {
        version: u32,
        peer_id: String,
        #[typeshare(serialized_as = "String")]
        expected_revision: Uuid,
        grant: PeerGrant,
    }

    /// Remove the saved grant so the host defaults apply again.
    #[typeshare]
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ClearMeshPeerAccessRequest {
        version: u32,
        peer_id: String,
        #[typeshare(serialized_as = "String")]
        expected_revision: Uuid,
    }

    #[typeshare]
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SetMeshPeerQuotaRequest {
        version: u32,
        peer_id: String,
        #[typeshare(serialized_as = "String")]
        expected_revision: Uuid,
        scope: QuotaScope,
        operation: MeshQuotaOperation,
        limit: MeshQuotaLimit,
    }

    #[typeshare]
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ResetMeshPeerQuotaRequest {
        version: u32,
        peer_id: String,
        #[typeshare(serialized_as = "String")]
        expected_revision: Uuid,
        scope: QuotaScope,
    }

    #[typeshare]
    #[derive(Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum MeshQuotaOperation {
        Update,
        Reconfigure,
    }

    #[derive(Deserialize, Serialize)]
    #[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
    enum MeshQuotaLimit {
        Unlimited,
        Finite {
            limit_tokens: String,
            #[serde(default)]
            window: QuotaWindow,
        },
    }

    #[typeshare]
    #[derive(Serialize, Deserialize)]
    struct MeshQuotaUsage {
        known_tokens: String,
        estimated_tokens: String,
        has_unknown_usage: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        reserved_tokens: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        available_tokens: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        window_started_at: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        next_reset_at: Option<String>,
    }

    #[typeshare]
    #[derive(Serialize, Deserialize)]
    struct MeshPeerQuota {
        scope: QuotaScope,
        limit: MeshQuotaLimit,
        active: bool,
        usage: MeshQuotaUsage,
    }

    #[typeshare]
    #[derive(Serialize)]
    struct MeshPeerOutgoingAccess {
        #[typeshare(serialized_as = "String")]
        revision: Uuid,
        grant: PeerGrant,
        source: MeshGrantSource,
        quotas: Vec<MeshPeerQuota>,
    }

    #[typeshare]
    #[derive(Serialize, Debug, PartialEq, Eq)]
    #[serde(rename_all = "snake_case")]
    enum MeshGrantSourceKind {
        /// The owner saved this grant for the peer.
        Explicit,
        /// No saved grant; `defaults` lists the host defaults that apply now.
        Default,
    }

    /// Where the effective outgoing grant comes from.
    #[typeshare]
    #[derive(Serialize, Debug, PartialEq, Eq)]
    struct MeshGrantSource {
        kind: MeshGrantSourceKind,
        /// `lan` and/or `trust:<scope>`; empty for an explicit grant or No access.
        defaults: Vec<String>,
    }

    impl From<GrantSource> for MeshGrantSource {
        fn from(source: GrantSource) -> Self {
            match source {
                GrantSource::Explicit => Self {
                    kind: MeshGrantSourceKind::Explicit,
                    defaults: Vec::new(),
                },
                GrantSource::Default { defaults } => Self {
                    kind: MeshGrantSourceKind::Default,
                    defaults,
                },
            }
        }
    }

    #[typeshare]
    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum MeshPeerAccessMode {
        Full,
        Custom,
    }

    #[typeshare]
    #[derive(Serialize, Deserialize)]
    struct MeshPeerEffectiveAccess {
        mode: MeshPeerAccessMode,
        sessions: bool,
        filesystem: bool,
        shell: bool,
        providers: Vec<ProviderGrant>,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "status", rename_all = "snake_case")]
    enum MeshPeerIncomingAccess {
        Granted {
            effective: MeshPeerEffectiveAccess,
            quotas: Vec<MeshPeerQuota>,
        },
        Denied,
        Unavailable,
        Incompatible,
    }

    #[typeshare]
    #[derive(Serialize)]
    struct MeshShareableModel {
        model_id: String,
        finite_quota_supported: bool,
    }

    #[typeshare]
    #[derive(Serialize)]
    struct MeshShareableProvider {
        provider_id: String,
        models: Vec<MeshShareableModel>,
    }

    #[typeshare]
    #[derive(Serialize)]
    struct MeshPeerAccessResponse {
        version: u32,
        peer_id: String,
        outgoing: MeshPeerOutgoingAccess,
        #[serde(skip_serializing_if = "Option::is_none")]
        incoming: Option<MeshPeerIncomingAccess>,
        #[serde(skip_serializing_if = "Option::is_none")]
        shareable_catalog: Option<Vec<MeshShareableProvider>>,
    }

    fn invalid() -> Error {
        Error::invalid_params().data(json!({"code": "mesh_access_invalid_params"}))
    }

    fn domain(code: &str, message: &str) -> Error {
        Error::new(-32000, message.to_owned()).data(json!({"code": code}))
    }

    pub(super) fn grant_error(error: &GrantStoreError) -> Error {
        match error {
            GrantStoreError::Invalid(_) => invalid(),
            GrantStoreError::Conflict { expected, actual } => Error::new(-32000, "grant revision changed").data(json!({
                "code": "mesh_access_conflict", "expected_revision": expected, "actual_revision": actual,
            })),
            GrantStoreError::Backend(_) => domain("mesh_access_unavailable", "mesh access store unavailable"),
        }
    }

    fn quota_error(error: QuotaError, scope: Option<&QuotaScope>) -> Error {
        match error {
            QuotaError::Store(error) => grant_error(&error),
            QuotaError::InvalidScope | QuotaError::InvalidTokens => invalid(),
            QuotaError::ReconfigureRequired => domain(
                "mesh_quota_reconfigure_required",
                "quota requires reconfiguration",
            ),
            QuotaError::InFlight => Error::new(-32000, "quota has outstanding attempts")
                .data(json!({"code": "mesh_quota_in_flight", "scope": scope})),
            QuotaError::Denied | QuotaError::NotFinite => {
                domain("mesh_access_denied", "quota operation denied")
            }
            _ => domain("mesh_access_unavailable", "quota state unavailable"),
        }
    }

    fn parse<T: DeserializeOwned>(req: &ExtRequest) -> Result<T, Error> {
        serde_json::from_str(req.params.get()).map_err(|_| invalid())
    }

    fn timestamp(seconds: i64) -> Option<String> {
        time::OffsetDateTime::from_unix_timestamp(seconds)
            .ok()?
            .format(&time::format_description::well_known::Rfc3339)
            .ok()
    }

    fn quota_wire(grant: &PeerGrant, quota: QuotaStatus) -> MeshPeerQuota {
        let finite = matches!(quota.limit, QuotaLimit::Finite { .. });
        let usage = MeshQuotaUsage {
            known_tokens: quota.known_tokens.to_string(),
            estimated_tokens: quota.estimated_tokens.to_string(),
            has_unknown_usage: quota.has_unknown_usage,
            reserved_tokens: finite.then(|| quota.reserved_tokens.to_string()),
            available_tokens: quota.available_tokens.map(|count| count.to_string()),
            window_started_at: quota.window_started_at.and_then(timestamp),
            next_reset_at: quota.next_reset_at.and_then(timestamp),
        };
        let limit = match quota.limit {
            QuotaLimit::Unlimited => MeshQuotaLimit::Unlimited,
            QuotaLimit::Finite { tokens, window } => MeshQuotaLimit::Finite {
                limit_tokens: tokens.to_string(),
                window,
            },
        };
        let active = match grant {
            PeerGrant::Custom { providers, .. } => {
                providers
                    .iter()
                    .any(|p| p.provider_id == quota.scope.provider_id)
                    && quota
                        .scope
                        .model_id
                        .as_ref()
                        .is_none_or(|model| grant.allows_model(&quota.scope.provider_id, model))
            }
            _ => false,
        };
        MeshPeerQuota {
            scope: quota.scope,
            limit,
            active,
            usage,
        }
    }

    mod account_usage;
    mod watchers;

    type Catalog = std::collections::BTreeMap<String, std::collections::BTreeSet<String>>;

    /// Whether saving `grant` over `current` would name a model this node does
    /// not offer, for a provider the node lists in its `catalog`.
    ///
    /// The catalog is authoritative for the providers it lists, which is what
    /// keeps a model recipe (`recipe:<id>`) out of a grant. A provider the node
    /// does not list is not checked: its models cannot be told apart from ones
    /// the node has not loaded into the catalog yet, for instance while the
    /// model inventory is still refreshing. A model the saved grant already
    /// names stays, so one that left the catalog can still be removed.
    fn names_unoffered_model(grant: &PeerGrant, current: &PeerGrant, catalog: &Catalog) -> bool {
        let PeerGrant::Custom { providers, .. } = grant else {
            return false;
        };
        let already_named = |provider: &str, model: &str| {
            match current {
            PeerGrant::Custom { providers, .. } => providers.iter().any(|saved| {
                saved.provider_id == provider
                    && matches!(
                        &saved.models,
                        ModelSelection::Selected { model_ids } if model_ids.iter().any(|id| id == model)
                    )
            }),
            PeerGrant::None | PeerGrant::Full => false,
        }
        };
        providers.iter().any(|provider| match &provider.models {
            ModelSelection::All => false,
            ModelSelection::Selected { model_ids } => {
                let Some(offered) = catalog.get(&provider.provider_id) else {
                    return false;
                };
                model_ids.iter().any(|model| {
                    !offered.contains(model) && !already_named(&provider.provider_id, model)
                })
            }
        })
    }

    #[cfg(test)]
    mod grant_catalog_tests {
        use super::*;

        fn selected(provider: &str, models: &[&str]) -> PeerGrant {
            PeerGrant::Custom {
                sessions: false,
                filesystem: false,
                shell: false,
                providers: vec![ProviderGrant {
                    provider_id: provider.into(),
                    models: ModelSelection::Selected {
                        model_ids: models.iter().map(|m| (*m).into()).collect(),
                    },
                }],
            }
        }

        fn catalog() -> Catalog {
            Catalog::from([(
                "llama_cpp".to_string(),
                ["hf:o/r:m.gguf".to_string()].into(),
            )])
        }

        #[test]
        fn a_grant_may_name_offered_models_only() {
            let none = PeerGrant::None;
            assert!(!names_unoffered_model(
                &selected("llama_cpp", &["hf:o/r:m.gguf"]),
                &none,
                &catalog()
            ));
            // A recipe is shared through the weights it runs, so a grant cannot name it.
            assert!(names_unoffered_model(
                &selected("llama_cpp", &["hf:o/r:m.gguf", "recipe:qwen4"]),
                &none,
                &catalog()
            ));
            assert!(names_unoffered_model(
                &selected("llama_cpp", &["never-listed.gguf"]),
                &none,
                &catalog()
            ));
        }

        /// A provider the node does not list cannot be checked: its models may
        /// only be missing from a catalog that is still being filled.
        #[test]
        fn a_provider_the_node_does_not_list_is_not_checked() {
            assert!(!names_unoffered_model(
                &selected("other", &["anything"]),
                &PeerGrant::None,
                &catalog()
            ));
            assert!(!names_unoffered_model(
                &selected("llama_cpp", &["anything"]),
                &PeerGrant::None,
                &Catalog::new()
            ));
        }

        #[test]
        fn a_model_that_left_the_catalog_can_stay_in_or_leave_a_grant() {
            let saved = selected("llama_cpp", &["hf:o/r:m.gguf", "gone.gguf"]);
            // Saved again unchanged, or with the missing model removed.
            assert!(!names_unoffered_model(&saved, &saved, &catalog()));
            assert!(!names_unoffered_model(
                &selected("llama_cpp", &["hf:o/r:m.gguf"]),
                &saved,
                &catalog()
            ));
            // But it is not accepted as a new addition.
            assert!(names_unoffered_model(
                &selected("llama_cpp", &["gone.gguf"]),
                &selected("llama_cpp", &["hf:o/r:m.gguf"]),
                &catalog()
            ));
        }

        #[test]
        fn grants_that_name_no_model_are_not_checked() {
            let none = PeerGrant::None;
            for grant in [
                PeerGrant::None,
                PeerGrant::Full,
                PeerGrant::Custom {
                    sessions: true,
                    filesystem: false,
                    shell: false,
                    providers: vec![ProviderGrant {
                        provider_id: "llama_cpp".into(),
                        models: ModelSelection::All,
                    }],
                },
            ] {
                assert!(!names_unoffered_model(&grant, &none, &catalog()));
            }
        }
    }

    fn local_catalog(inventory: &dyn querymt_agent_kernel::extension::LocalModels) -> Catalog {
        let mut catalog = Catalog::new();
        // A recipe id is not a model a grant can name: the grant names its weights.
        for entry in crate::provider_catalog_backend::shareable_local_entries(inventory) {
            catalog
                .entry(entry.provider)
                .or_default()
                .insert(entry.model);
        }
        catalog
    }

    #[cfg(test)]
    #[test]
    fn typed_peer_access_preserves_the_flat_wire_and_exact_tokens() {
        let quota = MeshPeerQuota {
            scope: QuotaScope {
                provider_id: "fixture".into(),
                model_id: None,
            },
            limit: MeshQuotaLimit::Finite {
                limit_tokens: "9007199254740993".into(),
                window: QuotaWindow::Daily,
            },
            active: true,
            usage: MeshQuotaUsage {
                known_tokens: "1".into(),
                estimated_tokens: "0".into(),
                has_unknown_usage: false,
                reserved_tokens: Some("0".into()),
                available_tokens: Some("9007199254740992".into()),
                window_started_at: Some("2024-02-29T00:00:00Z".into()),
                next_reset_at: None,
            },
        };
        let incoming = MeshPeerIncomingAccess::Granted {
            effective: MeshPeerEffectiveAccess {
                mode: MeshPeerAccessMode::Custom,
                sessions: true,
                filesystem: false,
                shell: false,
                providers: vec![],
            },
            quotas: vec![quota],
        };
        // An earlier v1 peer used an untyped named map for the same reply.
        let wire = rmp_serde::to_vec_named(&incoming).unwrap();
        let legacy_reader: serde_json::Value = rmp_serde::from_slice(&wire).unwrap();
        assert_eq!(legacy_reader["status"], "granted");
        assert_eq!(legacy_reader["effective"]["mode"], "custom");
        assert_eq!(
            legacy_reader["quotas"][0]["limit"]["limit_tokens"],
            "9007199254740993"
        );
        assert!(
            legacy_reader["quotas"][0]["usage"]
                .get("next_reset_at")
                .is_none()
        );
        let legacy_writer = rmp_serde::to_vec_named(&legacy_reader).unwrap();
        let typed_reader: MeshPeerIncomingAccess = rmp_serde::from_slice(&legacy_writer).unwrap();
        assert_eq!(serde_json::to_value(typed_reader).unwrap(), legacy_reader);
    }

    pub(crate) fn register_peer_access_read(
        router: &querymt_remote::mesh_ingress::InboundRouter,
        store: Arc<dyn querymt_remote::peer_access::quota::QuotaStore>,
        actor: &kameo::actor::ActorRef<crate::RemoteNodeManager>,
        handle: &AgentRuntime,
        mesh: &querymt_remote::MeshHandle,
    ) {
        use crate::node_manager::{GetPeerSharing, PeerAccessInvalidated};
        use querymt_agent_kernel::error::AgentError;
        use querymt_remote::mesh_ingress::{InboundAccess, PeerRequest};

        let notifications = handle.ext_notifications.clone();
        let inventory = handle.local_models();
        watchers::spawn(&store, actor, &inventory, &notifications, mesh);
        account_usage::register(router, actor, handle, store.clone());

        router.register::<crate::RemoteNodeManager, PeerAccessInvalidated, _, _, _, _>(
            actor.id(),
            InboundAccess::PeerAccess,
            move |peer: PeerRequest, reason: PeerAccessInvalidated| {
                let notifications = notifications.clone();
                async move {
                    notify(&notifications, &peer.key().peer, "incoming", reason);
                    Ok::<_, AgentError>(())
                }
            },
        );

        router.register::<crate::RemoteNodeManager, GetPeerSharing, _, _, _, _>(
            actor.id(),
            InboundAccess::PeerAccess,
            move |peer: PeerRequest, _| {
                let store = store.clone();
                let inventory = inventory.clone();
                async move {
                    let now = time::OffsetDateTime::now_utc().unix_timestamp();
                    let (state, quotas) = store
                        .access_snapshot(peer.key(), now)
                        .await
                        .map_err(|_| AgentError::MeshNotBootstrapped)?;
                    let cargo_catalog = local_catalog(inventory.as_ref());
                    let effective = match &state.grant {
                        PeerGrant::None => return Ok(MeshPeerIncomingAccess::Denied),
                        PeerGrant::Full => MeshPeerEffectiveAccess {
                            mode: MeshPeerAccessMode::Full,
                            sessions: true,
                            filesystem: true,
                            shell: true,
                            providers: cargo_catalog
                                .into_keys()
                                .map(|provider_id| ProviderGrant {
                                    provider_id,
                                    models: ModelSelection::All,
                                })
                                .collect(),
                        },
                        PeerGrant::Custom {
                            sessions,
                            filesystem,
                            shell,
                            providers,
                        } => MeshPeerEffectiveAccess {
                            mode: MeshPeerAccessMode::Custom,
                            sessions: *sessions,
                            filesystem: *filesystem,
                            shell: *shell,
                            providers: providers.clone(),
                        },
                    };
                    let quotas = quotas
                        .into_iter()
                        .map(|quota| quota_wire(&state.grant, quota))
                        .filter(|quota| quota.active)
                        .collect();
                    Ok::<_, AgentError>(MeshPeerIncomingAccess::Granted { effective, quotas })
                }
            },
        );
    }

    fn notify(
        sender: &tokio::sync::broadcast::Sender<ExtNotification>,
        peer: &NodeId,
        direction: &'static str,
        reason: crate::node_manager::PeerAccessInvalidated,
    ) {
        let params = json!({"version": 1, "peer_id": peer.to_string(), "direction": direction, "reason": reason.as_str()});
        if let Ok(params) = serde_json::value::to_raw_value(&params) {
            let _ = sender.send(ExtNotification::new(
                querymt_agent_protocol_types::names::QMT_NOTIFICATION_MESH_PEER_ACCESS_CHANGED,
                Arc::from(params),
            ));
        }
    }

    fn notify_peer(
        mesh: querymt_remote::MeshHandle,
        peer: NodeId,
        reason: crate::node_manager::PeerAccessInvalidated,
    ) {
        use crate::handle::remote_nodes::lookup_peer_node_manager;
        use querymt_remote::request_timeout::ask;
        tokio::spawn(async move {
            let timeout = std::time::Duration::from_secs(3);
            let _ = tokio::time::timeout(timeout, async {
                if let Some(manager) = lookup_peer_node_manager(&mesh, peer.as_peer_id()).await {
                    let _ = ask::<_, _, (), querymt_agent_kernel::error::AgentError>(
                        &mesh, &manager, &reason, timeout, timeout,
                    )
                    .await;
                }
            })
            .await;
        });
    }

    async fn incoming(
        agent: &AgentRuntime,
        mesh: &querymt_remote::MeshHandle,
        peer: &NodeId,
    ) -> MeshPeerIncomingAccess {
        incoming_after_probe(agent, mesh, peer, mesh.sharing_protocol(*peer.as_peer_id())).await
    }

    /// The incoming report once `probe` answers whether the peer speaks the
    /// sharing protocol (`MeshHandle::sharing_protocol`).
    async fn incoming_after_probe(
        agent: &AgentRuntime,
        mesh: &querymt_remote::MeshHandle,
        peer: &NodeId,
        probe: impl std::future::Future<
            Output = Result<bool, querymt_remote::mesh_ingress::SharingCallError>,
        >,
    ) -> MeshPeerIncomingAccess {
        use crate::node_manager::GetPeerSharing;
        use MeshPeerIncomingAccess::{Incompatible, Unavailable};
        use kameo::error::RemoteSendError;
        use querymt_agent_kernel::error::AgentError;
        use querymt_remote::request_timeout::{SharingAskError, ask};

        let timeout = AgentRuntime::remote_node_info_timeout();
        let report = async {
            // A peer without the sharing protocol runs an incompatible build;
            // any other probe failure means it cannot be reached.
            match probe.await {
                Ok(true) => {}
                Ok(false) => return Incompatible,
                Err(_) => return Unavailable,
            }
            let Ok(reference) = agent.find_node_manager(&peer.to_string()).await else {
                return Unavailable;
            };
            if reference.id().peer_id() != Some(peer.as_peer_id()) {
                return Unavailable;
            }
            match ask::<_, _, MeshPeerIncomingAccess, AgentError>(
                mesh,
                &reference,
                &GetPeerSharing,
                timeout,
                timeout,
            )
            .await
            {
                Ok(value) => value,
                Err(SharingAskError::Actor(RemoteSendError::UnknownMessage { .. })) => Incompatible,
                Err(_) => Unavailable,
            }
        };
        tokio::time::timeout(timeout, report)
            .await
            .unwrap_or(Unavailable)
    }

    /// Whether an incoming-access report includes `provider`/`model`.
    fn includes_model(access: &MeshPeerIncomingAccess, provider: &str, model: &str) -> bool {
        let MeshPeerIncomingAccess::Granted { effective, .. } = access else {
            return false;
        };
        match effective.mode {
            MeshPeerAccessMode::Full => true,
            MeshPeerAccessMode::Custom => effective.providers.iter().any(|grant| {
                grant.provider_id == provider
                    && match &grant.models {
                        ModelSelection::All => true,
                        ModelSelection::Selected { model_ids } => {
                            model_ids.iter().any(|id| id == model)
                        }
                    }
            }),
        }
    }

    /// Ask `node` what it shares with this node, and whether that includes the
    /// model. An unreachable, incompatible or denying node reports no access.
    ///
    /// A grant names the weights a recipe runs, not the recipe, so for a
    /// recipe that no grant entry covers by name the node's catalog decides: it
    /// lists a recipe only to a node whose grant covers those weights. Whether
    /// the recipe can run now is left to the request, which says why not.
    pub(crate) async fn model_node_reports_access(
        mesh: &querymt_remote::MeshHandle,
        node: &NodeId,
        provider: &str,
        model: &str,
    ) -> bool {
        use crate::handle::remote_nodes::lookup_peer_node_manager;
        use crate::node_manager::GetPeerSharing;
        use querymt_agent_kernel::error::AgentError;
        use querymt_remote::request_timeout::ask;

        let timeout = std::time::Duration::from_secs(3);
        tokio::time::timeout(timeout, async {
            let Some(manager) = lookup_peer_node_manager(mesh, node.as_peer_id()).await else {
                return false;
            };
            let Ok(access) = ask::<_, _, MeshPeerIncomingAccess, AgentError>(
                mesh,
                &manager,
                &GetPeerSharing,
                timeout,
                timeout,
            )
            .await
            else {
                return false;
            };
            if includes_model(&access, provider, model) {
                return true;
            }
            matches!(access, MeshPeerIncomingAccess::Granted { .. })
                && querymt_remote::parse_recipe_model(model).is_some()
                && crate::model_enumerator::fresh_peer_catalog(mesh, node)
                    .await
                    .is_some_and(|catalog| {
                        crate::mesh_provider::recipe_entry(&catalog, provider, model).is_some()
                    })
        })
        .await
        .unwrap_or(false)
    }

    #[cfg(test)]
    mod pass_tests {
        use super::*;

        fn granted(
            mode: MeshPeerAccessMode,
            providers: Vec<ProviderGrant>,
        ) -> MeshPeerIncomingAccess {
            MeshPeerIncomingAccess::Granted {
                effective: MeshPeerEffectiveAccess {
                    mode,
                    sessions: false,
                    filesystem: false,
                    shell: false,
                    providers,
                },
                quotas: vec![],
            }
        }

        #[test]
        fn a_model_node_report_includes_only_models_it_grants() {
            let selected = granted(
                MeshPeerAccessMode::Custom,
                vec![ProviderGrant {
                    provider_id: "p".into(),
                    models: ModelSelection::Selected {
                        model_ids: vec!["m".into()],
                    },
                }],
            );
            assert!(includes_model(&selected, "p", "m"));
            assert!(!includes_model(&selected, "p", "other"));
            assert!(!includes_model(&selected, "q", "m"));
            let all = granted(
                MeshPeerAccessMode::Custom,
                vec![ProviderGrant {
                    provider_id: "p".into(),
                    models: ModelSelection::All,
                }],
            );
            assert!(includes_model(&all, "p", "anything"));
            assert!(!includes_model(&all, "q", "anything"));
            assert!(includes_model(
                &granted(MeshPeerAccessMode::Full, vec![]),
                "p",
                "m"
            ));
            for report in [
                MeshPeerIncomingAccess::Denied,
                MeshPeerIncomingAccess::Unavailable,
                MeshPeerIncomingAccess::Incompatible,
            ] {
                assert!(!includes_model(&report, "p", "m"));
            }
        }
    }

    pub(super) async fn dispatch(
        agent: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        if req.method.as_ref() == "querymt/mesh/providerAccountUsage" {
            return account_usage::read(agent, req).await;
        }
        let (version, peer_id, edit) = match req.method.as_ref() {
            "querymt/mesh/getPeerAccess" => {
                let GetMeshPeerAccessRequest { version, peer_id } = parse(&req)?;
                (version, peer_id, None)
            }
            "querymt/mesh/setPeerAccess" => {
                let SetMeshPeerAccessRequest {
                    version,
                    peer_id,
                    expected_revision,
                    grant,
                } = parse(&req)?;
                (
                    version,
                    peer_id,
                    Some((expected_revision, AccessEdit::Grant(grant))),
                )
            }
            "querymt/mesh/clearPeerAccess" => {
                let ClearMeshPeerAccessRequest {
                    version,
                    peer_id,
                    expected_revision,
                } = parse(&req)?;
                (
                    version,
                    peer_id,
                    Some((expected_revision, AccessEdit::Inherit)),
                )
            }
            "querymt/mesh/setPeerQuota" => {
                let SetMeshPeerQuotaRequest {
                    version,
                    peer_id,
                    expected_revision,
                    scope,
                    operation,
                    limit,
                } = parse(&req)?;
                let limit = match limit {
                    MeshQuotaLimit::Unlimited => QuotaLimit::Unlimited,
                    MeshQuotaLimit::Finite {
                        limit_tokens,
                        window,
                    } => {
                        if !limit_tokens.bytes().all(|b| b.is_ascii_digit()) {
                            return Err(invalid());
                        }
                        QuotaLimit::Finite {
                            tokens: limit_tokens.parse().map_err(|_| invalid())?,
                            window,
                        }
                    }
                };
                let edit = match operation {
                    MeshQuotaOperation::Update => QuotaEdit::Update(limit),
                    MeshQuotaOperation::Reconfigure => QuotaEdit::Reconfigure(limit),
                };
                (
                    version,
                    peer_id,
                    Some((expected_revision, AccessEdit::Quota(scope, edit))),
                )
            }
            "querymt/mesh/resetPeerQuota" => {
                let ResetMeshPeerQuotaRequest {
                    version,
                    peer_id,
                    expected_revision,
                    scope,
                } = parse(&req)?;
                (
                    version,
                    peer_id,
                    Some((
                        expected_revision,
                        AccessEdit::Quota(scope, QuotaEdit::Reset),
                    )),
                )
            }
            _ => return Err(Error::method_not_found()),
        };
        if version != 1 {
            return Err(invalid());
        }
        let peer = NodeId::parse(&peer_id).map_err(|_| invalid())?;
        let unavailable = || {
            domain(
                "mesh_access_unavailable",
                "local mesh access store unavailable",
            )
        };
        let mesh = agent.mesh().ok_or_else(unavailable)?;
        let store = mesh.quota_store();
        let host = NodeId::from_peer_id(*mesh.peer_id());
        if host == peer {
            return Err(invalid());
        }
        let key = PeerGrantKey { host, peer };
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        // The store checks the shape of a grant; whether the models it names
        // are ones this node offers is checked here, against the catalog.
        if let Some((_, AccessEdit::Grant(grant))) = &edit {
            // A malformed grant is invalid whatever the catalog holds.
            grant.validate().map_err(|_| invalid())?;
            let current = store.grant(&key).await.map_err(|e| grant_error(&e))?;
            let catalog = local_catalog(agent.local_models().as_ref());
            if names_unoffered_model(grant, &current.grant, &catalog) {
                return Err(domain(
                    "mesh_access_unknown_model",
                    "grant names a model this node does not offer",
                ));
            }
        }
        let (state, statuses) = if let Some((expected, edit)) = edit {
            use crate::node_manager::PeerAccessInvalidated;
            let (reason, scope) = match &edit {
                AccessEdit::Grant(_) | AccessEdit::Inherit => (PeerAccessInvalidated::Policy, None),
                AccessEdit::Quota(scope, _) => (PeerAccessInvalidated::Quota, Some(scope.clone())),
            };
            let snapshot = store
                .edit_access(&key, expected, edit, now)
                .await
                .map_err(|error| quota_error(error, scope.as_ref()))?;
            if snapshot.0.revision != expected {
                notify(&agent.ext_notifications, &key.peer, "outgoing", reason);
                notify_peer(mesh.clone(), key.peer.clone(), reason);
            }
            snapshot
        } else {
            store
                .access_snapshot(&key, now)
                .await
                .map_err(|error| quota_error(error, None))?
        };
        let quotas: Vec<_> = statuses
            .into_iter()
            .map(|quota| quota_wire(&state.grant, quota))
            .collect();
        let source = store
            .grant_source(&key)
            .await
            .map_err(|e| grant_error(&e))?;
        let mut response = MeshPeerAccessResponse {
            version: 1,
            peer_id,
            outgoing: MeshPeerOutgoingAccess {
                revision: state.revision,
                grant: state.grant,
                source: source.into(),
                quotas,
            },
            incoming: None,
            shareable_catalog: None,
        };
        if req.method.as_ref() == "querymt/mesh/getPeerAccess" {
            let mut catalog = Vec::new();
            for (provider_id, models) in local_catalog(agent.local_models().as_ref()) {
                catalog.push(MeshShareableProvider {
                    provider_id,
                    models: models
                        .into_iter()
                        .map(|model_id| MeshShareableModel {
                            model_id,
                            finite_quota_supported: true,
                        })
                        .collect(),
                });
            }
            response.shareable_catalog = Some(catalog);
            response.incoming = Some(incoming(agent, &mesh, &key.peer).await);
        }
        ext_json_response(&response)
    }

    #[cfg(test)]
    mod catalog_tests {
        use super::*;
        use crate::{RemoteNodeManager, node_manager::GetPeerSharing};
        use kameo::actor::Spawn;
        use kameo::remote::{
            RemoteActor, RemoteMessage,
            messaging::{SwarmRequest, SwarmResponse},
        };
        use querymt_agent_kernel::send_agent::SendAgent as _;
        use querymt_agent_providers::model_inventory::catalog_fixture::CatalogFixture;
        use querymt_remote::{
            LanDiscovery, LanMeshConfig, MeshRuntimeConfig,
            mesh_ingress::{InboundRouter, MeshIngress},
            peer_access::GrantStore,
        };
        use std::time::Duration;

        async fn acp_access(handle: &AgentRuntime, peer: &NodeId) -> serde_json::Value {
            let params = json!({"version": 1, "peer_id": peer.to_string()});
            let request = ExtRequest::new(
                "querymt/mesh/getPeerAccess",
                serde_json::value::to_raw_value(&params).unwrap().into(),
            );
            let response = handle.ext_method(request).await.unwrap();
            serde_json::from_str(response.0.get()).unwrap()
        }

        async fn peer_access(
            router: &InboundRouter,
            peer: &NodeId,
            actor_id: kameo::actor::ActorId,
        ) -> serde_json::Value {
            let request = SwarmRequest::Ask {
                actor_id,
                actor_remote_id: <RemoteNodeManager as RemoteActor>::REMOTE_ID.into(),
                message_remote_id: <RemoteNodeManager as RemoteMessage<GetPeerSharing>>::REMOTE_ID
                    .into(),
                payload: rmp_serde::to_vec_named(&GetPeerSharing).unwrap(),
                mailbox_timeout: None,
                reply_timeout: None,
                immediate: false,
            };
            let SwarmResponse::Ask(Ok(bytes)) = router
                .handle_v1(*peer.as_peer_id(), request)
                .await
                .expect("v1 peer access request")
            else {
                panic!("expected a peer access snapshot");
            };
            rmp_serde::from_slice(&bytes).unwrap()
        }

        #[tokio::test]
        #[expect(
            clippy::excessive_nesting,
            reason = "baseline debt; split, do not copy"
        )]
        async fn catalog_withdrawal_refreshes_acp_and_v1_peer_access() {
            let (config, fixture, dir) = CatalogFixture::config().await;
            let handle = crate::extension::handle_with_mesh_and_models(config);
            let deadline = Duration::from_secs(5);
            let store = Arc::new(querymt_remote::MeshAccessStore::new(
                querymt_remote::MeshStateStore::shared(&dir.path().join("mesh_state.json"))
                    .unwrap(),
            ));
            let runtime = querymt_remote::bootstrap_mesh_runtime_with_policy(
                &MeshRuntimeConfig {
                    enabled: true,
                    lan: Some(LanMeshConfig {
                        listen: Some("/ip4/127.0.0.1/tcp/0".into()),
                        discovery: LanDiscovery::None,
                        directory: querymt_remote::DirectoryMode::Cached,
                    }),
                    iroh_enabled: false,
                    iroh_gso: false,
                    iroh_dns: None,
                    iroh_scopes: vec![],
                    identity_file: Some(dir.path().join("identity.key")),
                    request_timeout: deadline,
                    stream_reconnect_grace: deadline,
                    node_name: None,
                    peers: vec![],
                    auto_fallback: false,
                    access: Default::default(),
                },
                store.clone(),
            )
            .await
            .unwrap();
            let mesh = runtime.as_mesh_handle();
            handle.set_mesh(mesh.clone());
            let peer = NodeId::from_peer_id(libp2p::PeerId::random());
            let key = PeerGrantKey {
                host: NodeId::from_peer_id(*mesh.peer_id()),
                peer: peer.clone(),
            };
            let grant = store
                .replace_grant(&key, Uuid::nil(), PeerGrant::Full)
                .await
                .unwrap();

            let inventory =
                querymt_agent_providers::model_inventory::ModelInventory::of(&handle).unwrap();
            tokio::time::timeout(deadline, inventory.ensure_local_refresh().await.wait())
                .await
                .expect("initial local catalog refresh");
            let actor = RemoteNodeManager::spawn(RemoteNodeManager::new(
                handle.config.clone(),
                handle.registry.clone(),
                handle.session_materializer.clone(),
                Some(mesh.clone()),
                handle.ports().schedule_control().cloned(),
            ));
            let router = mesh.inbound_router();
            register_peer_access_read(router, store, &actor, &handle, mesh);
            let mut updates = handle.subscribe_ext_notifications();

            let before = acp_access(&handle, &peer).await;
            assert_eq!(before["incoming"], json!({"status": "unavailable"}));
            assert_eq!(before["outgoing"]["grant"], json!({"mode": "full"}));
            assert_eq!(before["outgoing"]["revision"], json!(grant.revision));
            assert_eq!(
                before["shareable_catalog"],
                json!([{
                    "provider_id": "fixture",
                    "models": [{"model_id": "old-model", "finite_quota_supported": true}]
                }])
            );
            let before_peer = peer_access(router, &peer, actor.id()).await;
            assert_eq!(before_peer["status"], "granted");
            assert_eq!(
                before_peer["effective"]["providers"],
                json!([{
                    "provider_id": "fixture", "models": {"mode": "all"}
                }])
            );

            fixture.set_models(&[]);
            inventory.invalidate_local().await;
            // The same refresh is also announced as `querymt/models/changed`.
            let invalidation = tokio::time::timeout(deadline, async {
                loop {
                    let update = updates.recv().await.unwrap();
                    if update.method.as_ref()
                        != querymt_agent_protocol_types::names::QMT_NOTIFICATION_MODELS_CHANGED
                    {
                        break update;
                    }
                }
            })
            .await
            .expect("catalog refresh should invalidate the owner view");
            assert_eq!(
                invalidation.method.as_ref(),
                "querymt/mesh/peerAccessChanged"
            );
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(invalidation.params.get()).unwrap(),
                json!({"version": 1, "peer_id": peer.to_string(), "direction": "outgoing", "reason": "catalog"})
            );

            let after = acp_access(&handle, &peer).await;
            assert_eq!(
                after["outgoing"], before["outgoing"],
                "catalog withdrawal must not rewrite the grant"
            );
            assert_eq!(after["shareable_catalog"], json!([]));
            let after_peer = peer_access(router, &peer, actor.id()).await;
            assert_eq!(after_peer["status"], "granted");
            assert_eq!(after_peer["effective"]["providers"], json!([]));
            mesh.shutdown().await;
        }

        #[tokio::test]
        async fn lan_default_is_reported_and_an_explicit_grant_can_be_cleared() {
            let (config, _fixture, dir) = CatalogFixture::config().await;
            let handle = crate::extension::handle_with_mesh_and_models(config);
            let deadline = Duration::from_secs(5);
            let store = Arc::new(querymt_remote::MeshAccessStore::new(
                querymt_remote::MeshStateStore::shared(&dir.path().join("mesh_state.json"))
                    .unwrap(),
            ));
            let runtime = querymt_remote::bootstrap_mesh_runtime_with_policy(
                &MeshRuntimeConfig {
                    enabled: true,
                    lan: Some(LanMeshConfig {
                        listen: Some("/ip4/127.0.0.1/tcp/0".into()),
                        discovery: LanDiscovery::None,
                        directory: querymt_remote::DirectoryMode::Cached,
                    }),
                    iroh_enabled: false,
                    iroh_gso: false,
                    iroh_dns: None,
                    iroh_scopes: vec![],
                    identity_file: Some(dir.path().join("identity.key")),
                    request_timeout: deadline,
                    stream_reconnect_grace: deadline,
                    node_name: None,
                    peers: vec![],
                    auto_fallback: false,
                    access: querymt_remote::peer_access::MeshAccessConfig {
                        lan: PeerGrant::Full,
                        trust: vec![],
                    },
                },
                store.clone(),
            )
            .await
            .unwrap();
            let mesh = runtime.as_mesh_handle();
            handle.set_mesh(mesh.clone());
            let actor = RemoteNodeManager::spawn(RemoteNodeManager::new(
                handle.config.clone(),
                handle.registry.clone(),
                handle.session_materializer.clone(),
                Some(mesh.clone()),
                handle.ports().schedule_control().cloned(),
            ));
            let router = mesh.inbound_router();
            register_peer_access_read(router, store.clone(), &actor, &handle, mesh);
            let peer = NodeId::from_peer_id(libp2p::PeerId::random());

            // A peer without a private-network connection gets nothing.
            let offline = acp_access(&handle, &peer).await;
            assert_eq!(offline["outgoing"]["grant"], json!({"mode": "none"}));
            assert_eq!(
                offline["outgoing"]["source"],
                json!({"kind": "default", "defaults": []})
            );
            assert_eq!(
                peer_access(router, &peer, actor.id()).await["status"],
                "denied"
            );

            // The swarm reports private-network LAN connections to the defaults.
            store
                .access_defaults()
                .unwrap()
                .lan_connection_opened(&peer);
            let lan = acp_access(&handle, &peer).await;
            assert_eq!(lan["outgoing"]["grant"], json!({"mode": "full"}));
            assert_eq!(
                lan["outgoing"]["source"],
                json!({"kind": "default", "defaults": ["lan"]})
            );
            assert_eq!(lan["outgoing"]["revision"], offline["outgoing"]["revision"]);
            let incoming = peer_access(router, &peer, actor.id()).await;
            assert_eq!(incoming["status"], "granted");
            assert_eq!(incoming["effective"]["mode"], "full");

            let call = |method: &str, params: serde_json::Value| {
                let request = ExtRequest::new(
                    method,
                    serde_json::value::to_raw_value(&params).unwrap().into(),
                );
                let handle = &handle;
                async move {
                    let response = handle.ext_method(request).await.unwrap();
                    serde_json::from_str::<serde_json::Value>(response.0.get()).unwrap()
                }
            };
            // An explicit No access overrides the LAN default.
            let denied = call(
                "querymt/mesh/setPeerAccess",
                json!({"version": 1, "peer_id": peer.to_string(),
                    "expected_revision": lan["outgoing"]["revision"], "grant": {"mode": "none"}}),
            )
            .await;
            assert_eq!(denied["outgoing"]["grant"], json!({"mode": "none"}));
            assert_eq!(
                denied["outgoing"]["source"],
                json!({"kind": "explicit", "defaults": []})
            );
            assert_eq!(
                peer_access(router, &peer, actor.id()).await["status"],
                "denied"
            );

            // Clearing the saved grant restores the default.
            let cleared = call(
                "querymt/mesh/clearPeerAccess",
                json!({"version": 1, "peer_id": peer.to_string(),
                    "expected_revision": denied["outgoing"]["revision"]}),
            )
            .await;
            assert_eq!(cleared["outgoing"]["grant"], json!({"mode": "full"}));
            assert_eq!(
                cleared["outgoing"]["source"],
                json!({"kind": "default", "defaults": ["lan"]})
            );
            assert_ne!(
                cleared["outgoing"]["revision"],
                denied["outgoing"]["revision"]
            );
            mesh.shutdown().await;
        }

        /// A local agent on a runtime with an in-memory policy.
        async fn local_node(
            dir: &tempfile::TempDir,
        ) -> (AgentRuntime, querymt_remote::MeshRuntimeHandle) {
            let (config, _fixture, _) = CatalogFixture::config().await;
            let handle = crate::extension::handle_with_mesh_and_models(config);
            let deadline = Duration::from_secs(5);
            let runtime = querymt_remote::bootstrap_mesh_runtime_with_policy(
                &MeshRuntimeConfig {
                    enabled: true,
                    lan: Some(LanMeshConfig {
                        listen: Some("/ip4/127.0.0.1/tcp/0".into()),
                        discovery: LanDiscovery::None,
                        directory: querymt_remote::DirectoryMode::Cached,
                    }),
                    iroh_enabled: false,
                    iroh_gso: false,
                    iroh_dns: None,
                    iroh_scopes: vec![],
                    identity_file: Some(dir.path().join("identity.key")),
                    request_timeout: deadline,
                    stream_reconnect_grace: deadline,
                    node_name: None,
                    peers: vec![],
                    auto_fallback: false,
                    access: Default::default(),
                },
                Arc::new(querymt_remote::MeshAccessStore::new(
                    querymt_remote::MeshStateStore::in_memory(),
                )),
            )
            .await
            .unwrap();
            handle.set_mesh(runtime.as_mesh_handle().clone());
            (handle, runtime)
        }

        /// Saving a grant checks the models it names against the catalog the
        /// node offers, for a provider the node lists.
        #[tokio::test]
        async fn saving_a_grant_refuses_a_model_the_node_does_not_offer() {
            let dir = tempfile::tempdir().unwrap();
            let (handle, runtime) = local_node(&dir).await;
            let inventory =
                querymt_agent_providers::model_inventory::ModelInventory::of(&handle).unwrap();
            tokio::time::timeout(
                Duration::from_secs(5),
                inventory.ensure_local_refresh().await.wait(),
            )
            .await
            .expect("initial local catalog refresh");
            let peer = NodeId::from_peer_id(libp2p::PeerId::random());
            let initial = acp_access(&handle, &peer).await;
            let revision = initial["outgoing"]["revision"].clone();
            let grant = |models: &[&str]| {
                json!({"mode": "custom", "sessions": false, "filesystem": false, "providers": [
                    {"provider_id": "fixture", "models": {"mode": "selected", "model_ids": models}}
                ]})
            };
            let set = |grant: serde_json::Value| {
                let request = ExtRequest::new(
                    "querymt/mesh/setPeerAccess",
                    serde_json::value::to_raw_value(&json!({
                        "version": 1, "peer_id": peer.to_string(),
                        "expected_revision": revision, "grant": grant,
                    }))
                    .unwrap()
                    .into(),
                );
                handle.ext_method(request)
            };

            let refused = set(grant(&["old-model", "recipe:qwen4"]))
                .await
                .unwrap_err();
            assert_eq!(refused.data.unwrap()["code"], "mesh_access_unknown_model");
            // Nothing was written: the revision the caller holds still applies.
            let unchanged = acp_access(&handle, &peer).await;
            assert_eq!(unchanged["outgoing"]["grant"], json!({"mode": "none"}));
            assert_eq!(unchanged["outgoing"]["revision"], revision);

            let saved: serde_json::Value =
                serde_json::from_str(set(grant(&["old-model"])).await.unwrap().0.get()).unwrap();
            assert_eq!(saved["outgoing"]["grant"]["mode"], "custom");
            runtime.as_mesh_handle().shutdown().await;
        }

        #[tokio::test]
        async fn peer_on_an_incompatible_build_in_the_access_report() {
            use querymt_remote::mesh_ingress::SharingCallError;

            let dir = tempfile::tempdir().unwrap();
            let (handle, runtime) = local_node(&dir).await;
            let mesh = runtime.as_mesh_handle();
            let peer = NodeId::from_peer_id(libp2p::PeerId::random());
            // `MeshHandle::sharing_protocol` answers `false` for a peer whose
            // protocol negotiation fails (`UnsupportedProtocol`).
            let report = incoming_after_probe(&handle, mesh, &peer, async { Ok(false) }).await;
            assert_eq!(
                serde_json::to_value(report).unwrap(),
                json!({"status": "incompatible"})
            );
            // A failed probe is not an incompatible build.
            let report = incoming_after_probe(&handle, mesh, &peer, async {
                Err(SharingCallError::Unavailable)
            })
            .await;
            assert_eq!(
                serde_json::to_value(report).unwrap(),
                json!({"status": "unavailable"})
            );
            runtime.shutdown().await;
        }

        #[tokio::test]
        async fn unreachable_peer_in_the_access_report() {
            let dir = tempfile::tempdir().unwrap();
            let (handle, runtime) = local_node(&dir).await;
            let peer = NodeId::from_peer_id(libp2p::PeerId::random());
            let report = acp_access(&handle, &peer).await;
            assert_eq!(report["incoming"], json!({"status": "unavailable"}));
            runtime.shutdown().await;
        }
    }
}
