//! First-run setup: whether the app is ready to start a session (desktop
//! `domain/readiness.ts`) and whether setup was finished or skipped
//! (desktop `domain/onboarding.ts`).

use gpui_kit::Context;
use serde::{Deserialize, Serialize};

use super::{AgentsStore, ConnState, ProviderAuth, find_model};
use crate::util::rfc3339_now;

/// Bump to offer setup again after it gains a step existing users need.
pub const ONBOARDING_VERSION: u32 = 1;

/// When setup was finished or skipped; persisted with the preferences.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Onboarding {
    pub version: u32,
    pub completed_at: Option<String>,
    pub skipped_at: Option<String>,
}

impl Onboarding {
    pub fn done(&self) -> bool {
        self.version >= ONBOARDING_VERSION
            && (self.completed_at.is_some() || self.skipped_at.is_some())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CheckId {
    Agent,
    Providers,
    Models,
    Model,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CheckStatus {
    Ok,
    Pending,
    Blocked,
    Warning,
    NotApplicable,
}

/// What resolves an open check.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CheckAction {
    /// Connect (or reconnect) this configured agent.
    RetryAgent(String),
    /// No agent is configured: add one.
    AddAgent,
    /// Sign in or add an API key.
    OpenProviders,
    RefreshProviders(String),
    RefreshModels(String),
    ChooseModel,
}

#[derive(Clone, Debug)]
pub struct Check {
    pub id: CheckId,
    pub title: &'static str,
    pub status: CheckStatus,
    pub reason: Option<String>,
    pub action: Option<CheckAction>,
}

impl Check {
    fn new(
        id: CheckId,
        status: CheckStatus,
        reason: Option<String>,
        action: Option<CheckAction>,
    ) -> Self {
        let title = match id {
            CheckId::Agent => "Agent",
            CheckId::Providers => "Providers",
            CheckId::Models => "Models",
            CheckId::Model => "Model",
        };
        let open = !matches!(status, CheckStatus::Ok | CheckStatus::NotApplicable);
        Self {
            id,
            title,
            status,
            reason: reason.filter(|_| open),
            action: action.filter(|_| open),
        }
    }

    pub fn done(&self) -> bool {
        matches!(self.status, CheckStatus::Ok | CheckStatus::NotApplicable)
    }
}

/// Readiness of the agent new sessions start on.
#[derive(Clone, Debug)]
pub struct Readiness {
    /// Agent the provider and model checks refer to.
    pub agent: Option<String>,
    /// Agent, providers, models, model; in that order.
    pub checks: [Check; 4],
}

impl Readiness {
    pub fn complete(&self) -> bool {
        self.checks.iter().all(Check::done)
    }

    pub fn check(&self, id: CheckId) -> &Check {
        &self.checks[id as usize]
    }

    /// Checks still to resolve, in order.
    pub fn open(&self) -> impl Iterator<Item = &Check> {
        self.checks.iter().filter(|c| !c.done())
    }
}

/// Native local providers (llama.cpp, mistral.rs, izwi) that take no
/// credentials at all: their factory names, plus `mrs`, the name mistral.rs
/// is commonly configured under (the agent reports configured names too).
/// These providers can be set up before they list models.
const CREDENTIAL_FREE_PROVIDERS: &[&str] = &["llama_cpp", "mistralrs", "mrs", "izwi"];

impl ProviderAuth {
    /// A local provider that needs no sign-in or API key.
    pub fn needs_no_credentials(&self) -> bool {
        CREDENTIAL_FREE_PROVIDERS.contains(&self.provider.as_str())
    }

    /// Signed in, an API key is stored or in the environment, or the
    /// provider needs no credentials.
    pub fn usable(&self) -> bool {
        self.needs_no_credentials()
            || self.oauth_status.as_deref() == Some("connected")
            || self.has_stored_api_key
            || self.has_env_api_key
    }
}

impl AgentsStore {
    /// Desktop `evaluateReadiness`, from the store's current state.
    pub fn readiness(&self) -> Readiness {
        use CheckId::*;
        use CheckStatus::*;

        let agent_id = self.primary_agent();
        let agent = match &agent_id {
            Some(_) => Check::new(Agent, Ok, None, None),
            None if self.configs.is_empty() => Check::new(
                Agent,
                Blocked,
                Some("No agent is configured.".into()),
                Some(CheckAction::AddAgent),
            ),
            None if self
                .configs
                .iter()
                .any(|c| self.state(&c.id) == ConnState::Connecting) =>
            {
                Check::new(Agent, Pending, Some("Starting the agent…".into()), None)
            }
            None => {
                let failing = self
                    .prefs
                    .primary_agent
                    .as_deref()
                    .and_then(|id| self.config(id))
                    .or_else(|| self.configs.first())
                    .expect("configs is not empty");
                let reason = match self.state(&failing.id) {
                    ConnState::Failed(reason) => reason,
                    _ => format!("{} is not running.", failing.name),
                };
                Check::new(
                    Agent,
                    Blocked,
                    Some(reason),
                    Some(CheckAction::RetryAgent(failing.id.clone())),
                )
            }
        };
        let (Some(id), Some(rt)) = (
            agent_id.clone(),
            agent_id.as_deref().and_then(|a| self.runtime(a)),
        ) else {
            let na = |id| Check::new(id, NotApplicable, None, None);
            return Readiness {
                agent: None,
                checks: [agent, na(Providers), na(Models), na(Model)],
            };
        };

        // Providers: only agents that manage sign-in report them.
        let providers = if rt.connection.capabilities.is_none() && !rt.models_state.models_loaded {
            Check::new(Providers, Pending, Some("Checking providers…".into()), None)
        } else if !rt.feature("auth") {
            Check::new(Providers, NotApplicable, None, None)
        } else if rt.auth_state.providers.iter().any(ProviderAuth::usable)
            || rt.models_state.models.iter().any(|model| {
                model.node_id.is_none()
                    && !model.provider.is_empty()
                    && !rt.models_state.model_errors.contains_key(&model.provider)
                    && rt.auth_state.providers.iter().any(|provider| {
                        provider.provider == model.provider
                            && provider.scoped_credentials
                            && provider.env_var_name.is_none()
                            && !provider.supports_oauth
                            && provider.oauth_status.is_none()
                    })
            })
        {
            Check::new(Providers, Ok, None, None)
        } else if let Some(err) = &rt.auth_state.providers_error {
            Check::new(
                Providers,
                Blocked,
                Some(format!("Could not load providers: {err}")),
                Some(CheckAction::RefreshProviders(id.clone())),
            )
        } else if !rt.auth_state.providers_loaded {
            Check::new(Providers, Pending, Some("Checking providers…".into()), None)
        } else {
            let expired: Vec<&str> = rt
                .auth_state
                .providers
                .iter()
                .filter(|p| p.oauth_status.as_deref() == Some("expired"))
                .map(|p| p.display_name.as_str())
                .collect();
            if expired.is_empty() {
                Check::new(
                    Providers,
                    Blocked,
                    Some("No provider is connected. Connect one to load models.".into()),
                    Some(CheckAction::OpenProviders),
                )
            } else {
                Check::new(
                    Providers,
                    Warning,
                    Some(format!(
                        "Sign-in expired for {}. Reconnect to continue.",
                        expired.join(", ")
                    )),
                    Some(CheckAction::OpenProviders),
                )
            }
        };

        let models = if !rt.models_state.models.is_empty() {
            Check::new(Models, Ok, None, None)
        } else if !rt.models_state.models_loaded || rt.pending.contains("models") {
            Check::new(Models, Pending, Some("Loading models…".into()), None)
        } else if matches!(providers.status, Blocked | Warning) {
            Check::new(
                Models,
                Blocked,
                Some("No models available. Connect a provider first.".into()),
                Some(CheckAction::OpenProviders),
            )
        } else {
            Check::new(
                Models,
                Blocked,
                Some("The agent returned no models.".into()),
                Some(CheckAction::RefreshModels(id.clone())),
            )
        };

        let chosen = self
            .prefs
            .launch_models
            .get(&id)
            .and_then(|key| find_model(&rt.models_state.models, key));
        let model = if rt.models_state.models.is_empty() {
            Check::new(Model, NotApplicable, None, None)
        } else if chosen.is_some() {
            Check::new(Model, Ok, None, None)
        } else {
            Check::new(
                Model,
                Blocked,
                Some("Choose a model for new sessions.".into()),
                Some(CheckAction::ChooseModel),
            )
        };

        Readiness {
            agent: Some(id),
            checks: [agent, providers, models, model],
        }
    }

    /// Agents are done connecting and loading; a first run can decide now.
    pub fn settled(&self) -> bool {
        self.configs.iter().all(|c| match self.state(&c.id) {
            ConnState::Connecting => false,
            ConnState::Connected => self.runtime(&c.id).is_none_or(|rt| {
                rt.models_state.models_loaded
                    && (rt.auth_state.providers_loaded || !rt.feature("auth"))
            }),
            _ => true,
        })
    }

    /// Record setup as finished or skipped. A usage data choice that was not
    /// made (setup skipped before the page) takes the default, on.
    pub fn finish_onboarding(&mut self, skipped: bool, cx: &mut Context<Self>) {
        let now = rfc3339_now();
        self.prefs.onboarding = Onboarding {
            version: ONBOARDING_VERSION,
            completed_at: (!skipped).then(|| now.clone()),
            skipped_at: skipped.then_some(now),
        };
        let in_setup = self.first_run;
        self.first_run = false;
        let decided_now = self.prefs.telemetry.is_none();
        if decided_now {
            self.prefs.telemetry = Some(true);
        }
        self.save();
        if decided_now {
            self.apply_telemetry(in_setup, cx);
        }
    }

    /// Whether the usage data page still has to be shown: not asked yet, and
    /// the environment does not already decide.
    pub fn telemetry_undecided(&self) -> bool {
        self.prefs.telemetry.is_none() && !self.telemetry_locked()
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        AgentConfig, AgentRuntime, AuthState, Connection, Endpoint, HashMap, LaunchState,
        ModelsState, Prefs,
    };
    use super::*;
    use serde_json::json;

    fn store(state: ConnState, runtime: AgentRuntime) -> AgentsStore {
        AgentsStore {
            configs: vec![AgentConfig {
                id: "a".into(),
                name: "Local qmtcode".into(),
                endpoint: Endpoint::Process {
                    command: "qmtcode --acp".into(),
                },
                auto_start: true,
                host_managed: false,
            }],
            prefs: Prefs::default(),
            launch: LaunchState::default(),
            mcp: Default::default(),
            mcp_live: Default::default(),
            open_sessions: Default::default(),
            requests: Default::default(),
            runtime: HashMap::from([(
                "a".to_string(),
                AgentRuntime {
                    connection: Connection {
                        state,
                        ..runtime.connection
                    },
                    ..runtime
                },
            )]),
            first_run: false,
            join: None,
            waiting_links: Vec::new(),
            sidebar: Default::default(),
            early_commands: Default::default(),
            quotes: Default::default(),
            drafts: Default::default(),
            #[cfg(not(target_family = "wasm"))]
            updates: Default::default(),
            #[cfg(not(target_family = "wasm"))]
            mesh_switch: Default::default(),
            #[cfg(not(target_family = "wasm"))]
            exiting: Default::default(),
        }
    }

    fn statuses(r: &Readiness) -> [CheckStatus; 4] {
        r.checks.clone().map(|c| c.status)
    }

    fn auth_agent() -> AgentRuntime {
        AgentRuntime {
            connection: Connection {
                capabilities: Some(json!({ "features": { "auth": true } })),
                ..Default::default()
            },
            models_state: ModelsState {
                models_loaded: true,
                ..Default::default()
            },
            auth_state: AuthState {
                providers_loaded: true,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn no_agent_blocks_and_offers_to_add_one() {
        let mut s = store(ConnState::Idle, AgentRuntime::default());
        s.configs.clear();
        let r = s.readiness();
        assert_eq!(r.check(CheckId::Agent).action, Some(CheckAction::AddAgent));
        assert!(!r.complete());
        assert_eq!(r.open().count(), 1);
    }

    #[test]
    fn failed_agent_offers_retry_with_its_reason() {
        let s = store(
            ConnState::Failed("spawn failed".into()),
            AgentRuntime::default(),
        );
        let agent = s.readiness().check(CheckId::Agent).clone();
        assert_eq!(agent.status, CheckStatus::Blocked);
        assert_eq!(agent.reason.as_deref(), Some("spawn failed"));
        assert_eq!(agent.action, Some(CheckAction::RetryAgent("a".into())));
        assert!(!s.settled() || s.readiness().agent.is_none());
    }

    #[test]
    fn connecting_agent_is_pending() {
        let s = store(ConnState::Connecting, AgentRuntime::default());
        assert_eq!(
            s.readiness().check(CheckId::Agent).status,
            CheckStatus::Pending
        );
        assert!(!s.settled());
    }

    #[test]
    fn no_provider_blocks_models_and_points_to_providers() {
        let s = store(ConnState::Connected, auth_agent());
        let r = s.readiness();
        use CheckStatus::*;
        assert_eq!(statuses(&r), [Ok, Blocked, Blocked, NotApplicable]);
        assert_eq!(
            r.check(CheckId::Models).action,
            Some(CheckAction::OpenProviders)
        );
        assert!(s.settled());
    }

    #[test]
    fn a_signed_in_mcp_server_is_not_a_provider() {
        let mut rt = auth_agent();
        let status = json!({ "providers": [
            { "provider": "mcp:linear", "display_name": "mcp:linear", "oauth_status": "connected", "supports_oauth": true },
            { "provider": "openai", "display_name": "OpenAI", "oauth_status": "not_authenticated" }
        ]});
        (rt.auth_state.providers, rt.auth_state.mcp_servers) =
            super::super::parse_auth_status(&status);
        assert_eq!(rt.auth_state.providers.len(), 1);
        assert_eq!(rt.auth_state.mcp_servers.len(), 1);
        assert_eq!(rt.auth_state.mcp_servers[0].provider, "mcp:linear");
        let r = store(ConnState::Connected, rt).readiness();
        assert_eq!(r.check(CheckId::Providers).status, CheckStatus::Blocked);
    }

    #[test]
    fn local_providers_are_usable_without_credentials() {
        // What the agent reports for a provider with no sign-in and no key.
        let providers = |id: &str| -> Check {
            let mut rt = auth_agent();
            let status = json!({ "providers": [
                { "provider": id, "display_name": id, "oauth_status": null,
                  "has_stored_api_key": false, "has_env_api_key": false,
                  "env_var_name": null, "supports_oauth": false }
            ]});
            (rt.auth_state.providers, _) = super::super::parse_auth_status(&status);
            store(ConnState::Connected, rt)
                .readiness()
                .check(CheckId::Providers)
                .clone()
        };
        for local in ["llama_cpp", "mistralrs", "mrs", "izwi"] {
            assert_eq!(providers(local).status, CheckStatus::Ok, "{local}");
        }
        assert_eq!(providers("openai").status, CheckStatus::Blocked);
    }

    #[test]
    fn configured_provider_can_be_ready_from_its_model_catalog() {
        let catalog = json!({"models": [{"id": "custom/m", "provider": "custom"}]});
        let outcomes = [
            (Some(true), true),
            (Some(true), false),
            (Some(false), true),
            (None, true),
        ]
        .map(|(scoped, available)| {
            let mut rt = auth_agent();
            let mut status = json!({"providers": [{"provider": "custom"}]});
            if let Some(scoped) = scoped {
                status["providers"][0]["scoped_credentials"] = json!(scoped);
            }
            (rt.auth_state.providers, _) = super::super::parse_auth_status(&status);
            rt.models_state.models = super::super::parse_models(&catalog);
            if !available {
                rt.models_state
                    .model_errors
                    .insert("custom".into(), "Unavailable".into());
            }
            let mut s = store(ConnState::Connected, rt);
            s.prefs.launch_models.insert("a".into(), "custom/m".into());
            let ready = s.readiness().complete();
            println!("catalog available={available}: setup ready={ready}");
            ready
        });
        assert_eq!(outcomes, [true, false, false, false]);
    }

    #[test]
    fn a_catalog_does_not_replace_a_provider_sign_in() {
        let mut rt = auth_agent();
        rt.auth_state.providers = vec![ProviderAuth {
            provider: "account".into(),
            oauth_status: Some("expired".into()),
            ..Default::default()
        }];
        rt.models_state.models = super::super::parse_models(
            &json!({"models": [{"id": "account/m", "provider": "account"}]}),
        );
        let s = store(ConnState::Connected, rt);
        assert_eq!(
            s.readiness().check(CheckId::Providers).status,
            CheckStatus::Warning
        );
    }

    #[test]
    fn ready_once_a_model_is_chosen() {
        let mut rt = auth_agent();
        rt.auth_state.providers = vec![ProviderAuth {
            provider: "codex".into(),
            display_name: "Codex".into(),
            oauth_status: Some("connected".into()),
            has_stored_api_key: false,
            has_env_api_key: false,
            env_var_name: None,
            supports_oauth: true,
            preferred_method: None,
            mcp_url: None,
            ..Default::default()
        }];
        rt.models_state.models = super::super::parse_models(&json!({ "models": [
            { "id": "codex/m", "provider": "codex", "model": "m" }
        ]}));
        let mut s = store(ConnState::Connected, rt);
        assert_eq!(
            s.readiness().check(CheckId::Model).action,
            Some(CheckAction::ChooseModel)
        );
        s.prefs.launch_models.insert("a".into(), "codex/m".into());
        assert!(s.readiness().complete());
    }

    #[test]
    fn agent_without_auth_skips_providers() {
        let rt = AgentRuntime {
            connection: Connection {
                capabilities: Some(json!({ "features": {} })),
                ..Default::default()
            },
            models_state: ModelsState {
                models_loaded: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let r = store(ConnState::Connected, rt).readiness();
        use CheckStatus::*;
        assert_eq!(statuses(&r), [Ok, NotApplicable, Blocked, NotApplicable]);
        assert_eq!(
            r.check(CheckId::Models).action,
            Some(CheckAction::RefreshModels("a".into()))
        );
    }

    #[gpui_kit::test]
    fn onboarding_is_done_once_finished_or_skipped(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        assert!(!Onboarding::default().done());
        let entity = cx.new(|_| {
            let mut s = store(ConnState::Idle, AgentRuntime::default());
            s.first_run = true;
            s
        });
        cx.update(|cx| entity.update(cx, |s, cx| s.finish_onboarding(true, cx)));
        cx.update(|cx| {
            let s = entity.read(cx);
            assert!(s.prefs.onboarding.done() && s.prefs.onboarding.skipped_at.is_some());
            assert!(!s.first_run);
            // Skipping before the usage data page takes the default: on.
            assert_eq!(s.prefs.telemetry, Some(true));
        });
    }

    #[gpui_kit::test]
    fn finishing_setup_keeps_a_choice_made_on_the_page(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let entity = cx.new(|_| {
            let mut s = store(ConnState::Idle, AgentRuntime::default());
            s.first_run = true;
            s.prefs.telemetry = Some(false);
            s
        });
        cx.update(|cx| entity.update(cx, |s, cx| s.finish_onboarding(false, cx)));
        cx.update(|cx| assert_eq!(entity.read(cx).prefs.telemetry, Some(false)));
    }
}
