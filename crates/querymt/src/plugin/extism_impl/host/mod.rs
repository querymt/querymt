#[cfg(not(feature = "model-registry"))]
use crate::providers::ProvidersRegistry;
use crate::{
    HTTPLLMProvider, LLMProvider,
    adapters::LLMProviderFromHTTP,
    auth::ApiKeyResolver,
    chat::{
        ChatCall, ChatCapabilities, ChatMessage, ChatOutput, ChatProvider, StreamChunk, Tool,
        http::{ChatStreamParser, HTTPChatProvider},
    },
    completion::{
        CompletionProvider, CompletionRequest, CompletionResponse, http::HTTPCompletionProvider,
    },
    embedding::{EmbeddingProvider, http::HTTPEmbeddingProvider},
    error::LLMError,
    plugin::{
        AccountReport, Fut, HTTPLLMProviderFactory, LLMProviderFactory, ProviderAccount,
        extism_impl::{
            ExtismAccountParseRequest, ExtismAccountRequest, ExtismChatChunk,
            ExtismChatChunkParseRequest, ExtismChatParseRequest, ExtismChatPrepareRequest,
            ExtismChatRequest, ExtismChatResponse, ExtismChatStreamParserRequest,
            ExtismCompleteParseRequest, ExtismEmbedParseRequest, ExtismEmbedRequest,
            ExtismListModelsParseRequest, ExtismListModelsRequest, ExtismPreparedChatRequest,
            ExtismSttRequest, ExtismSttResponse, ExtismTtsRequest, ExtismTtsResponse,
            ExtismVoiceConfig, ITEM_AWARE_CHAT_CONTRACT_VERSION, PREPARED_CHAT_CONTRACT_VERSION,
            SerializableHttpRequest, SerializableHttpResponse,
            messages_require_item_aware_contract,
        },
    },
    stt, tts,
};

use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use extism::{Manifest, Plugin, PluginBuilder, Wasm, convert::Json};
use futures::FutureExt;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};
#[cfg(feature = "tracing")]
use tracing::instrument;
use url::Url;

mod loader;
pub use loader::ExtismLoader;

mod functions;

use super::{ExtismCompleteRequest, PluginError};

/// Decode a `(Error, i32)` pair from `call_get_error_code` into a typed [`LLMError`].
///
/// The error code identifies the [`LLMError`] variant, and the error string
/// is JSON-serialized [`PluginError`] payload.
fn decode_plugin_error(e: extism::Error, code: i32) -> LLMError {
    let raw = format!("{:#}", e);
    PluginError::decode(code, &raw)
}

fn parse_config_json(cfg: &str) -> Result<Value, LLMError> {
    serde_json::from_str(cfg).map_err(LLMError::from)
}

fn decode_classified_plugin_error(error: PluginError) -> LLMError {
    LLMError::from_payload(error.payload)
}

macro_rules! with_host_functions {
    ($builder:expr, $user_data:expr) => {
        $builder
            .with_wasi(true)
            .with_function_in_namespace(
                "extism:host/user",
                "qmt_http_request",
                [extism::PTR],
                [extism::PTR],
                $user_data.clone(),
                functions::qmt_http_request,
            )
            .with_function_in_namespace(
                "extism:host/user",
                "qmt_http_stream_open",
                [extism::PTR],
                [extism::PTR],
                $user_data.clone(),
                functions::qmt_http_stream_open,
            )
            .with_function_in_namespace(
                "extism:host/user",
                "qmt_http_stream_next",
                [extism::PTR],
                [extism::PTR],
                $user_data.clone(),
                functions::qmt_http_stream_next,
            )
            .with_function_in_namespace(
                "extism:host/user",
                "qmt_http_stream_close",
                [extism::PTR],
                [],
                $user_data.clone(),
                functions::qmt_http_stream_close,
            )
            .with_function_in_namespace(
                "extism:host/user",
                "qmt_yield_chunk",
                [extism::PTR],
                [],
                $user_data.clone(),
                functions::qmt_yield_chunk,
            )
            .with_function_in_namespace(
                "extism:host/user",
                "qmt_log",
                [extism::PTR],
                [],
                $user_data.clone(),
                functions::qmt_log,
            )
    };
}

#[derive(Clone)]
pub struct ExtismFactory {
    plugin: Arc<Mutex<Plugin>>,
    name: String,
    user_data: Option<extism::UserData<functions::HostState>>,
    allowed_hosts: Vec<String>,
    /// Hosts the plugin declared for account requests through its optional
    /// `account_hosts` export. Used only by the account host check; never part
    /// of the plugin's own HTTP reach.
    account_hosts: Vec<String>,
}

/// Reads the plugin's optional `account_hosts` export; a plugin without it, or
/// one whose export fails, declares no hosts.
fn read_account_hosts(plugin: &Mutex<Plugin>) -> Vec<String> {
    let mut plug = plugin.lock().unwrap();
    if !plug.function_exists("account_hosts") {
        return Vec::new();
    }
    match plug.call::<_, Json<Vec<String>>>("account_hosts", ()) {
        Ok(Json(hosts)) => hosts.into_iter().filter(|h| !h.is_empty()).collect(),
        Err(error) => {
            log::warn!("Ignoring plugin account_hosts export that failed: {error:#}");
            Vec::new()
        }
    }
}

/// An empty allow-list allows every host, as for plugin-initiated HTTP.
fn host_is_allowed(allowed_hosts: &[String], host: &str) -> bool {
    allowed_hosts.is_empty() || allowed_hosts.iter().any(|h| h == host)
}

fn call_plugin_str(plugin: Arc<Mutex<Plugin>>, func: &str, arg: &Value) -> anyhow::Result<String> {
    let input = serde_json::to_string(arg)?;
    let input_bytes = input.into_bytes();

    let mut plug = plugin.lock().unwrap();
    let output_bytes: Vec<u8> = plug.call(func, &input_bytes)?;
    Ok(std::str::from_utf8(&output_bytes)?.to_string())
}

fn add_allowed_host(allowed_hosts: &mut Vec<String>, host: String) {
    if !host.is_empty() && !allowed_hosts.iter().any(|h| h == &host) {
        allowed_hosts.push(host);
    }
}

fn host_from_base_url(base_url: &str) -> Option<String> {
    Url::parse(base_url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
}

fn configured_base_url(config: &Option<HashMap<String, toml::Value>>) -> Option<String> {
    config
        .as_ref()
        .and_then(|runtime_cfg| runtime_cfg.get("base_url"))
        .and_then(toml::Value::as_str)
        .map(str::to_string)
}

fn configured_allowed_hosts(
    config: &Option<HashMap<String, toml::Value>>,
) -> Result<Vec<String>, LLMError> {
    let Some(runtime_cfg) = config else {
        return Ok(Vec::new());
    };
    let Some(hosts) = runtime_cfg.get("allowed_hosts") else {
        return Ok(Vec::new());
    };

    hosts
        .clone()
        .try_into()
        .map_err(|e| LLMError::GenericError(format!("{:#}", e)))
}

fn build_allowed_hosts(
    config: &Option<HashMap<String, toml::Value>>,
    plugin_default_base_url: Option<&str>,
) -> Result<Vec<String>, LLMError> {
    let mut allowed_hosts = Vec::new();

    for host in configured_allowed_hosts(config)? {
        add_allowed_host(&mut allowed_hosts, host);
    }

    if let Some(base_url) = configured_base_url(config) {
        if let Some(host) = host_from_base_url(&base_url) {
            add_allowed_host(&mut allowed_hosts, host);
        } else {
            log::warn!(
                "Ignoring invalid configured base_url while deriving allowed hosts: {}",
                base_url
            );
        }
        return Ok(allowed_hosts);
    }

    if let Some(base_url) = plugin_default_base_url
        && let Some(host) = host_from_base_url(base_url)
    {
        add_allowed_host(&mut allowed_hosts, host);
    }

    Ok(allowed_hosts)
}

impl ExtismFactory {
    #[cfg_attr(
        feature = "tracing",
        instrument(name = "extism_factory.load", skip_all)
    )]
    pub fn load(
        wasm_content: Vec<u8>,
        config: &Option<HashMap<String, toml::Value>>,
        config_name: Option<&str>,
    ) -> Result<Self, LLMError> {
        let mut env_map: HashMap<_, _> = std::env::vars().collect();

        #[cfg(feature = "model-registry")]
        let providers_registry = crate::providers::providers_registry()?;
        #[cfg(not(feature = "model-registry"))]
        let providers_registry = std::sync::Arc::new(ProvidersRegistry {
            providers: HashMap::new(),
        });
        env_map.insert(
            "PROVIDERS_REGISTRY_DATA".to_string(),
            serde_json::to_string(&*providers_registry)?,
        );

        let initial_manifest =
            Manifest::new([Wasm::data(wasm_content.clone())]).with_config(env_map.iter());

        let tokio_handle = tokio::runtime::Handle::current();
        let init_user_data = extism::UserData::new(functions::HostState::new(
            "unknown".to_string(),
            Vec::<String>::new(),
            tokio_handle.clone(),
        ));
        let init_builder =
            with_host_functions!(PluginBuilder::new(initial_manifest), init_user_data);

        let init_plugin = Arc::new(Mutex::new(
            init_builder
                .build()
                .map_err(|e| LLMError::PluginError(format!("{:#}", e)))?,
        ));

        let plugin_name = call_plugin_str(init_plugin.clone(), "name", &Value::Null)
            .map_err(|e| LLMError::PluginError(format!("{:#}", e)))?;
        let name = if let Some(cfg_name) = config_name {
            if cfg_name != plugin_name {
                log::warn!(
                    "Plugin name mismatch: config name is '{}', but plugin reports '{}'. Using config name.",
                    cfg_name,
                    plugin_name
                );
            }
            cfg_name.to_string()
        } else {
            plugin_name
        };
        let plugin_default_base_url =
            call_plugin_str(init_plugin.clone(), "base_url", &Value::Null).ok();
        let allowed_hosts = build_allowed_hosts(config, plugin_default_base_url.as_deref())?;
        let account_hosts = read_account_hosts(&init_plugin);
        drop(init_plugin);

        log::debug!(
            "Extism provider '{}' allowed hosts: {}; account hosts: {}",
            name,
            allowed_hosts.join(", "),
            account_hosts.join(", ")
        );

        let manifest = Manifest::new([Wasm::data(wasm_content)])
            .with_allowed_hosts(allowed_hosts.clone().into_iter())
            .with_config(env_map.into_iter());

        let user_data = extism::UserData::new(functions::HostState::new(
            name.clone(),
            allowed_hosts.clone(),
            tokio_handle,
        ));
        let builder = with_host_functions!(PluginBuilder::new(manifest), user_data);

        let plugin = Arc::new(Mutex::new(
            builder
                .build()
                .map_err(|e| LLMError::PluginError(format!("{:#}", e)))?,
        ));

        {
            let mut plugin_guard = plugin.lock().unwrap();
            let max_level: usize = match log::max_level() {
                log::LevelFilter::Off => 0,
                log::LevelFilter::Error => 1,
                log::LevelFilter::Warn => 2,
                log::LevelFilter::Info => 3,
                log::LevelFilter::Debug => 4,
                log::LevelFilter::Trace => 5,
            };
            let _: () = plugin_guard
                .call("init_logging", Json(max_level))
                .map_err(|e| {
                    LLMError::PluginError(format!("failed to init plugin logging: {:#}", e))
                })?;
        }

        Ok(Self {
            plugin,
            name,
            user_data: Some(user_data),
            allowed_hosts,
            account_hosts,
        })
    }

    fn call(&self, func: &str, arg: &Value) -> anyhow::Result<String> {
        call_plugin_str(self.plugin.clone(), func, arg)
    }

    fn validate_runtime_base_url(&self, cfg: &Value) -> Result<(), LLMError> {
        validate_runtime_base_url(&self.name, &self.allowed_hosts, cfg)
    }

    /// The host runs account requests itself, outside the plugin's HTTP host
    /// functions, so it applies the allow-list here: a request goes only to an
    /// allowed host or one the plugin declared at load.
    fn check_account_host(
        &self,
        uri: &http::Uri,
        base_url: Option<&http::Uri>,
    ) -> Result<(), LLMError> {
        let Some(host) = uri.host().filter(|host| !host.is_empty()) else {
            return Err(LLMError::InvalidRequest(
                "Account request requires an absolute URL".into(),
            ));
        };
        let allowed = |hosts: &[String]| hosts.iter().any(|h| h.eq_ignore_ascii_case(host));
        if !self.allowed_hosts.is_empty()
            && !allowed(&self.allowed_hosts)
            && !allowed(&self.account_hosts)
        {
            return Err(LLMError::InvalidRequest(format!(
                "Provider '{}' account request host '{}' is not allowed by the loaded plugin manifest. Add it to [providers.config].allowed_hosts.",
                self.name, host
            )));
        }
        match uri.scheme_str() {
            Some("https") => Ok(()),
            Some("http") if base_url.is_some_and(|base| base.scheme_str() == Some("http")
                    && base.host().is_some_and(|h| h.eq_ignore_ascii_case(host))
                    && base.port_u16().unwrap_or(80) == uri.port_u16().unwrap_or(80)) => Ok(()),
            _ => Err(LLMError::InvalidRequest(
                "Account request requires HTTPS unless it targets the configured HTTP base URL origin".into(),
            )),
        }
    }

    fn validate_plugin_config(&self, cfg: &Value) -> Result<(), LLMError> {
        let mut plug = self.plugin.lock().unwrap();
        let _: Json<Value> = plug
            .call_get_error_code("from_config", Json(cfg.clone()))
            .map_err(|(e, code)| decode_plugin_error(e, code))?;
        Ok(())
    }
}

fn validate_runtime_base_url(
    provider_name: &str,
    allowed_hosts: &[String],
    cfg: &Value,
) -> Result<(), LLMError> {
    let Some(base_url) = cfg.get("base_url").and_then(Value::as_str) else {
        return Ok(());
    };
    let Some(host) = host_from_base_url(base_url) else {
        return Err(LLMError::InvalidRequest(format!(
            "Invalid base_url for provider '{}': {}",
            provider_name, base_url
        )));
    };
    if host_is_allowed(allowed_hosts, &host) {
        return Ok(());
    }

    Err(LLMError::InvalidRequest(format!(
        "Provider '{}' base_url host '{}' is not allowed by the loaded plugin manifest. Add it to [providers.config].allowed_hosts or set [providers.config].base_url before building.",
        provider_name, host
    )))
}

impl ExtismFactory {
    fn supports_http_adapter_abi(&self) -> bool {
        let plug = self.plugin.lock().unwrap();
        plug.function_exists("prepare_chat_request")
            && plug.function_exists("parse_chat_response")
            && plug.function_exists("list_models_request")
            && plug.function_exists("parse_list_models_response")
    }
}

impl LLMProviderFactory for ExtismFactory {
    fn name(&self) -> &str {
        &self.name
    }

    fn config_schema(&self) -> String {
        self.call("config_schema", &Value::Null)
            .expect("config_schema() must return valid JSON string")
    }

    fn from_config(&self, cfg: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
        let cfg_value = parse_config_json(cfg)?;
        self.validate_runtime_base_url(&cfg_value)?;

        self.validate_plugin_config(&cfg_value)?;

        let provider = ExtismProvider {
            plugin: self.plugin.clone(),
            config: cfg_value,
            user_data: self.user_data.clone(),
            key_resolver: None,
            capabilities: OnceLock::new(),
        };

        if self.supports_http_adapter_abi() {
            let http_provider: Box<dyn HTTPLLMProvider> = Box::new(provider);
            let name = LLMProviderFactory::name(self).to_string();
            return Ok(Box::new(
                LLMProviderFromHTTP::new(http_provider)
                    .with_name(name)
                    .for_openai_endpoint(crate::plugin::adapters::is_openai_http(self)),
            ));
        }

        Ok(Box::new(provider))
    }

    fn list_models<'a>(&'a self, cfg: &str) -> Fut<'a, Result<Vec<String>, LLMError>> {
        // list_models can do host HTTP calls, so run the Extism VM call off the Tokio runtime
        // thread to avoid deadlocks on current-thread runtimes.
        let cfg_value = match parse_config_json(cfg) {
            Ok(value) => value,
            Err(error) => return Box::pin(async move { Err(error) }),
        };

        if self.supports_http_adapter_abi() {
            enum ModelList {
                Static(Vec<String>),
                Request(Box<http::Request<Vec<u8>>>, bool),
            }

            let factory = self.clone();
            let cfg = cfg.to_owned();
            let caller_span = tracing::Span::current();
            return async move {
                // Even short WASM calls can invoke synchronous WASI, which blocks on Tokio.
                let prepared = tokio::task::spawn_blocking(move || {
                    let _guard = caller_span.enter();
                    if let Some(result) = factory.list_models_static(&cfg) {
                        return result.map(ModelList::Static);
                    }
                    let req = factory.list_models_request(&cfg)?;
                    Ok(ModelList::Request(
                        Box::new(req),
                        crate::plugin::adapters::is_openai_http(&factory),
                    ))
                })
                .await
                .map_err(|e| {
                    LLMError::PluginError(format!(
                        "Extism list_models preparation join error: {e:#}"
                    ))
                })??;

                let (req, openai) = match prepared {
                    ModelList::Static(models) => return Ok(models),
                    ModelList::Request(req, openai) => (*req, openai),
                };
                let resp = crate::outbound::call_provider_outbound(req, openai).await?;
                let factory = self.clone();
                let caller_span = tracing::Span::current();
                tokio::task::spawn_blocking(move || {
                    let _guard = caller_span.enter();
                    factory.parse_list_models(resp)
                })
                .await
                .map_err(|e| {
                    LLMError::PluginError(format!("Extism list_models parsing join error: {e:#}"))
                })?
            }
            .boxed();
        }

        let plugin = self.plugin.clone();
        let user_data = self.user_data.clone();
        let caller_span = tracing::Span::current();
        async move {
            tokio::task::spawn_blocking(move || {
                let _guard = caller_span.enter();
                let mut plug = plugin.lock().unwrap();

                // Reset any stale cancellation state left over from a previously dropped future
                // (e.g. a cancelled chat/stream call). Without this reset, the cancel_watch_rx is
                // still `true`, causing qmt_http_request to return HTTP 499 immediately and the
                // plugin to surface {"kind":"Cancelled"} on every subsequent list_models call.
                if let Some(ud) = &user_data
                    && let Ok(state) = ud.get()
                {
                    let mut state_guard = state.lock().unwrap();
                    state_guard.cancel_state = functions::CancelState::NotCancelled;
                    let _ = state_guard.cancel_watch_tx.send(false);
                }

                let out: Json<Vec<String>> = plug
                    .call_get_error_code("list_models", Json(cfg_value))
                    .map_err(|(e, code)| decode_plugin_error(e, code))?;
                Ok::<_, LLMError>(out.0)
            })
            .await
            .map_err(|e| LLMError::PluginError(format!("Extism list_models join error: {:#}", e)))?
        }
        .boxed()
    }

    fn account<'a>(&'a self, cfg: &str) -> Fut<'a, Result<AccountReport, LLMError>> {
        if !self.supports_http_adapter_abi() {
            return Box::pin(async { Ok(AccountReport::Unsupported) });
        }

        let factory = self.clone();
        let cfg = cfg.to_owned();
        let caller_span = tracing::Span::current();
        async move {
            // Plugin calls can invoke synchronous WASI, which blocks on Tokio.
            let prepared = tokio::task::spawn_blocking(move || {
                let _guard = caller_span.enter();
                factory.account_request(&cfg)
            })
            .await
            .map_err(|e| {
                LLMError::PluginError(format!("Extism account preparation join error: {e:#}"))
            })??;
            let Some(req) = prepared else {
                return Ok(AccountReport::Unsupported);
            };

            let resp = crate::outbound::call_outbound(req).await?;
            let factory = self.clone();
            let caller_span = tracing::Span::current();
            tokio::task::spawn_blocking(move || {
                let _guard = caller_span.enter();
                factory.parse_account(resp)
            })
            .await
            .map_err(|e| {
                LLMError::PluginError(format!("Extism account parsing join error: {e:#}"))
            })?
            .map(AccountReport::Account)
        }
        .boxed()
    }

    fn as_http(&self) -> Option<&dyn crate::plugin::http::HTTPLLMProviderFactory> {
        // Only return Some if the plugin is HTTP-based
        // Check if plugin exports the api_key_name function (exported by impl_extism_http_plugin!)
        let is_http_based = self.supports_http_adapter_abi();

        if is_http_based {
            log::debug!(
                "Extism plugin '{}' detected as HTTP-based provider",
                self.name
            );
            Some(self)
        } else {
            log::debug!(
                "Extism plugin '{}' detected as non-HTTP provider",
                self.name
            );
            None
        }
    }
}

impl HTTPLLMProviderFactory for ExtismFactory {
    fn name(&self) -> &str {
        (self as &dyn LLMProviderFactory).name()
    }

    fn config_schema(&self) -> String {
        (self as &dyn LLMProviderFactory).config_schema()
    }

    fn from_config(&self, cfg: &str) -> Result<Box<dyn crate::HTTPLLMProvider>, LLMError> {
        let cfg_value = parse_config_json(cfg)?;
        self.validate_runtime_base_url(&cfg_value)?;

        self.validate_plugin_config(&cfg_value)?;

        let provider = ExtismProvider {
            plugin: self.plugin.clone(),
            config: cfg_value,
            user_data: self.user_data.clone(),
            key_resolver: None,
            capabilities: OnceLock::new(),
        };
        Ok(Box::new(provider))
    }

    fn list_models_static(&self, cfg: &str) -> Option<Result<Vec<String>, LLMError>> {
        let cfg_value = match parse_config_json(cfg) {
            Ok(value) => value,
            Err(error) => return Some(Err(error)),
        };

        let mut plug = self.plugin.lock().unwrap();
        if !plug.function_exists("list_models_static") {
            return None;
        }

        let out: Result<Json<Option<Vec<String>>>, (extism::Error, i32)> = plug
            .call_get_error_code(
                "list_models_static",
                Json(ExtismListModelsRequest { cfg: cfg_value }),
            );

        match out {
            Ok(Json(Some(models))) => Some(Ok(models)),
            Ok(Json(None)) => None,
            Err((e, code)) => Some(Err(decode_plugin_error(e, code))),
        }
    }

    fn list_models_request(&self, cfg: &str) -> Result<http::Request<Vec<u8>>, LLMError> {
        let cfg_value = parse_config_json(cfg)?;
        self.validate_runtime_base_url(&cfg_value)?;

        let mut plug = self.plugin.lock().unwrap();
        let req: Json<SerializableHttpRequest> = plug
            .call_get_error_code(
                "list_models_request",
                Json(ExtismListModelsRequest { cfg: cfg_value }),
            )
            .map_err(|(e, code)| decode_plugin_error(e, code))?;
        Ok(req.0.req)
    }

    fn parse_list_models(&self, resp: http::Response<Vec<u8>>) -> Result<Vec<String>, LLMError> {
        let mut plug = self.plugin.lock().unwrap();
        let out: Json<Vec<String>> = plug
            .call_get_error_code(
                "parse_list_models_response",
                Json(ExtismListModelsParseRequest {
                    resp: SerializableHttpResponse { resp },
                }),
            )
            .map_err(|(e, code)| decode_plugin_error(e, code))?;
        Ok(out.0)
    }

    fn api_key_name(&self) -> Option<String> {
        self.call("api_key_name", &Value::Null) // → Result<&'static str, _>
            .ok() // → Option<&'static str>
            .filter(|s| !s.is_empty())
    }

    /// Builds the plugin's account request and refuses one whose host is
    /// neither allowed nor declared, so no caller can bypass the check.
    fn account_request(&self, cfg: &str) -> Result<Option<http::Request<Vec<u8>>>, LLMError> {
        let cfg_value = parse_config_json(cfg)?;
        self.validate_runtime_base_url(&cfg_value)?;
        let base_url = cfg_value
            .get("base_url")
            .and_then(Value::as_str)
            .and_then(|url| url.parse::<http::Uri>().ok());

        let req = {
            let mut plug = self.plugin.lock().unwrap();
            if !plug.function_exists("account_request") {
                return Ok(None);
            }
            let out: Json<Option<SerializableHttpRequest>> = plug
                .call_get_error_code(
                    "account_request",
                    Json(ExtismAccountRequest { cfg: cfg_value }),
                )
                .map_err(|(e, code)| decode_plugin_error(e, code))?;
            out.0.map(|wire| wire.req)
        };
        if let Some(req) = &req {
            self.check_account_host(req.uri(), base_url.as_ref())?;
        }
        Ok(req)
    }

    fn parse_account(&self, resp: http::Response<Vec<u8>>) -> Result<ProviderAccount, LLMError> {
        let mut plug = self.plugin.lock().unwrap();
        let out: Json<ProviderAccount> = plug
            .call_get_error_code(
                "parse_account_response",
                Json(ExtismAccountParseRequest {
                    resp: SerializableHttpResponse { resp },
                }),
            )
            .map_err(|(e, code)| decode_plugin_error(e, code))?;
        Ok(out.0)
    }

    fn account_hosts(&self) -> Vec<String> {
        self.account_hosts.clone()
    }
}

pub struct ExtismProvider {
    plugin: Arc<Mutex<Plugin>>,
    config: Value,
    user_data: Option<extism::UserData<functions::HostState>>,
    key_resolver: Option<Arc<dyn ApiKeyResolver>>,
    /// What the plugin declared, kept for the provider's lifetime. Filled by the
    /// first read that succeeds; a failed read stores nothing.
    capabilities: OnceLock<ChatCapabilities>,
}

impl ExtismProvider {
    fn item_aware_contract_version(&self) -> Result<Option<u32>, LLMError> {
        self.call_short_blocking(
            "item_aware_chat_contract_version",
            Self::probe_item_aware_contract_version,
        )
    }

    /// Probe the advertised item-aware contract version through an
    /// already-locked plugin.
    fn probe_item_aware_contract_version(plug: &mut Plugin) -> Result<Option<u32>, LLMError> {
        if !plug.function_exists("item_aware_chat_contract_version") {
            return Ok(None);
        }
        let version: Json<u32> = plug
            .call_get_error_code("item_aware_chat_contract_version", ())
            .map_err(|(e, code)| decode_plugin_error(e, code))?;
        Ok(Some(version.0))
    }

    fn validate_item_aware_messages(
        &self,
        messages: &[ChatMessage],
    ) -> Result<Option<u32>, LLMError> {
        if !messages_require_item_aware_contract(messages) {
            return Ok(None);
        }
        Self::ensure_item_aware_contract_version(self.item_aware_contract_version()?)
    }

    fn ensure_item_aware_contract_version(version: Option<u32>) -> Result<Option<u32>, LLMError> {
        if version != Some(ITEM_AWARE_CHAT_CONTRACT_VERSION) {
            return Err(LLMError::InvalidRequest(format!(
                "Extism plugin does not support item-aware chat contract version {}; advertised version: {}",
                ITEM_AWARE_CHAT_CONTRACT_VERSION,
                version.map_or_else(|| "none".to_string(), |value| value.to_string())
            )));
        }
        Ok(version)
    }

    fn user_data_required(&self) -> Result<extism::UserData<functions::HostState>, LLMError> {
        self.user_data
            .clone()
            .ok_or_else(|| LLMError::PluginError("No UserData found for Extism provider".into()))
    }

    fn effective_config(&self) -> Result<Value, LLMError> {
        let mut cfg = self.config.clone();
        if let Some(ref resolver) = self.key_resolver
            && let Some(obj) = cfg.as_object_mut()
        {
            obj.insert(
                "api_key".to_string(),
                serde_json::Value::String(resolver.current()),
            );
        }
        Ok(cfg)
    }

    /// Asks the plugin what it supports for chat.
    ///
    /// A plugin without a `capabilities` export falls back to streaming being
    /// available when all stream-parser exports exist, and no per-request
    /// options, so options are never sent to plugins that cannot honour them.
    ///
    /// The answer cannot change once the provider is built, so the first
    /// successful read is kept. A poisoned plugin mutex or a failing export
    /// returns [`ChatCapabilities::NONE`] and stores nothing, so the next read
    /// asks the plugin again.
    fn plugin_capabilities(&self) -> ChatCapabilities {
        if let Some(caps) = self.capabilities.get() {
            return *caps;
        }
        let Ok(mut plug) = self.plugin.lock() else {
            return ChatCapabilities::NONE;
        };
        // Another reader may have filled it while this one waited for the lock.
        if let Some(caps) = self.capabilities.get() {
            return *caps;
        }
        let caps = if plug.function_exists("capabilities") {
            match plug.call::<_, Json<ChatCapabilities>>("capabilities", Json(self.config.clone()))
            {
                Ok(Json(caps)) => caps,
                Err(_) => return ChatCapabilities::NONE,
            }
        } else {
            ChatCapabilities::NONE.with_streaming(
                ["start", "parse", "finish", "close"]
                    .iter()
                    .all(|op| plug.function_exists(format!("chat_stream_parser_{op}"))),
            )
        };
        *self.capabilities.get_or_init(|| caps)
    }

    fn call_short_blocking<T, F>(&self, op: &'static str, f: F) -> Result<T, LLMError>
    where
        F: FnOnce(&mut Plugin) -> Result<T, LLMError>,
    {
        let mut plug = self
            .plugin
            .lock()
            .map_err(|_| LLMError::PluginError(format!("Extism {op} mutex poisoned")))?;
        f(&mut plug)
    }

    async fn call_blocking_with_cancel<T, F>(&self, op: &'static str, f: F) -> Result<T, LLMError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Plugin) -> Result<T, LLMError> + Send + 'static,
    {
        let plugin = self.plugin.clone();
        let user_data = self.user_data_required()?;
        let started = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));

        struct CancelGuard {
            user_data: extism::UserData<functions::HostState>,
            started: Arc<AtomicBool>,
            cancelled: Arc<AtomicBool>,
            armed: bool,
        }

        impl Drop for CancelGuard {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }

                // Always mark the call as cancelled so that if the blocking task is still waiting
                // for the plugin mutex, it can bail out once it acquires it.
                self.cancelled.store(true, Ordering::SeqCst);

                // Only send a cancellation signal to the host if this future actually acquired the
                // plugin mutex (otherwise we might cancel an unrelated in-flight call).
                if !self.started.load(Ordering::SeqCst) {
                    return;
                }

                if let Ok(state) = self.user_data.get() {
                    let mut state_guard = state.lock().unwrap();
                    state_guard.cancel_state = functions::CancelState::CancelledByConsumerDrop;
                    let _ = state_guard.cancel_watch_tx.send(true);
                }
            }
        }

        let mut guard = CancelGuard {
            user_data: user_data.clone(),
            started: started.clone(),
            cancelled: cancelled.clone(),
            armed: true,
        };

        let user_data_for_call = user_data.clone();
        let started_for_call = started.clone();
        let cancelled_for_call = cancelled.clone();

        // Capture the current tracing span so host function callbacks
        // (e.g. `host_reqwest_http`) inside `spawn_blocking` are parented
        // under `http_adapter.chat_stream` rather than
        // appearing as orphaned root spans.
        let caller_span = tracing::Span::current();

        let join = tokio::task::spawn_blocking(move || {
            let _guard = caller_span.enter();

            let mut plug = plugin.lock().unwrap();

            // Reset cancellation for this call (must happen only after acquiring the plugin mutex
            // so we don't race/cancel an unrelated in-flight call).
            if let Ok(state) = user_data_for_call.get() {
                let mut state_guard = state.lock().unwrap();
                state_guard.cancel_state = functions::CancelState::NotCancelled;
                let _ = state_guard.cancel_watch_tx.send(false);
            }

            started_for_call.store(true, Ordering::SeqCst);

            if cancelled_for_call.load(Ordering::SeqCst) {
                return Err(LLMError::Cancelled);
            }

            f(&mut plug)
        })
        .await;

        // The plugin call finished (success or error); don't emit cancellation on drop.
        guard.armed = false;

        join.map_err(|e| LLMError::PluginError(format!("Extism {op} join error: {:#}", e)))?
    }
}

/// Chat on a bare [`ExtismProvider`] is unsupported: plugins chat through the
/// prepared-chat contract, driven by [`LLMProviderFromHTTP`].
#[async_trait]
impl ChatProvider for ExtismProvider {
    async fn chat(&self, _call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        Err(LLMError::PluginError(
            "Provider plugin lacks the prepared-chat contract; rebuild the plugin".into(),
        ))
    }
}

#[async_trait]
impl EmbeddingProvider for ExtismProvider {
    #[cfg_attr(
        feature = "tracing",
        instrument(name = "extism_provider.embed", skip_all)
    )]
    async fn embed(&self, input: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
        let mut cfg = self.config.clone();

        // Refresh OAuth token if resolver is present
        if let Some(ref resolver) = self.key_resolver {
            resolver.resolve().await?;
            if let Some(obj) = cfg.as_object_mut() {
                obj.insert(
                    "api_key".to_string(),
                    serde_json::Value::String(resolver.current()),
                );
            }
        }

        let arg = ExtismEmbedRequest { cfg, inputs: input };

        self.call_blocking_with_cancel("embed", move |plug| {
            let out: Json<Vec<Vec<f32>>> = plug
                .call_get_error_code("embed", Json(arg))
                .map_err(|(e, code)| decode_plugin_error(e, code))?;
            Ok(out.0)
        })
        .await
    }
}

#[async_trait]
impl CompletionProvider for ExtismProvider {
    #[cfg_attr(
        feature = "tracing",
        instrument(name = "extism_provider.complete", skip_all)
    )]
    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LLMError> {
        let mut cfg = self.config.clone();

        // Refresh OAuth token if resolver is present
        if let Some(ref resolver) = self.key_resolver {
            resolver.resolve().await?;
            if let Some(obj) = cfg.as_object_mut() {
                obj.insert(
                    "api_key".to_string(),
                    serde_json::Value::String(resolver.current()),
                );
            }
        }

        let arg = ExtismCompleteRequest {
            cfg,
            req: req.clone(),
        };

        self.call_blocking_with_cancel("complete", move |plug| {
            let out: Json<CompletionResponse> = plug
                .call_get_error_code("complete", Json(arg))
                .map_err(|(e, code)| decode_plugin_error(e, code))?;
            Ok(out.0)
        })
        .await
    }
}

#[async_trait]
impl LLMProvider for ExtismProvider {
    async fn transcribe(&self, req: &stt::SttRequest) -> Result<stt::SttResponse, LLMError> {
        let mut cfg = self.config.clone();

        // Refresh OAuth token if resolver is present
        if let Some(ref resolver) = self.key_resolver {
            resolver.resolve().await?;
            if let Some(obj) = cfg.as_object_mut() {
                obj.insert(
                    "api_key".to_string(),
                    serde_json::Value::String(resolver.current()),
                );
            }
        }

        let audio_base64 = BASE64.encode(&req.audio);
        let filename = req.filename.clone();
        let mime_type = req.mime_type.clone();
        let model = req.model.clone();
        let language = req.language.clone();

        let out = self
            .call_blocking_with_cancel("transcribe", move |plug| {
                if !plug.function_exists("transcribe") {
                    return Err(LLMError::NotImplemented(
                        "STT not supported by this plugin".into(),
                    ));
                }

                let arg = ExtismSttRequest {
                    cfg,
                    audio_base64,
                    filename,
                    mime_type,
                    model,
                    language,
                };

                let out: Json<ExtismSttResponse> = plug
                    .call_get_error_code("transcribe", Json(arg))
                    .map_err(|(e, code)| decode_plugin_error(e, code))?;
                Ok(out.0)
            })
            .await?;

        Ok(stt::SttResponse { text: out.text })
    }

    async fn speech(&self, req: &tts::TtsRequest) -> Result<tts::TtsResponse, LLMError> {
        let mut cfg = self.config.clone();

        // Refresh OAuth token if resolver is present
        if let Some(ref resolver) = self.key_resolver {
            resolver.resolve().await?;
            if let Some(obj) = cfg.as_object_mut() {
                obj.insert(
                    "api_key".to_string(),
                    serde_json::Value::String(resolver.current()),
                );
            }
        }

        let text = req.text.clone();
        let model = req.model.clone();
        let voice_config = req
            .voice_config
            .as_ref()
            .map(ExtismVoiceConfig::from_voice_config);
        let format = req.format.clone();
        let speed = req.speed;
        let language = req.language.clone();

        let out = self
            .call_blocking_with_cancel("speech", move |plug| {
                if !plug.function_exists("speech") {
                    return Err(LLMError::NotImplemented(
                        "TTS not supported by this plugin".into(),
                    ));
                }

                let arg = ExtismTtsRequest {
                    cfg,
                    text,
                    model,
                    voice_config,
                    format,
                    speed,
                    language,
                };

                let out: Json<ExtismTtsResponse> = plug
                    .call_get_error_code("speech", Json(arg))
                    .map_err(|(e, code)| decode_plugin_error(e, code))?;
                Ok(out.0)
            })
            .await?;

        out.into_tts_response()
            .map_err(|e| LLMError::PluginError(e.to_string()))
    }

    fn set_key_resolver(&mut self, resolver: Arc<dyn ApiKeyResolver>) {
        self.key_resolver = Some(resolver);
    }

    fn key_resolver(&self) -> Option<&Arc<dyn ApiKeyResolver>> {
        self.key_resolver.as_ref()
    }
}

struct ExtismStreamParser {
    plugin: Arc<Mutex<Plugin>>,
    parser_id: i64,
    closed: bool,
}

impl ExtismStreamParser {
    fn close(&mut self) -> Result<(), LLMError> {
        if self.closed {
            return Ok(());
        }
        let mut plug = self.plugin.lock().map_err(|_| {
            LLMError::PluginError("Extism stream parser close lock poisoned".into())
        })?;
        let _: () = plug
            .call_get_error_code("chat_stream_parser_close", Json(self.parser_id))
            .map_err(|(e, code)| decode_plugin_error(e, code))?;
        self.closed = true;
        Ok(())
    }
}

impl Drop for ExtismStreamParser {
    fn drop(&mut self) {
        if let Err(e) = self.close() {
            log::warn!(
                "Failed to close Extism stream parser {}: {:#}",
                self.parser_id,
                e
            );
        }
    }
}

impl ChatStreamParser for ExtismStreamParser {
    fn parse_chunk(&mut self, chunk: &[u8]) -> Result<Vec<StreamChunk>, LLMError> {
        let mut plug = self.plugin.lock().unwrap();
        let out: Json<Vec<ExtismChatChunk>> = plug
            .call_get_error_code(
                "chat_stream_parser_parse",
                Json(ExtismChatChunkParseRequest {
                    parser_id: self.parser_id,
                    chunk: chunk.to_vec(),
                }),
            )
            .map_err(|(e, code)| decode_plugin_error(e, code))?;
        Ok(out.0.into_iter().map(|item| item.chunk).collect())
    }

    fn finish(&mut self) -> Result<Vec<StreamChunk>, LLMError> {
        let mut plug = self.plugin.lock().unwrap();
        let out: Json<Vec<ExtismChatChunk>> = plug
            .call_get_error_code("chat_stream_parser_finish", Json(self.parser_id))
            .map_err(|(e, code)| decode_plugin_error(e, code))?;
        drop(plug);
        self.close()?;
        Ok(out.0.into_iter().map(|item| item.chunk).collect())
    }
}

impl HTTPChatProvider for ExtismProvider {
    fn capabilities(&self) -> ChatCapabilities {
        self.plugin_capabilities()
    }

    fn prepare_chat_request(
        &self,
        call: &ChatCall<'_>,
        stream: bool,
    ) -> Result<crate::chat::http::PreparedChatRequest, LLMError> {
        let item_aware_contract_version = self.validate_item_aware_messages(call.messages)?;
        let cfg = self.effective_config()?;
        let chat = ExtismChatRequest {
            cfg,
            messages: call.messages.to_vec(),
            tools: call.tools.map(<[Tool]>::to_vec),
            item_aware_contract_version,
            options: call.options.non_empty(),
        };
        self.call_short_blocking("prepare_chat_request", move |plug| {
            if !plug.function_exists("prepared_chat_contract_version") {
                return Err(LLMError::PluginError(
                    "Provider plugin lacks the prepared-chat context contract; rebuild the plugin"
                        .into(),
                ));
            }
            let version: Json<u32> = plug
                .call_get_error_code("prepared_chat_contract_version", ())
                .map_err(|(e, code)| decode_plugin_error(e, code))?;
            if version.0 != PREPARED_CHAT_CONTRACT_VERSION {
                return Err(LLMError::PluginError(format!(
                    "Prepared-chat contract mismatch: expected {}, got {}; rebuild the plugin",
                    PREPARED_CHAT_CONTRACT_VERSION, version.0,
                )));
            }
            let out: Json<ExtismPreparedChatRequest> = plug
                .call_get_error_code(
                    "prepare_chat_request",
                    Json(ExtismChatPrepareRequest { chat, stream }),
                )
                .map_err(|(e, code)| decode_plugin_error(e, code))?;
            Ok(crate::chat::http::PreparedChatRequest {
                request: out.0.request.req,
                context: out.0.context,
            })
        })
    }

    fn classify_chat_error_async<'a>(
        &'a self,
        response: &'a http::Response<Vec<u8>>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = LLMError> + Send + 'a>> {
        Box::pin(async move {
            {
                let plug = match self.plugin.lock() {
                    Ok(plug) => plug,
                    Err(_) => {
                        return LLMError::PluginError(
                            "Extism classify_chat_error mutex poisoned".into(),
                        );
                    }
                };
                if !plug.function_exists("classify_chat_error") {
                    return self.classify_chat_error(response);
                }
            }

            let cfg = match self.effective_config() {
                Ok(cfg) => cfg,
                Err(error) => return error,
            };
            let response = response.clone();
            match self
                .call_blocking_with_cancel("classify_chat_error", move |plug| {
                    let error: Json<PluginError> = plug
                        .call_get_error_code(
                            "classify_chat_error",
                            Json(ExtismChatParseRequest {
                                cfg,
                                resp: SerializableHttpResponse { resp: response },
                                context: Value::Null,
                            }),
                        )
                        .map_err(|(e, code)| decode_plugin_error(e, code))?;
                    Ok(error.0)
                })
                .await
            {
                Ok(error) => decode_classified_plugin_error(error),
                Err(error) => error,
            }
        })
    }

    fn parse_chat(
        &self,
        resp: http::Response<Vec<u8>>,
        context: Value,
    ) -> Result<ChatOutput, LLMError> {
        let cfg = self.effective_config()?;
        let out = self.call_short_blocking("parse_chat_response", move |plug| {
            let out: Json<ExtismChatResponse> = plug
                .call_get_error_code(
                    "parse_chat_response",
                    Json(ExtismChatParseRequest {
                        cfg,
                        resp: SerializableHttpResponse { resp },
                        context,
                    }),
                )
                .map_err(|(e, code)| decode_plugin_error(e, code))?;
            Ok(out.0)
        })?;

        Ok(out.into_canonical_output())
    }

    fn chat_stream_parser(&self, context: Value) -> Result<Box<dyn ChatStreamParser>, LLMError> {
        let cfg = self.effective_config()?;
        let parser_id = self.call_short_blocking("chat_stream_parser_start", move |plug| {
            let out: Json<i64> = plug
                .call_get_error_code(
                    "chat_stream_parser_start",
                    Json(ExtismChatStreamParserRequest { cfg, context }),
                )
                .map_err(|(e, code)| decode_plugin_error(e, code))?;
            Ok(out.0)
        })?;

        Ok(Box::new(ExtismStreamParser {
            plugin: self.plugin.clone(),
            parser_id,
            closed: false,
        }))
    }
}

impl HTTPCompletionProvider for ExtismProvider {
    fn complete_request(
        &self,
        req: &CompletionRequest,
    ) -> Result<http::Request<Vec<u8>>, LLMError> {
        let cfg = self.effective_config()?;
        self.call_short_blocking("complete_request", move |plug| {
            let out: Json<SerializableHttpRequest> = plug
                .call_get_error_code(
                    "complete_request",
                    Json(ExtismCompleteRequest {
                        cfg,
                        req: req.clone(),
                    }),
                )
                .map_err(|(e, code)| decode_plugin_error(e, code))?;
            Ok(out.0.req)
        })
    }

    fn parse_complete(
        &self,
        resp: http::Response<Vec<u8>>,
    ) -> Result<CompletionResponse, LLMError> {
        let cfg = self.effective_config()?;
        self.call_short_blocking("parse_complete_response", move |plug| {
            let out: Json<CompletionResponse> = plug
                .call_get_error_code(
                    "parse_complete_response",
                    Json(ExtismCompleteParseRequest {
                        cfg,
                        resp: SerializableHttpResponse { resp },
                    }),
                )
                .map_err(|(e, code)| decode_plugin_error(e, code))?;
            Ok(out.0)
        })
    }
}

impl HTTPEmbeddingProvider for ExtismProvider {
    fn embed_request(&self, inputs: &[String]) -> Result<http::Request<Vec<u8>>, LLMError> {
        let cfg = self.effective_config()?;
        self.call_short_blocking("embed_request", move |plug| {
            let out: Json<SerializableHttpRequest> = plug
                .call_get_error_code(
                    "embed_request",
                    Json(ExtismEmbedRequest {
                        cfg,
                        inputs: inputs.to_vec(),
                    }),
                )
                .map_err(|(e, code)| decode_plugin_error(e, code))?;
            Ok(out.0.req)
        })
    }

    fn parse_embed(&self, resp: http::Response<Vec<u8>>) -> Result<Vec<Vec<f32>>, LLMError> {
        let cfg = self.effective_config()?;
        self.call_short_blocking("parse_embed_response", move |plug| {
            let out: Json<Vec<Vec<f32>>> = plug
                .call_get_error_code(
                    "parse_embed_response",
                    Json(ExtismEmbedParseRequest {
                        cfg,
                        resp: SerializableHttpResponse { resp },
                    }),
                )
                .map_err(|(e, code)| decode_plugin_error(e, code))?;
            Ok(out.0)
        })
    }
}

impl HTTPLLMProvider for ExtismProvider {
    fn tools(&self) -> Option<&[Tool]> {
        None
    }

    fn set_key_resolver(&mut self, resolver: Arc<dyn ApiKeyResolver>) {
        self.key_resolver = Some(resolver);
    }

    fn key_resolver(&self) -> Option<&Arc<dyn ApiKeyResolver>> {
        self.key_resolver.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Each export writes to WASI stdout, exercising Wasmtime's synchronous Tokio bridge.
    fn export(name: &str, output: &str) -> String {
        export_counting(name, output, None)
    }

    /// Like [`export`], but the export counts its calls in the module's
    /// mutable `$calls` global and traps on call number `trap_on` (1-based).
    /// A counting export does not write to WASI stdout: its tests call it from
    /// inside a Tokio runtime, where Wasmtime's blocking bridge cannot run.
    fn export_counting(name: &str, output: &str, trap_on: Option<u32>) -> String {
        let (count, stdout) = match trap_on {
            Some(n) => (
                format!(
                    r#"(global.set $calls (i32.add (global.get $calls) (i32.const 1)))
                (if (i32.eq (global.get $calls) (i32.const {n})) (then unreachable))"#
                ),
                String::new(),
            ),
            None => (
                String::new(),
                "(drop (call $fd_write (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0)))"
                    .to_string(),
            ),
        };
        let stores = output
            .bytes()
            .enumerate()
            .map(|(i, byte)| {
                format!(
                    "(call $store_u8 (i64.add (local.get $ptr) (i64.const {i})) (i32.const {byte}))"
                )
            })
            .collect::<String>();
        let len = output.len();
        format!(
            r#"(func (export "{name}") (result i32)
                (local $ptr i64)
                {count}
                {stdout}
                (local.set $ptr (call $alloc (i64.const {len})))
                {stores}
                (call $output_set (local.get $ptr) (i64.const {len}))
                (i32.const 0))"#
        )
    }

    /// Builds a plugin exporting each `(name, json_output)` pair.
    fn wat_plugin(exports: &[(&str, &str)]) -> Plugin {
        let funcs = exports
            .iter()
            .map(|(name, output)| export(name, output))
            .collect::<String>();
        wat_plugin_from(funcs)
    }

    /// A plugin whose `capabilities` export returns `output` and traps on call
    /// number `trap_on`.
    fn capabilities_plugin_trapping_on(output: &str, trap_on: u32) -> Plugin {
        wat_plugin_from(export_counting("capabilities", output, Some(trap_on)))
    }

    fn wat_plugin_from(funcs: String) -> Plugin {
        let wasm = format!(
            r#"(module
                (import "wasi_snapshot_preview1" "fd_write"
                    (func $fd_write (param i32 i32 i32 i32) (result i32)))
                (import "extism:host/env" "alloc" (func $alloc (param i64) (result i64)))
                (import "extism:host/env" "store_u8" (func $store_u8 (param i64 i32)))
                (import "extism:host/env" "output_set" (func $output_set (param i64 i64)))
                (memory (export "memory") 1)
                (global $calls (mut i32) (i32.const 0))
                {funcs})"#
        );
        PluginBuilder::new(Manifest::new([Wasm::data(wasm.into_bytes())]))
            .with_wasi(true)
            .build()
            .expect("test plugin should build")
    }

    fn provider_over(plugin: Plugin) -> ExtismProvider {
        ExtismProvider {
            plugin: Arc::new(Mutex::new(plugin)),
            config: serde_json::json!({}),
            user_data: None,
            key_resolver: None,
            capabilities: OnceLock::new(),
        }
    }

    #[test]
    fn plugin_without_prepared_chat_contract_asks_for_a_rebuild() {
        let provider = provider_over(wat_plugin(&[("prepare_chat_request", "{}")]));

        let error = provider
            .prepare_chat_request(&ChatCall::new(&[]), false)
            .err()
            .expect("plugin without the contract export must be rejected");

        assert!(error.to_string().contains("rebuild the plugin"), "{error}");
    }

    #[test]
    fn plugin_built_against_the_previous_contract_asks_for_a_rebuild() {
        let previous = (PREPARED_CHAT_CONTRACT_VERSION - 1).to_string();
        let provider = provider_over(wat_plugin(&[
            ("prepared_chat_contract_version", &previous),
            ("prepare_chat_request", "{}"),
        ]));

        let error = provider
            .prepare_chat_request(&ChatCall::new(&[]), false)
            .err()
            .expect("old contract must be rejected");

        let message = error.to_string();
        assert!(message.contains("rebuild the plugin"), "{message}");
        assert!(
            message.contains(&format!("expected {PREPARED_CHAT_CONTRACT_VERSION}")),
            "{message}"
        );
    }

    /// chat-output-roundtrip / Older remote or plugin peer
    #[test]
    fn older_remote_or_plugin_peer() {
        use crate::chat::{ChatMessage, ChatOutput, ChatOutputItem, ChatReasoningItem};

        // A plugin that does not export the item-aware contract version.
        let provider = provider_over(wat_plugin(&[]));
        let item_aware = [ChatMessage::from_assistant_output(ChatOutput {
            items: vec![ChatOutputItem::Reasoning(ChatReasoningItem {
                encrypted_content: Some("opaque continuation".into()),
                id: Some("reasoning_1".into()),
                summary: vec![],
                content: vec![],
                signature: None,
                status: None,
                extensions: Default::default(),
            })],
            ..Default::default()
        })];

        let error = provider
            .validate_item_aware_messages(&item_aware)
            .expect_err("an item-aware operation needs the contract");
        let message = error.to_string();
        assert!(
            message.contains("does not support item-aware chat contract version"),
            "{message}"
        );
        assert!(message.contains("advertised version: none"), "{message}");

        // Legacy operations remain available on the same plugin.
        let legacy = [ChatMessage::user().text("hi").build()];
        assert_eq!(
            provider
                .validate_item_aware_messages(&legacy)
                .expect("legacy messages need no contract"),
            None
        );
    }

    #[test]
    fn capabilities_come_from_the_plugin_export() {
        let caps = r#"{"streaming":true,"options":{"max_tokens":true,"reasoning_effort":false}}"#;
        let provider = provider_over(wat_plugin(&[("capabilities", caps)]));

        let caps = HTTPChatProvider::capabilities(&provider);

        assert!(caps.streaming);
        assert!(caps.options.max_tokens && !caps.options.reasoning_effort);
    }

    #[test]
    fn plugin_capabilities_without_prompt_cache_declare_no_breakpoints() {
        // Built before the declaration existed: the export omits the field.
        let caps = r#"{"streaming":true,"options":{"max_tokens":true,"reasoning_effort":false}}"#;
        let provider = provider_over(wat_plugin(&[("capabilities", caps)]));

        let caps = HTTPChatProvider::capabilities(&provider);

        assert!(caps.streaming);
        assert_eq!(
            caps.prompt_cache,
            crate::chat::PromptCacheCapabilities::NONE
        );
    }

    #[test]
    fn plugin_capabilities_carry_the_prompt_cache_declaration() {
        let caps = r#"{"prompt_cache":{"explicit_breakpoints":true,"max_ttl_secs":3600}}"#;
        let provider = provider_over(wat_plugin(&[("capabilities", caps)]));

        let caps = HTTPChatProvider::capabilities(&provider);

        assert!(caps.prompt_cache.explicit_breakpoints);
        assert_eq!(caps.prompt_cache.max_ttl_secs, Some(3600));
    }

    #[test]
    fn plugin_capabilities_carry_the_context_window() {
        let provider = provider_over(wat_plugin(&[("capabilities", r#"{"streaming":true}"#)]));
        assert_eq!(
            HTTPChatProvider::capabilities(&provider).context_window,
            None
        );

        let caps = r#"{"streaming":true,"context_window":8192}"#;
        let provider = provider_over(wat_plugin(&[("capabilities", caps)]));
        assert_eq!(
            HTTPChatProvider::capabilities(&provider).context_window,
            std::num::NonZeroU64::new(8192)
        );
    }

    #[test]
    fn plugin_capabilities_reporting_zero_window_report_none() {
        let caps = r#"{"streaming":true,"context_window":0}"#;
        let provider = provider_over(wat_plugin(&[("capabilities", caps)]));

        let caps = HTTPChatProvider::capabilities(&provider);

        assert_eq!(caps.context_window, None);
        assert!(caps.streaming);
    }

    #[test]
    fn capabilities_without_a_window_serialize_without_the_field() {
        let json = serde_json::to_value(ChatCapabilities::NONE.with_streaming(true)).unwrap();
        assert!(json.get("context_window").is_none());

        let with =
            ChatCapabilities::NONE.with_context_window(std::num::NonZeroU64::new(4096).unwrap());
        let json = serde_json::to_value(with).unwrap();
        assert_eq!(json["context_window"], 4096);
    }

    #[test]
    fn plugin_without_a_capability_declaration() {
        // No `capabilities` export and no stream parser: nothing is declared.
        let provider = provider_over(wat_plugin(&[]));
        assert_eq!(
            HTTPChatProvider::capabilities(&provider),
            ChatCapabilities::NONE
        );

        // The four stream parser exports declare streaming, and nothing else.
        let provider = provider_over(wat_plugin(&[
            ("chat_stream_parser_start", "{}"),
            ("chat_stream_parser_parse", "{}"),
            ("chat_stream_parser_finish", "{}"),
            ("chat_stream_parser_close", "{}"),
        ]));
        assert_eq!(
            HTTPChatProvider::capabilities(&provider),
            ChatCapabilities::NONE.with_streaming(true)
        );
    }

    const DECLARED: &str =
        r#"{"streaming":true,"options":{"max_tokens":true,"reasoning_effort":false}}"#;

    fn declared_capabilities() -> ChatCapabilities {
        serde_json::from_str(DECLARED).expect("declared capabilities parse")
    }

    #[tokio::test]
    async fn several_requests_through_one_plugin_provider() {
        // The export traps on its second call: a provider that asks the plugin
        // again for every read sees the trap and reports no capabilities.
        let provider = provider_over(capabilities_plugin_trapping_on(DECLARED, 2));
        let adapter = LLMProviderFromHTTP::new(Box::new(provider));
        let messages = [ChatMessage::user().text("hi").build()];

        for _ in 0..3 {
            // The request itself fails (the plugin has no chat contract); what
            // matters is how often the request path asks for capabilities.
            let _ = adapter.chat(&ChatCall::new(&messages)).await;
            assert_eq!(
                ChatProvider::capabilities(&adapter),
                declared_capabilities()
            );
        }
    }

    #[test]
    fn failed_capability_read_is_not_kept() {
        let provider = provider_over(capabilities_plugin_trapping_on(DECLARED, 1));

        assert_eq!(
            HTTPChatProvider::capabilities(&provider),
            ChatCapabilities::NONE
        );
        assert_eq!(
            HTTPChatProvider::capabilities(&provider),
            declared_capabilities()
        );
    }

    fn model_listing_factory(static_models: Option<&str>, request_json: &str) -> ExtismFactory {
        let mut exports = vec![
            ("prepare_chat_request", "{}"),
            ("parse_chat_response", "{}"),
            ("list_models_request", request_json),
            ("parse_list_models_response", r#"["parsed-model"]"#),
        ];
        // A missing static export is distinct from one returning `null`.
        if let Some(models) = static_models {
            exports.push(("list_models_static", models));
        }
        let plugin = wat_plugin(&exports);
        ExtismFactory {
            plugin: Arc::new(Mutex::new(plugin)),
            name: "test".to_string(),
            user_data: None,
            allowed_hosts: vec!["127.0.0.1".to_string()],
            account_hosts: Vec::new(),
        }
    }

    async fn check_http_model_listing_wasi() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let static_factory = model_listing_factory(Some(r#"["static-model"]"#), "invalid");
        let models = LLMProviderFactory::list_models(&static_factory, "{}")
            .await
            .expect("static listing should not construct an HTTP request");
        assert_eq!(models, ["static-model"]);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buffer = [0; 4096];
                let mut received = 0;
                while !buffer[..received]
                    .windows(4)
                    .any(|bytes| bytes == b"\r\n\r\n")
                {
                    assert!(
                        received < buffer.len(),
                        "request headers exceed buffer size"
                    );
                    let read = socket.read(&mut buffer[received..]).await.unwrap();
                    assert!(
                        read > 0,
                        "connection closed before request headers completed"
                    );
                    received += read;
                }
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                    )
                    .await
                    .unwrap();
            }
        });
        let request = SerializableHttpRequest {
            req: http::Request::builder()
                .uri(format!("http://{addr}/models"))
                .body(Vec::new())
                .unwrap(),
        };
        // Cover both a missing static export and a static export returning None.
        for static_models in [None, Some("null")] {
            let factory =
                model_listing_factory(static_models, &serde_json::to_string(&request).unwrap());
            let models = LLMProviderFactory::list_models(&factory, "{}")
                .await
                .expect("HTTP listing should prepare and parse off the async thread");
            assert_eq!(models, ["parsed-model"]);
        }
        server.await.unwrap();

        let invalid_factory = model_listing_factory(Some("null"), "invalid");
        assert!(
            LLMProviderFactory::list_models(&invalid_factory, "{}")
                .await
                .is_err()
        );
        assert!(matches!(
            LLMProviderFactory::list_models(&invalid_factory, "{").await,
            Err(LLMError::JsonError(_))
        ));
    }

    #[tokio::test]
    async fn http_model_listing_wasi_current_thread() {
        check_http_model_listing_wasi().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn http_model_listing_wasi_multi_thread() {
        check_http_model_listing_wasi().await;
    }

    #[tokio::test]
    async fn wasm_endpoint_authentication_guidance() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut matches = 0;
        for (factory_name, status, guidance) in [
            ("custom", "401 Unauthorized", true),
            ("custom", "403 Forbidden", true),
            ("other", "401 Unauthorized", false),
        ] {
            for path in ["models", "embeddings"] {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = listener.local_addr().unwrap();
                let url = format!("http://{addr}/v1/{path}");
                let method = if path == "models" { "GET" } else { "POST" };
                let request = serde_json::to_string(&SerializableHttpRequest {
                    req: http::Request::builder()
                        .method(method)
                        .uri(&url)
                        .body(Vec::new())
                        .unwrap(),
                })
                .unwrap();
                let server = tokio::spawn(async move {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut received = Vec::new();
                    while !received.ends_with(b"\r\n\r\n") {
                        received.push(socket.read_u8().await.unwrap());
                        assert!(received.len() < 4096);
                    }
                    let headers = String::from_utf8_lossy(&received).to_ascii_lowercase();
                    let destination = headers.starts_with(&format!(
                        "{} /v1/{path} http/1.1\r\n",
                        method.to_ascii_lowercase()
                    ));
                    let authorized = headers.contains("\r\nauthorization:");
                    socket.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
                    (destination, authorized)
                });
                let key_name = if guidance { "OPENAI_API_KEY" } else { "" };
                let factory = ExtismFactory {
                    plugin: Arc::new(Mutex::new(wat_plugin(&[
                        ("prepare_chat_request", "{}"),
                        ("parse_chat_response", "{}"),
                        ("list_models_request", &request),
                        ("parse_list_models_response", "[]"),
                        ("from_config", "{}"),
                        ("embed_request", &request),
                        ("api_key_name", key_name),
                    ]))),
                    name: factory_name.into(),
                    user_data: None,
                    allowed_hosts: vec!["127.0.0.1".into()],
                    account_hosts: Vec::new(),
                };
                let result = if path == "models" {
                    LLMProviderFactory::list_models(&factory, "{}")
                        .await
                        .map(|_| ())
                } else {
                    LLMProviderFactory::from_config(&factory, "{}")
                        .unwrap()
                        .embed(vec!["text".into()])
                        .await
                        .map(|_| ())
                };
                let (destination, authorized) =
                    tokio::time::timeout(std::time::Duration::from_secs(5), server)
                        .await
                        .unwrap()
                        .unwrap();
                let auth_error = matches!(&result, Err(LLMError::AuthError(_)));
                let actionable = matches!(result, Err(LLMError::AuthError(message)) if message.contains("`api_key`") && message.contains("Remove `auth_type = \"none\"`"));
                println!(
                    "wasm-{factory_name}-{path}-{status}: destination={destination} authorized={authorized} auth_error={auth_error} guidance={actionable}"
                );
                matches +=
                    usize::from(destination && !authorized && auth_error && actionable == guidance);
            }
        }
        assert_eq!(matches, 6);
    }

    #[test]
    fn malformed_config_is_json_error() {
        let error = parse_config_json("{").expect_err("config should be rejected");

        assert!(!error.is_retryable());
        assert!(matches!(error, LLMError::JsonError(_)));
    }

    #[test]
    fn build_allowed_hosts_prefers_configured_base_url_over_plugin_default() {
        let config = Some(HashMap::from([(
            "base_url".to_string(),
            toml::Value::String("https://token-plan-sgp.xiaomimimo.com/v1".to_string()),
        )]));

        let allowed_hosts =
            build_allowed_hosts(&config, Some("https://api.openai.com/v1")).expect("allowed hosts");

        assert_eq!(
            allowed_hosts,
            vec!["token-plan-sgp.xiaomimimo.com".to_string()]
        );
    }

    #[test]
    fn build_allowed_hosts_uses_plugin_default_without_configured_base_url() {
        let allowed_hosts =
            build_allowed_hosts(&None, Some("https://api.openai.com/v1")).expect("allowed hosts");

        assert_eq!(allowed_hosts, vec!["api.openai.com".to_string()]);
    }

    #[test]
    fn build_allowed_hosts_merges_explicit_hosts_with_configured_base_url() {
        let config = Some(HashMap::from([
            (
                "allowed_hosts".to_string(),
                toml::Value::Array(vec![toml::Value::String("foo.example.com".to_string())]),
            ),
            (
                "base_url".to_string(),
                toml::Value::String("https://token-plan-sgp.xiaomimimo.com/v1".to_string()),
            ),
        ]));

        let allowed_hosts =
            build_allowed_hosts(&config, Some("https://api.openai.com/v1")).expect("allowed hosts");

        assert_eq!(
            allowed_hosts,
            vec![
                "foo.example.com".to_string(),
                "token-plan-sgp.xiaomimimo.com".to_string()
            ]
        );
    }

    #[test]
    fn runtime_base_url_validation_rejects_hosts_outside_allowlist() {
        let err = validate_runtime_base_url(
            "openai",
            &["api.openai.com".to_string()],
            &serde_json::json!({
                "base_url": "https://example.invalid/v1"
            }),
        )
        .expect_err("host should be rejected");

        assert!(
            matches!(err, LLMError::InvalidRequest(message) if message.contains("allowed_hosts"))
        );
    }

    #[test]
    fn decode_classified_plugin_error_preserves_structured_context() {
        let error = crate::error::ProviderFailure::new(
            crate::error::ProviderErrorKind::ServerOverloaded,
            "plugin busy",
        )
        .with_code(Some("server_is_overloaded".into()))
        .with_request_id(Some("req-plugin".into()))
        .with_retry_after_secs(Some(2))
        .into();

        let decoded = decode_classified_plugin_error(PluginError::from_llm_error(&error));

        match decoded {
            LLMError::ProviderResponseError(failure) => {
                assert_eq!(failure.message(), "plugin busy");
                assert_eq!(
                    failure.kind(),
                    crate::error::ProviderErrorKind::ServerOverloaded
                );
                assert_eq!(failure.code(), Some("server_is_overloaded"));
                assert_eq!(failure.request_id(), Some("req-plugin"));
                assert_eq!(failure.retry_after_secs(), Some(2));
            }
            other => panic!("expected ProviderResponseError, got {other}"),
        }
    }

    mod account {
        use super::*;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        const SNAPSHOT: &str =
            r#"{"limits":[{"id":"weekly","used_percent":42.0,"reached":false}]}"#;

        fn account_factory(
            account_exports: &[(&str, &str)],
            allowed_hosts: &[&str],
            account_hosts: &[&str],
        ) -> ExtismFactory {
            let mut exports = vec![
                ("prepare_chat_request", "{}"),
                ("parse_chat_response", "{}"),
                ("list_models_request", "{}"),
                ("parse_list_models_response", r#"["parsed-model"]"#),
                ("list_models_static", r#"["static-model"]"#),
            ];
            exports.extend_from_slice(account_exports);
            ExtismFactory {
                plugin: Arc::new(Mutex::new(wat_plugin(&exports))),
                name: "test".to_string(),
                user_data: None,
                allowed_hosts: allowed_hosts.iter().map(|h| h.to_string()).collect(),
                account_hosts: account_hosts.iter().map(|h| h.to_string()).collect(),
            }
        }

        /// Serves one canned snapshot per request until dropped; returns the
        /// request as plugin-export JSON and the number of requests received.
        async fn snapshot_server() -> (String, Arc<AtomicUsize>) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let hits = Arc::new(AtomicUsize::new(0));
            let served = Arc::clone(&hits);
            tokio::spawn(async move {
                while let Ok((mut socket, _)) = listener.accept().await {
                    let mut request = [0; 4096];
                    let _ = socket.read(&mut request).await;
                    served.fetch_add(1, Ordering::SeqCst);
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                        )
                        .await;
                }
            });
            let request = SerializableHttpRequest {
                req: http::Request::builder()
                    .uri(format!("http://{addr}/usage"))
                    .body(Vec::new())
                    .unwrap(),
            };
            (serde_json::to_string(&request).unwrap(), hits)
        }

        #[tokio::test]
        async fn older_plugin_without_the_exports_still_works() {
            let factory = account_factory(&[], &["127.0.0.1"], &[]);

            let report = LLMProviderFactory::account(&factory, "{}")
                .await
                .expect("account");
            let models = LLMProviderFactory::list_models(&factory, "{}")
                .await
                .expect("model listing is unaffected");

            assert_eq!(report, AccountReport::Unsupported);
            assert_eq!(models, ["static-model"]);
        }

        #[tokio::test]
        async fn plugin_decline_crosses_the_boundary_as_unsupported() {
            let factory = account_factory(
                &[
                    ("account_request", "null"),
                    ("parse_account_response", SNAPSHOT),
                ],
                &["127.0.0.1"],
                &[],
            );

            let report = LLMProviderFactory::account(&factory, "{}")
                .await
                .expect("account");

            assert_eq!(report, AccountReport::Unsupported);
        }

        #[tokio::test]
        async fn account_request_to_a_host_outside_the_allow_list_is_refused() {
            let (request, hits) = snapshot_server().await;
            let factory = account_factory(
                &[
                    ("account_request", &request),
                    ("parse_account_response", SNAPSHOT),
                ],
                &["api.example.com"],
                &[],
            );

            let error = LLMProviderFactory::account(&factory, "{}")
                .await
                .expect_err("an undeclared host must be refused");

            let LLMError::InvalidRequest(message) = &error else {
                panic!("expected InvalidRequest, got {error:?}");
            };
            assert!(message.contains("'127.0.0.1'"), "{message}");
            assert!(message.contains("allowed_hosts"), "{message}");
            assert_eq!(hits.load(Ordering::SeqCst), 0);
        }

        #[tokio::test]
        async fn configured_allowed_host_lets_the_account_request_through() {
            let (request, hits) = snapshot_server().await;
            let factory = account_factory(
                &[
                    ("account_request", &request),
                    ("parse_account_response", SNAPSHOT),
                ],
                &["api.example.com", "127.0.0.1"],
                &[],
            );

            let error = LLMProviderFactory::account(&factory, "{}")
                .await
                .unwrap_err();
            assert!(matches!(error, LLMError::InvalidRequest(_)));
            assert_eq!(hits.load(Ordering::SeqCst), 0);

            let gateway: SerializableHttpRequest = serde_json::from_str(&request).unwrap();
            let config = serde_json::json!({"base_url": gateway.req.uri().to_string()});
            let report = LLMProviderFactory::account(&factory, &config.to_string())
                .await
                .expect("account from the configured HTTP gateway");

            let AccountReport::Account(account) = report else {
                panic!("expected a snapshot, got {report:?}");
            };
            assert_eq!(account.limits[0].id, "weekly");
            assert_eq!(hits.load(Ordering::SeqCst), 1);
        }

        #[test]
        fn declared_account_hosts_use_https_unless_the_http_origin_is_configured() {
            let factory = account_factory(&[], &["api.x.ai"], &["Usage.Example.com"]);
            let https = "https://usage.example.com/usage".parse().unwrap();
            let http = "http://usage.example.com/usage".parse().unwrap();
            assert!(factory.check_account_host(&https, None).is_ok());
            assert!(factory.check_account_host(&http, None).is_err());
            assert!(factory.check_account_host(&http, Some(&https)).is_err());
            assert!(factory.check_account_host(&http, Some(&http)).is_ok());
            let other_port = "http://usage.example.com:8080/usage".parse().unwrap();
            assert!(
                factory
                    .check_account_host(&other_port, Some(&http))
                    .is_err()
            );
            let unrestricted = account_factory(&[], &[], &[]);
            assert!(
                unrestricted
                    .check_account_host(&"/usage".parse().unwrap(), None)
                    .is_err()
            );
        }

        #[test]
        fn declared_account_host_stays_out_of_the_plugins_own_reach() {
            let plugin = Mutex::new(wat_plugin(&[(
                "account_hosts",
                r#"["cli-chat-proxy.grok.com",""]"#,
            )]));

            let account_hosts = read_account_hosts(&plugin);
            let allowed_hosts =
                build_allowed_hosts(&None, Some("https://api.x.ai/v1/")).expect("allowed hosts");

            assert_eq!(account_hosts, ["cli-chat-proxy.grok.com"]);
            assert_eq!(allowed_hosts, ["api.x.ai"]);
        }

        #[test]
        fn plugin_without_account_hosts_declares_none() {
            let plugin = Mutex::new(wat_plugin(&[("name", "test")]));

            assert!(read_account_hosts(&plugin).is_empty());
        }
    }
}
