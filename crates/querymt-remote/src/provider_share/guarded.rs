//! Guarded provider catalog, contract, and inference routes.

use std::sync::Arc;

use kameo::actor::{ActorId, ActorRef, WeakActorRef};
use querymt::chat::{ChatCall, ChatProvider, ReasoningEffort};
use querymt::error::{LLMError, ProviderErrorKind, ProviderFailure};
use querymt::params::SystemPrompt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::NodeId;
use crate::mesh_ingress::{InboundAccess, InboundRouter, PeerRequest, SharingRejection};
use crate::metered_provider::{MeteredAccess, MeteredProvider};
use crate::model_pass::{ModelPass, ModelPassExpectation};
use crate::peer_access::quota::{QuotaError, QuotaStore};
use crate::peer_access::{PeerGrant, PeerGrantState};
use crate::provider_host_actor::validate_item_aware_request;
use crate::{
    GetProviderCatalog, GetProviderContractInfo, ProviderBuildRequest, ProviderCatalogActor,
    ProviderCatalogBackend, ProviderCatalogEntry, ProviderCatalogSnapshot, ProviderChatRequest,
    ProviderChatResponse, ProviderContractInfo, ProviderHostActor, RemoteProviderBackend,
    RemoteProviderHostError, merge_remote_provider_params,
};

pub(super) mod streams;
#[cfg(test)]
mod tests;

#[derive(Serialize, Deserialize)]
pub(crate) struct MeteredChat {
    pub request_id: Uuid,
    pub request: ProviderChatRequest,
}

impl kameo::remote::RemoteMessage<MeteredChat> for ProviderHostActor {
    const REMOTE_ID: &'static str = "querymt::MeteredChat.v1";
}

pub(crate) struct GuardedProvider {
    pub(super) backend: Arc<dyn RemoteProviderBackend<Error = RemoteProviderHostError>>,
    pub(super) catalog: Arc<dyn ProviderCatalogBackend>,
    pub(super) store: Arc<dyn QuotaStore>,
}

// Only these fields may cross from a peer into provider construction. In
// particular, arbitrary provider extras are not an extension of this list.
#[derive(Deserialize, Serialize)]
struct InferenceParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    top_p: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    top_k: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reasoning_budget_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    system: Option<SystemInput>,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum SystemInput {
    One(SystemPrompt),
    Many(Vec<SystemPrompt>),
}

impl GuardedProvider {
    pub(super) fn install(
        self: Arc<Self>,
        router: &Arc<InboundRouter>,
        catalog: ActorId,
        host_id: ActorId,
        host: &ActorRef<ProviderHostActor>,
    ) {
        let service = self.clone();
        router.register_checked::<ProviderCatalogActor, GetProviderCatalog, _, _, _, _>(
            catalog,
            InboundAccess::Providers,
            move |peer, msg| {
                let service = service.clone();
                async move { service.catalog(&peer, msg).await }
            },
            Some(catalog_reply_allowed),
        );
        let host = host.downgrade();
        macro_rules! host_route {
            ($message:ty, $access:ident, |$service:ident, $peer:ident, $msg:ident| $call:expr) => {{
                let service = self.clone();
                let host = host.clone();
                router.register::<ProviderHostActor, $message, _, _, _, _>(
                    host_id,
                    InboundAccess::$access,
                    move |$peer, $msg| {
                        let $service = service.clone();
                        let host = host.clone();
                        async move { while_host_alive(&host, $call).await }
                    },
                );
            }};
        }
        host_route!(GetProviderContractInfo, Handler, |service, peer, msg| {
            service.contract(&peer, msg)
        });
        host_route!(MeteredChat, Handler, |service, peer, msg| async move {
            let peer = service
                .authorize(
                    &peer,
                    msg.request.pass.as_ref(),
                    &msg.request.provider,
                    &msg.request.model,
                )
                .await?;
            service.chat(&peer, msg.request, msg.request_id).await
        });

        let router = Arc::downgrade(router);
        tokio::spawn(async move {
            host.wait_for_shutdown().await;
            if let Some(router) = router.upgrade() {
                router.withdraw_actor(host_id);
            }
        });
    }

    /// Choose the authority of a request on a `Handler` route: the issuer of a
    /// valid model pass, otherwise the sender. A refused pass is never a reason
    /// to evaluate the sender's own grant.
    pub(crate) async fn authorize(
        &self,
        peer: &PeerRequest,
        pass: Option<&ModelPass>,
        provider: &str,
        model: &str,
    ) -> Result<PeerRequest, RemoteProviderHostError> {
        let issuer = match pass {
            None => None,
            Some(pass) => {
                let sender = peer.sender().as_str();
                let host = peer.key().host.as_str();
                let expect = ModelPassExpectation {
                    issuer: None,
                    audience: Some(&sender),
                    model_node: Some(&host),
                    provider: Some(provider),
                    model: Some(model),
                    session_id: None,
                };
                let issuer = pass
                    .verify_now(&expect)
                    .map_err(|error| error.to_string())
                    .and_then(|()| NodeId::parse(&pass.issuer))
                    // A node never lends itself its own access.
                    .and_then(|issuer| {
                        if issuer == peer.key().host {
                            Err("issuer is the model node".to_string())
                        } else {
                            Ok(issuer)
                        }
                    });
                match issuer {
                    Ok(issuer) => Some(issuer),
                    Err(error) => {
                        tracing::info!(%error, %sender, "model pass refused");
                        peer.refuse(SharingRejection::Denied);
                        return Err(rejection_error(SharingRejection::Denied));
                    }
                }
            }
        };
        peer.authorize_as(issuer.as_ref(), InboundAccess::Providers)
            .await
            .map_err(rejection_error)
    }

    async fn grant(&self, peer: &PeerRequest) -> Result<PeerGrantState, RemoteProviderHostError> {
        let state = self.store.grant(peer.key()).await.map_err(|error| {
            tracing::warn!(%error, "mesh provider policy read failed");
            failure(
                ProviderErrorKind::UnknownPermanent,
                "mesh_access_unavailable",
                "mesh policy unavailable",
            )
        })?;
        Ok(state)
    }

    async fn catalog(
        &self,
        peer: &PeerRequest,
        _: GetProviderCatalog,
    ) -> Result<ProviderCatalogSnapshot, String> {
        let grant = self
            .grant(peer)
            .await
            .map_err(|error| error.to_string())?
            .grant;
        let mut snapshot = self.catalog.snapshot();
        snapshot
            .providers
            .retain(|entry| catalog_entry_allowed(&grant, entry));
        // Discovery of provider sharing is not evidence of session or shell access.
        snapshot.node.capabilities.clear();
        Ok(snapshot)
    }

    pub(crate) fn access(
        &self,
        peer: &PeerRequest,
        request: &ProviderBuildRequest,
    ) -> Result<MeteredAccess, RemoteProviderHostError> {
        MeteredAccess::direct(self.store.clone(), peer, request, self.catalog.clone())
            .map_err(policy_error)
    }

    /// The request to authorize, meter and build, from what the sender named.
    ///
    /// The backend resolves the model name first, so that the grant and the
    /// quota that follow judge the model that runs, never the name the sender
    /// gave. What the sender may set is limited to [`InferenceParams`] before
    /// the backend sees it; the backend's own options and the host defaults
    /// come under it.
    pub(crate) async fn build_request(
        &self,
        peer: &PeerRequest,
        provider: &str,
        model: &str,
        params: Option<Value>,
    ) -> Result<ProviderBuildRequest, RemoteProviderHostError> {
        let overlay = params
            .map(|value| {
                let parsed: InferenceParams = serde_json::from_value(value)?;
                serde_json::to_value(parsed)
            })
            .transpose()
            .map_err(|_| {
                failure(
                    ProviderErrorKind::InvalidRequest,
                    "mesh_access_invalid_params",
                    "invalid provider inference options",
                )
            })?;
        // Why a name does not resolve is told only to a sender whose grant
        // reaches the provider and, for a recipe this node offers, the model the
        // recipe runs. A variant runs the model of its recipe.
        let recipe = model.split_once('@').map_or(model, |(recipe, _)| recipe);
        let reaches = peer.grant().is_some_and(|grant| {
            grant.allows_provider(provider)
                && self.catalog.snapshot().providers.iter().all(|entry| {
                    entry.recipe.is_none()
                        || entry.provider != provider
                        || entry.model.as_deref() != Some(recipe)
                        || catalog_entry_allowed(grant, entry)
                })
        });
        if !reaches {
            return Err(quota_error(QuotaError::Denied));
        }
        let resolved = self
            .backend
            .resolve_model(provider, model, overlay.as_ref())
            .await?;
        let defaults = (!resolved.recipe)
            .then(|| self.backend.host_default_params(provider, &resolved.model))
            .flatten();
        let params = merge_remote_provider_params(resolved.params.as_ref(), defaults.as_ref());
        let mut request = ProviderBuildRequest::new(provider, resolved.model).with_params(params);
        request.recipe = resolved.recipe;
        Ok(request)
    }

    async fn contract(
        &self,
        peer: &PeerRequest,
        msg: GetProviderContractInfo,
    ) -> Result<ProviderContractInfo, RemoteProviderHostError> {
        let peer = &self
            .authorize(peer, msg.pass.as_ref(), &msg.provider, &msg.model)
            .await?;
        let request = self
            .build_request(peer, &msg.provider, &msg.model, msg.params)
            .await?;
        let access = self.access(peer, &request)?;
        access.check().await.map_err(policy_error)?;
        let mut contract = within_load_slice(peer, self.backend.contract_info(request)).await?;
        access.check().await.map_err(policy_error)?;
        // Tell the caller whom this node charges, so that a host holding a pass
        // can tell that the pass was understood.
        contract.charged_peer = Some(peer.key().peer.as_str());
        Ok(contract)
    }

    async fn chat(
        &self,
        peer: &PeerRequest,
        msg: ProviderChatRequest,
        request_id: Uuid,
    ) -> Result<ProviderChatResponse, RemoteProviderHostError> {
        validate_item_aware_request(&msg.messages, msg.item_aware_contract_version)?;
        let request = self
            .build_request(peer, &msg.provider, &msg.model, msg.params)
            .await?;
        let call = ChatCall::new(&msg.messages)
            .maybe_tools(msg.tools.as_deref())
            .options(msg.options.unwrap_or_default());
        self.prepare(peer, request, &call, request_id)
            .await?
            .chat(&call)
            .await
            .map(ProviderChatResponse::from)
            .map_err(|error| RemoteProviderHostError::provider_chat("chat", &error))
    }

    pub(crate) async fn prepare(
        &self,
        peer: &PeerRequest,
        request: ProviderBuildRequest,
        call: &ChatCall<'_>,
        request_id: Uuid,
    ) -> Result<MeteredProvider, RemoteProviderHostError> {
        let access = self.access(peer, &request)?;
        access.check().await.map_err(policy_error)?;
        let (provider, estimate) = tokio::select! {
            biased;
            error = access.revocation() => return Err(policy_error(error)),
            result = self.backend.prepare_chat(request, call) => result?,
        };
        Ok(MeteredProvider::direct(
            provider,
            access,
            estimate,
            request_id,
            peer.clone(),
        ))
    }
}

/// Runs `build`, the part of a request that can load a model, until the share
/// of the caller's reply bound that leaves the answer time to travel back has
/// passed, counted from when the host took the request up; when the build is
/// still running then, the request fails with [`MODEL_LOADING`] and the caller
/// asks again.
///
/// The build is dropped from this request, not stopped. Opening a provider
/// runs on its own thread and holds its factory's gate until it returns. What
/// it produces once its request has gone, the provider or the error, is kept
/// for a short time (see `open_provider` in the agent kernel): the next request
/// for the same provider waits for the gate and takes it, also from a plugin
/// that keeps no model of its own. A backend that does not open providers
/// through the agent's provider stack must make its build survive a dropped
/// request itself.
///
/// A request that advertised no reply bound is not limited. Only requests the
/// caller repeats on [`MODEL_LOADING`] may use this: it ends them before any
/// quota is reserved or stream accepted.
pub(crate) async fn within_load_slice<T>(
    peer: &PeerRequest,
    build: impl std::future::Future<Output = Result<T, RemoteProviderHostError>>,
) -> Result<T, RemoteProviderHostError> {
    let Some((bound, received_at)) = peer.reply_bound() else {
        return build.await;
    };
    tokio::time::timeout_at(received_at + (bound - bound / 4), build)
        .await
        .unwrap_or_else(|_| {
            Err(failure(
                ProviderErrorKind::UnknownTransient,
                crate::provider_protocol::MODEL_LOADING,
                "the model is still loading",
            ))
        })
}

async fn while_host_alive<R>(
    host: &WeakActorRef<ProviderHostActor>,
    operation: impl std::future::Future<Output = Result<R, RemoteProviderHostError>>,
) -> Result<R, RemoteProviderHostError> {
    let stopped = || RemoteProviderHostError::Internal("provider host stopped".into());
    let alive = || host.upgrade().is_some_and(|host| host.is_alive());
    if !alive() {
        return Err(stopped());
    }
    tokio::select! {
        biased;
        _ = host.wait_for_shutdown() => Err(stopped()),
        result = operation => if alive() { result } else { Err(stopped()) },
    }
}

/// A recipe entry is judged by the model it resolves to, not by its id.
fn catalog_entry_allowed(grant: &PeerGrant, entry: &ProviderCatalogEntry) -> bool {
    match entry.grant_model() {
        Some(model) => grant.allows_model(&entry.provider, model),
        None => *grant == PeerGrant::Full,
    }
}

fn catalog_reply_allowed(reply: &[u8], grant: &PeerGrant) -> bool {
    rmp_serde::from_slice::<ProviderCatalogSnapshot>(reply).is_ok_and(|snapshot| {
        snapshot
            .providers
            .iter()
            .all(|entry| catalog_entry_allowed(grant, entry))
    })
}

pub(crate) fn rejection_error(rejection: SharingRejection) -> RemoteProviderHostError {
    match rejection {
        SharingRejection::Unavailable => failure(
            ProviderErrorKind::UnknownPermanent,
            "mesh_access_unavailable",
            "mesh policy unavailable",
        ),
        _ => quota_error(QuotaError::Denied),
    }
}

pub(crate) fn policy_error(error: LLMError) -> RemoteProviderHostError {
    RemoteProviderHostError::provider_chat("mesh_policy", &error)
}

pub(crate) fn quota_error(error: QuotaError) -> RemoteProviderHostError {
    RemoteProviderHostError::provider_chat("mesh_policy", &error.into_provider_error())
}

pub(crate) fn failure(
    kind: ProviderErrorKind,
    code: &str,
    message: impl Into<String>,
) -> RemoteProviderHostError {
    let failure = ProviderFailure::new(kind, message).with_code(Some(code.into()));
    RemoteProviderHostError::provider_chat("mesh_policy", &LLMError::from(failure))
}
