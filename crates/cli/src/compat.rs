use std::io::{self, IsTerminal, Write};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail};
use futures::StreamExt;
use querymt::LLMProvider;
use querymt::chat::{
    ChatCall, ChatMessage, ChatMessagePartDelta, ChatOutput, ChatOutputStatus, ChatProvider,
    ChatStream, ChatStreamAccumulator, FunctionTool, GenerationOptions, StreamChunk,
    StructuredStreamEvent, Tool, ToolResult, chunk_is_terminal,
};
use querymt::dynamic::PluginRegistryDynamicExt;
use querymt::error::{LLMError, ProviderErrorKind, TransportErrorKind};
use querymt::outbound::call_outbound_raw;
use querymt::plugin::LLMProviderFactory;
use querymt::plugin::host::{PluginConfig, PluginRegistry};
use querymt::provider_config::{ConfigOverrideMode, ProviderConfigBuilder};
use serde_json::{Value, json};
use tokio::time::timeout;
use url::Url;

use crate::cli_args::CliArgs;
use crate::provider::{get_api_key, get_provider_info, split_provider};

const CHECK_TIMEOUT: Duration = Duration::from_secs(15);
const SETUP_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_TOKENS: u32 = 256;
const CUSTOM_KEY: &str = "QMT_COMPAT_API_KEY";
const TOOL: &str = "qmt_compat_token";

#[derive(clap::Args, Debug)]
pub(crate) struct Options {
    /// Provider (optionally provider:model; defaults to OpenAI with --base-url)
    #[arg(short = 'p', long)]
    provider: Option<String>,
    /// Model to probe
    #[arg(long)]
    model: Option<String>,
    /// OpenAI-compatible base URL; requires a dedicated QMT_COMPAT_API_KEY
    #[arg(long)]
    base_url: Option<String>,
}

struct Selection {
    provider: String,
    model: Option<String>,
    custom: Option<(Url, String)>,
}

impl Selection {
    async fn resolve(args: &CliArgs, opts: &Options) -> Result<Self> {
        // Extism can expose guest output or memory independently of the CLI logger.
        for var in [
            "EXTISM_ENABLE_WASI_OUTPUT",
            "EXTISM_COREDUMP",
            "EXTISM_MEMDUMP",
        ] {
            if std::env::var_os(var).is_some() {
                bail!("Unset {var} before running compat");
            }
        }
        if args.api_key.is_some() || !args.options.is_empty() || args.recipe.is_some() {
            bail!("compat does not accept credential arguments, provider overrides or recipes");
        }
        if (opts.provider.is_some() && args.backend.is_some())
            || (opts.model.is_some() && args.model.is_some())
            || (opts.base_url.is_some() && args.base_url.is_some())
        {
            bail!("Specify each compat option only once");
        }
        let explicit = opts.provider.as_deref().or(args.backend.as_deref());
        let base = opts.base_url.as_deref().or(args.base_url.as_deref());
        let (provider, bundled_model) = match (explicit, base) {
            (Some(p), _) => split_provider(p),
            (None, Some(_)) => ("openai".into(), None),
            (None, None) => get_provider_info(args)
                .await
                .ok_or_else(|| anyhow!("Specify a provider with -p"))?,
        };
        let model = opts
            .model
            .clone()
            .or_else(|| args.model.clone())
            .or(bundled_model);
        if !valid_id(&provider, 40, b"_-") {
            bail!("Invalid provider name");
        }
        if model
            .as_ref()
            .is_some_and(|model| !valid_id(model, 160, b"-_.:/@+"))
        {
            bail!("Invalid model identifier");
        }
        let custom = if let Some(base) = base {
            if provider != "openai" {
                bail!("--base-url uses the OpenAI plugin; omit -p or use -p openai");
            }
            let url = endpoint(base)?;
            let key = std::env::var(CUSTOM_KEY)
                .ok()
                .filter(|key| valid_key(key))
                .ok_or_else(|| anyhow!("Set {CUSTOM_KEY} to the dedicated key for this address"))?;
            if model.is_none() {
                bail!("Specify a model with --model for this address");
            }
            Some((url, key))
        } else {
            None
        };
        Ok(Self {
            provider,
            model,
            custom,
        })
    }
}

fn valid_id(id: &str, max: usize, extra: &[u8]) -> bool {
    !id.is_empty()
        && id.len() <= max
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || extra.contains(&b))
}

fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.bytes().all(|b| b.is_ascii_graphic())
}

fn endpoint(input: &str) -> Result<Url> {
    let invalid =
        || anyhow!("Use HTTPS (HTTP only for loopback), without credentials, query or fragment");
    if input.bytes().any(|b| !b.is_ascii_graphic())
        || input.contains(['\\', '%', '@'])
        || !input.contains("://")
        || input.split('/').any(|p| matches!(p, "." | ".."))
    {
        return Err(invalid());
    }
    let mut url = Url::parse(input).map_err(|_| invalid())?;
    let loopback = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    if !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
        || url.query().is_some()
        || url.fragment().is_some()
        || url
            .path()
            .split('/')
            .any(|p| !p.is_empty() && !valid_id(p, 128, b"-_.~"))
    {
        return Err(invalid());
    }
    if !url.path().ends_with('/') {
        url.set_path(&format!("{}/", url.path()));
    }
    Ok(url)
}

struct Probe {
    factory: std::sync::Arc<dyn LLMProviderFactory>,
    config: String,
    model: String,
    name: String,
    address: OnceLock<String>,
    key: Option<String>,
    compatible: bool,
}

impl Probe {
    async fn load(args: &CliArgs, selection: Selection) -> Result<Self> {
        eprintln!("Setup may download the models.dev model list.");
        let _ = querymt::providers::update_providers_if_stale().await;
        querymt::providers::providers_registry()
            .map_err(|_| anyhow!("Setup could not read or download the models.dev model list"))?;

        let path = if let Some(path) = args
            .provider_config
            .as_ref()
            .map(std::path::PathBuf::from)
            .or_else(|| PluginConfig::default_path().ok())
        {
            path
        } else {
            eprintln!("Fetching the official QueryMT provider catalog.");
            querymt_utils::providers::get_providers_config(None)
                .await
                .map_err(|_| anyhow!("Setup could not fetch the QueryMT provider catalog"))?
        };
        let mut entries = PluginConfig::from_path(path)
            .map_err(|_| anyhow!("Setup could not read the provider catalog"))?
            .providers
            .into_iter()
            .filter(|entry| entry.name == selection.provider);
        let mut entry = entries
            .next()
            .ok_or_else(|| anyhow!("Provider not in the catalog"))?;
        let image = format!("oci://ghcr.io/querymt/{}", selection.provider);
        if entries.next().is_some() || !official_reference(&entry.path, &image) {
            bail!("Setup requires one matching official QueryMT plugin");
        }
        let settings = entry.config.take().unwrap_or_default();
        let model = selection
            .model
            .or_else(|| settings.get("model")?.as_str().map(str::to_owned))
            .filter(|model| valid_id(model, 160, b"-_.:/@+"))
            .ok_or_else(|| anyhow!("Specify a valid model with --model"))?;
        let custom = selection.custom;
        let mut config = json!({"model": model, "max_tokens": MAX_TOKENS});
        let base = match &custom {
            Some((url, _)) => Some(url.as_str()),
            None => settings
                .get("base_url")
                .map(|value| {
                    value
                        .as_str()
                        .ok_or_else(|| anyhow!("Invalid configured provider address"))
                })
                .transpose()?,
        };
        let address = base
            .map(|base| {
                let url =
                    Url::parse(base).map_err(|_| anyhow!("Invalid configured provider address"))?;
                if !matches!(url.scheme(), "http" | "https")
                    || !url.has_host()
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || url.query().is_some()
                    || url.fragment().is_some()
                {
                    bail!("Invalid configured provider address");
                }
                Ok(url.origin().ascii_serialization())
            })
            .transpose()?;
        if let Some(base) = base {
            entry.config = Some([("base_url".into(), toml::Value::String(base.into()))].into());
            config["base_url"] = json!(base);
        }
        if custom.is_some() {
            config["auth_type"] = json!("api_key");
        }
        let name = selection.provider;
        eprintln!("Using the signed {name} plugin (download if needed).");
        let registry = PluginRegistry::from_config(PluginConfig {
            providers: vec![entry],
            oci: None,
        })
        .map_err(|_| anyhow!("Setup could not open the plugin cache"))?
        .with_dynamic_loaders();
        let factory = registry.get(&name).await.ok_or_else(|| {
            anyhow!("Setup could not download, verify or load the official plugin")
        })?;
        if factory.as_http().is_none() {
            bail!("Compatibility checks require an HTTP provider plugin");
        }
        let compatible = custom.is_some();
        let key = if let Some((_, key)) = &custom {
            Some(key.clone())
        } else if let Some(value) = settings.get("api_key") {
            Some(value.as_str().filter(|key| valid_key(key)).ok_or_else(|| {
                anyhow!("No valid provider credential found; set the provider API key or sign in again")
            })?.to_owned())
        } else if base.is_none() {
            let builder = registry.builder(name.clone());
            get_api_key(&name, args, &registry, &builder)
                .await
                .map_err(|_| anyhow!("Could not resolve provider credentials"))?
        } else {
            None
        };
        if key.as_deref().is_some_and(|key| !valid_key(key)) {
            bail!("No valid provider credential found; set the provider API key or sign in again");
        }
        if let Some(key) = &key {
            config["api_key"] = json!(key);
        }
        let mut builder = ProviderConfigBuilder::empty();
        builder.merge_value(&config, ConfigOverrideMode::Overwrite);
        let config = builder
            .prune_for_factory(factory.as_ref())
            .map_err(|_| anyhow!("Could not resolve provider settings"))?;
        if base.is_some() && config.pruned_config.get("base_url").is_none() {
            bail!("The official {name} plugin did not accept the custom address");
        }
        let origin = OnceLock::new();
        if let Some(address) = address {
            let _ = origin.set(address);
        }
        Ok(Self {
            factory,
            config: config.pruned_config_str,
            model,
            name,
            address: origin,
            key,
            compatible,
        })
    }

    async fn models(&self) -> Result<Outcome, LLMError> {
        let config = self.config.clone();
        let request = self
            .blocking(move |factory| {
                let http = factory.as_http().ok_or_else(no_http)?;
                Ok(match http.list_models_static(&config) {
                    Some(models) => Err(models?),
                    None => Ok(http.list_models_request(&config)?),
                })
            })
            .await?;
        let request = match request {
            Ok(request) => request,
            Err(catalog) => {
                let found = catalog.iter().any(|id| id == &self.model);
                return Ok(Outcome::Unknown(if found {
                    "from our own catalog"
                } else {
                    "not in our catalog"
                }));
            }
        };
        if let Ok(url) = Url::parse(&request.uri().to_string()) {
            let _ = self.address.set(url.origin().ascii_serialization());
        }
        let response = call_outbound_raw(request).await?;
        match response.status().as_u16() {
            405 | 501 => return Ok(Outcome::No("no list operation")),
            404 => return Ok(Outcome::Unknown("list not found")),
            401 | 403 => return Ok(Outcome::Unknown("auth rejected")),
            _ => {}
        }
        let model = self.model.clone();
        self.blocking(move |factory| {
            let count = remote_model_count(response.body(), &model);
            let models = factory
                .as_http()
                .ok_or_else(no_http)?
                .parse_list_models(response)?;
            Ok(match count {
                Some(n) if models.contains(&model) => {
                    let noun = if n == 1 { "model" } else { "models" };
                    Outcome::Yes(format!("{n} provider {noun}"))
                }
                _ => Outcome::Unknown("not in remote list"),
            })
        })
        .await
    }

    async fn blocking<T: Send + 'static>(
        &self,
        call: impl FnOnce(&dyn LLMProviderFactory) -> Result<T, LLMError> + Send + 'static,
    ) -> Result<T, LLMError> {
        let factory = self.factory.clone();
        tokio::task::spawn_blocking(move || call(factory.as_ref()))
            .await
            .map_err(|_| plugin_failure())?
    }

    async fn chat_provider(&self) -> Result<Box<dyn LLMProvider>, LLMError> {
        let config = self.config.clone();
        self.blocking(move |factory| factory.from_config(&config))
            .await
    }

    async fn turn(
        &self,
        provider: &dyn LLMProvider,
        call: &ChatCall<'_>,
    ) -> Result<ChatOutput, LLMError> {
        // The compatible Chat Completions probe must work on JSON-only servers.
        // Named providers use their normal declared transport (including SSE-only APIs).
        if self.compatible || !provider.capabilities().streaming {
            provider.chat(call).await
        } else {
            stream_turn(provider, call).await.map(|(output, _)| output)
        }
    }
}

// Some plugins supplement their parsed lists with local model names. Only the
// provider's response can establish remote discovery and the count shown here.
fn remote_model_count(body: &[u8], model: &str) -> Option<usize> {
    let body: Value = serde_json::from_slice(body).ok()?;
    let list = body
        .get("data")
        .or_else(|| body.get("models"))?
        .as_array()?;
    let ids = list.iter().filter_map(|item| {
        ["id", "name", "model"]
            .into_iter()
            .find_map(|key| item.get(key)?.as_str())
    });
    let (count, found) = ids.fold((0, false), |(n, found), id| {
        (
            n + 1,
            found || id == model || id.strip_prefix("models/") == Some(model),
        )
    });
    found.then_some(count)
}

fn no_http() -> LLMError {
    LLMError::NotImplemented("HTTP plugin interface".into())
}

fn plugin_failure() -> LLMError {
    LLMError::PluginError("Compatibility probe plugin task failed".into())
}

#[derive(PartialEq, Eq, Debug)]
enum Outcome {
    Yes(String),
    No(&'static str),
    Unknown(&'static str),
}

impl Outcome {
    fn error(error: LLMError) -> Self {
        match error {
            LLMError::NotImplemented(_) => Self::No("operation unavailable"),
            LLMError::AuthError(_)
            | LLMError::HttpStatus {
                status_code: 401 | 403,
                ..
            } => Self::Unknown("auth rejected"),
            LLMError::RateLimited { .. } => Self::Unknown("rate limited"),
            LLMError::Transport {
                kind: TransportErrorKind::Timeout,
                ..
            } => Self::Unknown("timed out"),
            LLMError::Transport { .. } | LLMError::HttpError(_) => {
                Self::Unknown("connection failed")
            }
            LLMError::ProviderResponseError(failure) => match failure.kind() {
                ProviderErrorKind::UnsupportedOperation => Self::No("operation unavailable"),
                ProviderErrorKind::Authentication => Self::Unknown("auth rejected"),
                ProviderErrorKind::RateLimited | ProviderErrorKind::QuotaExceeded => {
                    Self::Unknown("rate limit or quota")
                }
                _ => Self::Unknown("provider error"),
            },
            _ => Self::Unknown("request failed"),
        }
    }

    fn print(self, name: &str, styled: bool, utf8: bool) {
        let (signs, word, color, detail) = match self {
            Self::Yes(detail) => (['+', '\u{2713}'], "Supported", "32", detail),
            Self::No(detail) => (['-', '\u{2717}'], "Not supported", "31", detail.into()),
            Self::Unknown(detail) => (['?', '?'], "Not measured", "33", detail.into()),
        };
        let sign = signs[usize::from(utf8)];
        let status = style(&format!("{sign} {word:13}"), color, styled);
        println!("{name:9} {status} {}", style(&detail, "2", styled));
    }
}

fn style(text: &str, sgr: &str, enabled: bool) -> String {
    if enabled {
        format!("\x1b[{sgr}m{text}\x1b[0m")
    } else {
        text.into()
    }
}

fn official_reference(path: &str, image: &str) -> bool {
    match path.strip_prefix(image) {
        Some(":stable" | ":latest") => true,
        Some(suffix) => suffix.strip_prefix("@sha256:").is_some_and(|digest| {
            digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
        }),
        None => false,
    }
}

async fn check(
    name: &str,
    probe: impl Future<Output = Result<Outcome, LLMError>>,
    styled: bool,
) -> Outcome {
    if styled {
        print!("Checking {name}...");
        let _ = io::stdout().flush();
    }
    let result = match timeout(CHECK_TIMEOUT, probe).await {
        Ok(result) => result.unwrap_or_else(Outcome::error),
        Err(_) => Outcome::Unknown("timed out"),
    };
    if styled {
        print!("\r\x1b[2K");
    }
    result
}

fn call<'a>(messages: &'a [ChatMessage], tools: Option<&'a [Tool]>) -> ChatCall<'a> {
    ChatCall::new(messages)
        .maybe_tools(tools)
        .options(GenerationOptions::default().with_max_tokens(MAX_TOKENS))
}

async fn chat(probe: &Probe) -> Result<Outcome, LLMError> {
    let provider = probe.chat_provider().await?;
    let messages = [ChatMessage::user()
        .text("Reply with the single word hello.")
        .build()];
    let output = probe
        .turn(provider.as_ref(), &call(&messages, None))
        .await?;
    Ok(
        if output.finished_normally() && output.text().is_some_and(|text| !text.trim().is_empty()) {
            Outcome::Yes("assistant replied".into())
        } else {
            Outcome::Unknown("no complete reply")
        },
    )
}

fn text_delta(chunk: &StreamChunk) -> bool {
    match chunk {
        StreamChunk::Text(text)
        | StreamChunk::Structured(StructuredStreamEvent::MessagePartDelta {
            delta: ChatMessagePartDelta::Text { delta: text },
            ..
        }) => !text.is_empty(),
        _ => false,
    }
}

async fn streaming(probe: &Probe) -> Result<Outcome, LLMError> {
    let provider = probe.chat_provider().await?;
    let messages = [ChatMessage::user()
        .text("Count from one to twelve in words, separated by spaces.")
        .build()];
    let (output, deltas) = stream_turn(provider.as_ref(), &call(&messages, None)).await?;
    Ok(match (output.finished_normally(), deltas) {
        (false, _) => Outcome::Unknown("stream incomplete"),
        (true, 0) => Outcome::Unknown("no text pieces"),
        (true, 1) => Outcome::Unknown("only one piece"),
        (true, n) => Outcome::Yes(format!("{n} pieces")),
    })
}

async fn stream_turn(
    provider: &dyn ChatProvider,
    call: &ChatCall<'_>,
) -> Result<(ChatOutput, usize), LLMError> {
    collect_stream(provider.chat_stream(call).await?).await
}

async fn collect_stream(mut stream: ChatStream) -> Result<(ChatOutput, usize), LLMError> {
    let mut accumulator = ChatStreamAccumulator::new();
    let mut deltas = 0;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        accumulator.push(&chunk).map_err(|_| incomplete_stream())?;
        // Structured streams can also emit legacy projections of the same text.
        if !(accumulator.is_structured() && matches!(chunk, StreamChunk::Text(_)))
            && text_delta(&chunk)
        {
            deltas += 1;
        }
        if chunk_is_terminal(&chunk) {
            break;
        }
    }
    let output = accumulator
        .finish_success()
        .map_err(|_| incomplete_stream())?;
    Ok((output, deltas))
}

fn incomplete_stream() -> LLMError {
    LLMError::ResponseFormatError {
        message: "Stream did not complete".into(),
        raw_response: String::new(),
    }
}

async fn tool_round_trip(probe: &Probe) -> Result<Outcome, LLMError> {
    let provider = probe.chat_provider().await?;
    let tools = [Tool {
        tool_type: "function".into(),
        function: FunctionTool {
            name: TOOL.into(),
            description: "Return a short token for the compatibility check".into(),
            parameters: json!({"type":"object", "properties":{}, "additionalProperties":false}),
            strict: None,
        },
    }];
    let user = ChatMessage::user()
        .text(format!(
            "Call {TOOL} once, then reply with exactly the token it returns."
        ))
        .build();
    let output = probe
        .turn(
            provider.as_ref(),
            &call(std::slice::from_ref(&user), Some(&tools)),
        )
        .await?;
    if !output.finished_normally() {
        return Ok(Outcome::Unknown("tool turn incomplete"));
    }
    let mut calls = output.function_calls();
    let Some(tool) = calls.next() else {
        return Ok(Outcome::Unknown("no tool call returned"));
    };
    if calls.next().is_some()
        || tool.is_marked_invalid()
        || !matches!(tool.status, None | Some(ChatOutputStatus::Completed))
        || tool.name != TOOL
        || tool.call_id.is_empty()
        || !serde_json::from_str::<Value>(&tool.arguments).is_ok_and(|args| args == json!({}))
    {
        return Ok(Outcome::Unknown("invalid tool call"));
    }
    // Generate the value only after the call, never put it in the prompt.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let token = format!("qmt-{:x}", now.as_nanos());
    let result = ToolResult::text(tool.call_id.clone(), &token);
    drop(calls);
    let assistant = ChatMessage::try_from_assistant_output(output).map_err(|_| plugin_failure())?;
    let tool_message = ChatMessage::user().tool_result_value(result).build();
    let output = probe
        .turn(
            provider.as_ref(),
            &call(&[user, assistant, tool_message], Some(&tools)),
        )
        .await?;
    Ok(
        if output.finished_normally()
            && output.function_calls().next().is_none()
            && output.text().is_some_and(|text| text.trim() == token)
        {
            Outcome::Yes("called; used answer".into())
        } else {
            Outcome::Unknown("answer not verified")
        },
    )
}

fn safe_field(value: &str, key: Option<&str>) -> String {
    if key.is_some_and(|key| value.contains(key)) {
        "[redacted]".into()
    } else {
        value.to_owned()
    }
}

fn utc_date(now: SystemTime) -> String {
    let mut day = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() / 86_400;
    let leap = |y: u64| y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400));
    let mut year = 1970;
    while day >= 365 + u64::from(leap(year)) {
        day -= 365 + u64::from(leap(year));
        year += 1;
    }
    for month in 1..=12 {
        let len = match month {
            2 => 28 + u64::from(leap(year)),
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        if day < len {
            return format!("{year:04}-{month:02}-{:02}", day + 1);
        }
        day -= len;
    }
    unreachable!("day of year must fall in a month")
}

pub(crate) async fn run(args: &CliArgs, opts: &Options) -> Result<(), Box<dyn std::error::Error>> {
    let selection = Selection::resolve(args, opts)
        .await
        .map_err(|e| e.to_string())?;
    eprintln!("A few short requests may incur charges.");
    let probe = timeout(SETUP_TIMEOUT, Probe::load(args, selection))
        .await
        .map_err(|_| "Provider setup timed out")?
        .map_err(|e| e.to_string())?;
    let styled = io::stdout().is_terminal()
        && std::env::var_os("NO_COLOR").is_none()
        && std::env::var_os("TERM").as_deref() != Some(std::ffi::OsStr::new("dumb"));
    let utf8 = ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .find_map(|var| std::env::var(var).ok().filter(|value| !value.is_empty()))
        .is_none_or(|locale| {
            let locale = locale.to_ascii_lowercase();
            locale.contains("utf-8") || locale.contains("utf8")
        });

    // Model lookup also identifies the origin for providers with a remote list.
    let models = check("Models", probe.models(), styled).await;
    let key = probe.key.as_deref();
    let address =
        probe
            .address
            .get()
            .map(String::as_str)
            .unwrap_or_else(|| match probe.name.as_str() {
                "codex" => "https://chatgpt.com",
                "alibaba" => "https://dashscope-intl.aliyuncs.com",
                _ => "Provider default",
            });
    let divider = if utf8 { " \u{b7} " } else { " / " };
    println!(
        "\n{}{divider}{}",
        style(&safe_field(&probe.name, key), "1", styled),
        style(&safe_field(&probe.model, key), "1", styled)
    );
    let address = safe_field(address, key);
    let host = address
        .split_once("://")
        .map_or(address.as_str(), |(_, host)| host);
    let meta = format!(
        "{host} {} {}",
        querymt_utils::CLI_VERSION,
        utc_date(SystemTime::now())
    );
    println!("{}\n", style(&meta, "2", styled));
    let mut supported = matches!(models, Outcome::Yes(_)) as u8;
    models.print("Models", styled, utf8);
    macro_rules! row {
        ($name:literal, $probe:expr) => {{
            let result = check($name, $probe, styled).await;
            supported += matches!(result, Outcome::Yes(_)) as u8;
            result.print($name, styled, utf8);
        }};
    }
    row!("Chat", chat(&probe));
    row!("Streaming", streaming(&probe));
    row!("Tools", tool_round_trip(&probe));
    let color = match supported {
        4 => "32",
        0 => "31",
        _ => "33",
    };
    println!(
        "\n{}",
        style(&format!("{supported} of 4 supported"), color, styled)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_validation_does_not_expose_embedded_values() {
        for url in [
            "https://synthetic-user:synthetic-secret@example.invalid/v1",
            "https://example.invalid/v1?key=synthetic-secret",
            "https://example.invalid/v1#synthetic-secret",
            "http://example.invalid/v1",
            "https://example.invalid/v1/%2e%2e",
        ] {
            let error = endpoint(url).unwrap_err().to_string();
            assert!(!error.contains("synthetic-secret"));
        }
        assert_eq!(endpoint("http://127.0.0.1:8080/v1").unwrap().path(), "/v1/");
    }

    #[test]
    fn only_assistant_text_deltas_count() {
        assert!(!text_delta(&StreamChunk::Thinking("hidden".into())));
        assert!(!text_delta(&StreamChunk::Text(String::new())));
        assert!(text_delta(&StreamChunk::Structured(
            StructuredStreamEvent::MessagePartDelta {
                output_index: 0,
                content_index: 0,
                delta: ChatMessagePartDelta::Text {
                    delta: "text".into()
                },
            }
        )));
    }

    #[tokio::test]
    async fn structured_terminal_finishes_an_open_stream_without_counting_projections() {
        let event = |value| StreamChunk::Structured(serde_json::from_value(value).unwrap());
        let message = |text| json!({"type":"message", "role":"Assistant", "parts":[{"type":"text", "text":text}]});
        let chunks = [
            event(json!({"type":"response_metadata", "status":"in_progress"})),
            event(json!({"type":"item_started", "output_index":0, "item":message("")})),
            event(
                json!({"type":"message_part_delta", "output_index":0, "content_index":0, "delta":{"type":"text", "delta":"hello"}}),
            ),
            StreamChunk::Text("hello".into()),
            event(json!({"type":"item_completed", "output_index":0, "item":message("hello")})),
            event(json!({"type":"response_terminal", "status":"completed"})),
        ];
        let stream = futures::stream::iter(chunks.map(Ok)).chain(futures::stream::pending());
        let (output, deltas) = timeout(Duration::from_secs(1), collect_stream(Box::pin(stream)))
            .await
            .expect("semantic terminal should stop collection before EOF")
            .unwrap();
        assert_eq!(deltas, 1);
        assert_eq!(output.text().as_deref(), Some("hello"));
    }

    #[tokio::test]
    async fn legacy_chat_stops_at_first_done() {
        let done = StreamChunk::Done {
            finish_reason: querymt::chat::FinishReason::Stop,
        };
        let chunks = [StreamChunk::Text("hello".into()), done.clone(), done];
        let (output, deltas) = collect_stream(Box::pin(futures::stream::iter(chunks.map(Ok))))
            .await
            .unwrap();
        assert_eq!(deltas, 1);
        assert_eq!(output.text().as_deref(), Some("hello"));
    }

    #[test]
    fn remote_listing_does_not_count_added_catalog_models() {
        let response = br#"{"data":[{"id":"remote-model"}]}"#;
        assert_eq!(remote_model_count(response, "remote-model"), Some(1));
        assert_eq!(remote_model_count(response, "catalog-model"), None);
        assert_eq!(
            remote_model_count(br#"{"models":[{"name":"models/example"}]}"#, "example"),
            Some(1)
        );
    }

    #[test]
    fn authentication_is_not_lack_of_support() {
        assert_eq!(
            Outcome::error(LLMError::AuthError("synthetic-secret".into())),
            Outcome::Unknown("auth rejected")
        );
        assert_eq!(
            Outcome::error(LLMError::NotImplemented("synthetic-secret".into())),
            Outcome::No("operation unavailable")
        );
    }

    #[test]
    fn utc_date_handles_leap_day() {
        assert_eq!(
            utc_date(UNIX_EPOCH + Duration::from_secs(951_782_400)),
            "2000-02-29"
        );
    }
}
