//! `querymt/agents/list|add|remove`: reading and changing the roster over ACP
//! (design D9). Changes last for the life of the runtime.

use crate::member::MemberSpec;
use crate::members::DelegationMembers;
use crate::roster::{MemberLocation, MemberOrigin, RosterError, RosterGeneration};
use crate::roster_changes::{
    RosterChanged, announce_roster_change, apply_roster_add, apply_roster_remove,
    run_subagent_change_hooks,
};
use querymt_agent_runtime::acp::protocol::{Error, ExtRequest, ExtResponse};
use querymt_agent_runtime::agent::LocalAgentHandle;
use querymt_agent_runtime::agent::handle::utils::{
    ext_json_response, format_error_chain, format_prefixed_error_chain,
};
use querymt_agent_runtime::extension::{
    AgentRuntimeBuilder, CallCx, InstallError, Method, Notification, RawParams, RawReply,
};
use std::sync::Arc;

#[derive(serde::Deserialize, Default)]
struct ListRequest {
    #[serde(default, alias = "profileId")]
    profile_id: Option<String>,
}

#[derive(serde::Deserialize)]
struct AddRequest {
    #[serde(default, alias = "profileId")]
    profile_id: Option<String>,
    agent: MemberSpec,
}

#[derive(serde::Deserialize)]
struct RemoveRequest {
    #[serde(default, alias = "profileId")]
    profile_id: Option<String>,
    id: String,
}

#[derive(serde::Serialize)]
struct AgentEntry<'a> {
    id: &'a str,
    name: &'a str,
    description: &'a str,
    capabilities: &'a [String],
    origin: MemberOrigin,
    location: MemberLocation,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct AgentList<'a> {
    generation: RosterGeneration,
    agents: Vec<AgentEntry<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile_id: Option<&'a str>,
}

fn invalid(message: impl std::fmt::Display) -> Error {
    Error::invalid_params().data(serde_json::json!({ "message": message.to_string() }))
}

/// A refusal of the request is the client's to fix; a member that fails to
/// build is the runtime's.
fn roster_error(error: RosterError) -> Error {
    match error {
        RosterError::Build { .. } => Error::internal_error().data(serde_json::json!({
            "message": format_error_chain(&anyhow::Error::from(error)),
        })),
        error => invalid(error),
    }
}

fn parse<T: serde::de::DeserializeOwned>(req: &ExtRequest, what: &str) -> Result<T, Error> {
    serde_json::from_str(req.params.get())
        .map_err(|error| invalid(format!("invalid {what}: {error}")))
}

/// The runtime a roster request addresses: the profile's, or the serving root.
struct RosterTarget {
    profile: Option<(Arc<LocalAgentHandle>, String)>,
}

impl RosterTarget {
    fn handle<'a>(&'a self, root: &'a LocalAgentHandle) -> &'a LocalAgentHandle {
        self.profile
            .as_ref()
            .map_or(root, |(handle, _)| handle.as_ref())
    }

    fn profile_id(&self) -> Option<&str> {
        self.profile.as_ref().map(|(_, id)| id.as_str())
    }
}

/// The handle whose roster a request addresses: a profile's runtime with
/// `profileId`, otherwise `handle`.
async fn roster_target(
    handle: &LocalAgentHandle,
    profile_id: Option<&str>,
) -> Result<RosterTarget, Error> {
    let Some(profile_id) = profile_id.map(str::trim) else {
        return Ok(RosterTarget { profile: None });
    };
    if profile_id.is_empty() {
        return Err(invalid("profileId must be a non-empty string"));
    }
    let profiles = handle
        .profiles()
        .ok_or_else(|| invalid("profiles are not configured"))?;
    let runtime = profiles
        .runtime_for_profile(profile_id)
        .await
        .map_err(|error| {
            invalid(format!(
                "{} (profile '{profile_id}')",
                format_prefixed_error_chain("Failed to load profile", &error)
            ))
        })?;
    Ok(RosterTarget {
        profile: Some((runtime.handle(), profile_id.to_string())),
    })
}

pub(crate) async fn handle_ext_agents_list(
    handle: &LocalAgentHandle,
    req: ExtRequest,
) -> Result<ExtResponse, Error> {
    let parsed: Option<ListRequest> = parse(&req, "agents/list params")?;
    let requested = parsed.and_then(|request| request.profile_id);
    let target = roster_target(handle, requested.as_deref()).await?;
    let snapshot = crate::members::roster_of(target.handle(handle))
        .map(|roster| roster.snapshot())
        .unwrap_or_default();
    let agents = snapshot
        .iter()
        .map(|member| {
            let info = member.info();
            AgentEntry {
                id: info.id.as_str(),
                name: &info.name,
                description: &info.description,
                capabilities: &info.capabilities,
                origin: member.origin(),
                location: member.location(),
            }
        })
        .collect();
    ext_json_response(&AgentList {
        generation: snapshot.generation(),
        agents,
        profile_id: target.profile_id(),
    })
}

pub(crate) async fn handle_ext_agents_add(
    handle: &LocalAgentHandle,
    req: ExtRequest,
) -> Result<ExtResponse, Error> {
    let parsed: AddRequest = parse(&req, "agents/add params")?;
    let target = roster_target(handle, parsed.profile_id.as_deref()).await?;
    let change = apply_roster_add(target.handle(handle), parsed.agent).map_err(roster_error)?;
    // The hooks that run are the changed runtime's own; the
    // announcement is sent by the handle that serves the client.
    announce_roster_change(handle, &change, target.profile_id()).await;
    run_subagent_change_hooks(target.handle(handle), &change, target.profile_id()).await;
    ext_json_response(&RosterChanged::of(&change, target.profile_id()))
}

pub(crate) async fn handle_ext_agents_remove(
    handle: &LocalAgentHandle,
    req: ExtRequest,
) -> Result<ExtResponse, Error> {
    let parsed: RemoveRequest = parse(&req, "agents/remove params")?;
    let target = roster_target(handle, parsed.profile_id.as_deref()).await?;
    let change = apply_roster_remove(target.handle(handle), &parsed.id).map_err(roster_error)?;
    announce_roster_change(handle, &change, target.profile_id()).await;
    run_subagent_change_hooks(target.handle(handle), &change, target.profile_id()).await;
    ext_json_response(&RosterChanged::of(&change, target.profile_id()))
}

// ── registration ──────────────────────────────────────────────────────────

/// A [`Method`] type and the function that serves it, for a method whose
/// handler parses its own parameters (the invalid-params answer stays what
/// it was).
macro_rules! served {
    ($method:ident, $name:expr, $serve:ident, $call:ident) => {
        pub(crate) struct $method;

        impl Method for $method {
            const NAME: &'static str = $name;
            type Params = RawParams;
            type Reply = RawReply;
        }

        async fn $serve(
            _: &DelegationMembers,
            cx: CallCx<'_>,
            params: RawParams,
        ) -> Result<RawReply, Error> {
            $call(cx.runtime(), params.into_request($name))
                .await
                .map(RawReply::from)
        }
    };
}

served!(
    AgentsList,
    "querymt/agents/list",
    serve_agents_list,
    handle_ext_agents_list
);
served!(
    AgentsAdd,
    "querymt/agents/add",
    serve_agents_add,
    handle_ext_agents_add
);
served!(
    AgentsRemove,
    "querymt/agents/remove",
    serve_agents_remove,
    handle_ext_agents_remove
);

struct AgentsChanged;

impl Notification for AgentsChanged {
    const NAME: &'static str = querymt_agent_runtime::acp::shared::QMT_NOTIFICATION_AGENTS_CHANGED;
    type Payload = serde_json::Value;
}

struct DelegationUpdate;

impl Notification for DelegationUpdate {
    const NAME: &'static str =
        querymt_agent_runtime::acp::shared::QMT_NOTIFICATION_DELEGATION_UPDATE;
    type Payload = serde_json::Value;
}

/// The roster methods and the two notifications of the delegation feature,
/// registered by the extension that holds the roster.
pub(crate) fn install_roster_methods(
    ext: &Arc<DelegationMembers>,
    b: &mut AgentRuntimeBuilder,
) -> Result<(), InstallError> {
    b.method::<AgentsList, _, _>(ext, serve_agents_list)
        .when(|_| true);
    b.method::<AgentsAdd, _, _>(ext, serve_agents_add)
        .when(|_| true);
    b.method::<AgentsRemove, _, _>(ext, serve_agents_remove)
        .when(|_| true);
    let _ = b.notification::<AgentsChanged>();
    let _ = b.notification::<DelegationUpdate>();
    Ok(())
}
