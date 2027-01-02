use anyhow::{Result, anyhow};
use clap::{CommandFactory, Parser};
use colored::*;
use querymt::{
    mcp::{adapter::McpToolAdapter, config::Config as MCPConfig},
    plugin::host::{OciDownloadPhase, OciDownloadProgress, OciProgressCallback},
    provider_config::ProviderConfigBuilder,
};

use spinners::{Spinner, Spinners};
use std::fs;
#[cfg(feature = "service")]
use std::io::Write;
use std::io::{self, IsTerminal};
use std::sync::Arc;
#[cfg(feature = "service")]
use std::time::Duration;

mod auth;
mod chat;
mod cli_args;
mod compat;
mod embed;
mod provider;
mod recipes;
mod secret_store;
mod tracing;
mod utils;

use chat::{chat_pipe, interactive_loop};
#[cfg(feature = "service")]
use cli_args::{
    AuthCommands, CliArgs, Commands, SecretsCommands, ServiceCommands, ToolConfig, ToolPolicyState,
};
#[cfg(not(feature = "service"))]
use cli_args::{AuthCommands, CliArgs, Commands, SecretsCommands, ToolConfig, ToolPolicyState};
use embed::embed_pipe;
use provider::{get_api_key, get_provider_info, get_provider_registry, split_provider};
use secret_store::SecretStore;
use tracing::setup_logging;
use utils::{ToolLoadingStats, get_provider_api_key, parse_tool_names};

#[cfg(feature = "service")]
use querymt_service_client::{
    QUERYMT_SERVICE_ENDPOINT_ENV, SecretStoreServiceAuthStore, ServiceApiClient, ServiceAuthStore,
    ServiceClientError, build_service_authorization_flow, exchange_service_authorization_code,
    listen_for_service_authorization_callback, parse_manual_service_authorization_callback,
    resolve_service_endpoint, revoke_service_tokens,
};
#[cfg(feature = "service")]
use url::Url;

fn load_tool_config() -> Result<ToolConfig, Box<dyn std::error::Error>> {
    match querymt_utils::providers::find_config_in_home(&["tools-policy.toml"]) {
        Ok(cfg_file) => {
            let content = fs::read_to_string(cfg_file)?;
            // TODO: Generalize to use `yaml`, `json` and `jsonc`
            let config: ToolConfig = toml::from_str(&content)?;
            Ok(config)
        }
        Err(_) => {
            // Default config if file not found
            Ok(ToolConfig {
                default: Some(ToolPolicyState::Ask),
                tools: None,
            })
        }
    }
}

#[cfg(feature = "service")]
async fn handle_service_command(
    command: &ServiceCommands,
) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        ServiceCommands::Login { manual } => service_login(*manual).await,
        ServiceCommands::Logout => service_logout().await,
        ServiceCommands::Status => service_status().await,
    }
}

#[cfg(feature = "service")]
async fn service_login(manual: bool) -> Result<(), Box<dyn std::error::Error>> {
    let endpoint = resolve_service_endpoint()?;
    let flow = build_service_authorization_flow(endpoint.clone())?;
    let stored_endpoint = endpoint.clone();
    tokio::task::spawn_blocking(move || {
        SecretStoreServiceAuthStore::new()?.set_endpoint(&stored_endpoint)
    })
    .await??;

    println!(
        "QueryMT service endpoint: {}",
        endpoint.as_str().bright_cyan()
    );
    println!("\nPlease visit this URL to authorize:");
    println!("{}\n", flow.authorization_url.as_str().bright_yellow());

    let callback = if manual {
        println!("Paste the full callback URL or query string after authorization.");
        let mut input = String::new();
        print!("Callback URL/query: ");
        io::stdout().flush()?;
        io::stdin().read_line(&mut input)?;
        parse_manual_service_authorization_callback(input.trim(), flow.state.secret())?
    } else {
        match open::that(flow.authorization_url.as_str()) {
            Ok(_) => println!("{} Browser opened automatically\n", "✓".bright_green()),
            Err(error) => println!(
                "{} Could not open browser automatically: {}\n",
                "!".bright_yellow(),
                error
            ),
        }

        println!(
            "Waiting for OAuth callback on {}...",
            flow.redirect_uri.as_str()
        );
        match listen_for_service_authorization_callback(&flow, Duration::from_secs(300)).await {
            Ok(callback) => callback,
            Err(error) => {
                println!("{} Callback capture failed: {}", "!".bright_yellow(), error);
                println!("Paste the full callback URL or query string after authorization.");
                let mut input = String::new();
                print!("Callback URL/query: ");
                io::stdout().flush()?;
                io::stdin().read_line(&mut input)?;
                parse_manual_service_authorization_callback(input.trim(), flow.state.secret())?
            }
        }
    };

    let tokens = exchange_service_authorization_code(&endpoint, &flow, &callback).await?;
    tokio::task::spawn_blocking(move || SecretStoreServiceAuthStore::new()?.set_tokens(&tokens))
        .await??;

    println!("{} Logged in to QueryMT service", "✓".bright_green());
    Ok(())
}

#[cfg(feature = "service")]
async fn service_logout() -> Result<(), Box<dyn std::error::Error>> {
    let (tokens, endpoint) = tokio::task::spawn_blocking(|| {
        let store = SecretStoreServiceAuthStore::new()?;
        Ok::<_, ServiceClientError>((
            store.get_tokens()?,
            resolve_service_endpoint_for_status(&store).ok(),
        ))
    })
    .await??;
    let mut revoke_error = None;

    if let (Some(endpoint), Some(tokens)) = (endpoint.as_ref(), tokens.as_ref()) {
        if let Err(error) = revoke_service_tokens(endpoint, tokens).await {
            revoke_error = Some(error);
        }
    }

    tokio::task::spawn_blocking(|| {
        let mut store = SecretStoreServiceAuthStore::new()?;
        store.delete_tokens()?;
        store.delete_endpoint()
    })
    .await??;

    if let Some(error) = revoke_error {
        println!(
            "{} Remote service token revoke failed, but local credentials were removed: {}",
            "!".bright_yellow(),
            error
        );
    }
    println!(
        "{} Logged out from QueryMT service locally",
        "✓".bright_green()
    );
    Ok(())
}

#[cfg(feature = "service")]
async fn service_status() -> Result<(), Box<dyn std::error::Error>> {
    let (mut store, endpoint) = tokio::task::spawn_blocking(|| {
        let store = SecretStoreServiceAuthStore::new()?;
        let endpoint = resolve_service_endpoint_for_status(&store)?;
        Ok::<_, ServiceClientError>((store, endpoint))
    })
    .await??;
    let client = ServiceApiClient::new(endpoint.clone())?;

    match client.status(&mut store).await {
        Ok(status) => {
            println!(
                "QueryMT service endpoint: {}",
                endpoint.as_str().bright_cyan()
            );
            println!("{} Signed in; service status:", "✓".bright_green());
            println!("{}", serde_json::to_string_pretty(&status.raw)?);
            Ok(())
        }
        Err(ServiceClientError::ServiceAuthRequired) => {
            println!(
                "{} Not signed in. Run `qmt service login` to authenticate.",
                "!".bright_yellow()
            );
            Ok(())
        }
        Err(ServiceClientError::ServiceTokenRefreshUnavailable)
        | Err(ServiceClientError::ServiceApiUnauthorized) => {
            println!(
                "{} Service session expired or was rejected. Run `qmt service login` again.",
                "!".bright_yellow()
            );
            Ok(())
        }
        Err(error) => Err(Box::new(error)),
    }
}

#[cfg(feature = "service")]
fn resolve_service_endpoint_for_status(
    store: &SecretStoreServiceAuthStore,
) -> querymt_service_client::Result<Url> {
    if std::env::var_os(QUERYMT_SERVICE_ENDPOINT_ENV).is_some() {
        return resolve_service_endpoint();
    }

    store
        .get_endpoint()?
        .map(Ok)
        .unwrap_or_else(resolve_service_endpoint)
}

async fn resolve_provider_and_model(
    global: &CliArgs,
    subcmd_provider: Option<&String>,
    subcmd_model: Option<&String>,
) -> Result<(String, Option<String>)> {
    let mut provider: Option<String> = None;
    let mut model: Option<String> = None;

    if let Some((p, m)) = get_provider_info(global).await {
        provider = Some(p);
        model = m;
    }

    if let Some(p) = subcmd_provider {
        let (p2, m2) = split_provider(p);
        provider = Some(p2);
        if m2.is_some() {
            model = m2;
        }
    }

    if let Some(m) = subcmd_model {
        model = Some(m.clone());
    }

    match provider {
        Some(p) => Ok((p, model)),
        None => Err(anyhow!(
            "No provider specified. Use --provider or set a default"
        )),
    }
}

/// The recipe part of the command line, planned (see `recipes::plan`).
async fn plan_recipe(
    args: &CliArgs,
    registry: &querymt::plugin::host::PluginRegistry,
) -> Result<recipes::plan::RunPlan> {
    use recipes::dispatch::{f32_value, interactive};
    use recipes::plan::{PlanInput, ProviderRef, plan_run};

    let mut flags = Vec::new();
    if let Some(t) = args.temperature {
        flags.push(("temperature".to_string(), f32_value(t)));
    }
    if let Some(p) = args.top_p {
        flags.push(("top_p".to_string(), f32_value(p)));
    }
    if let Some(k) = args.top_k {
        flags.push(("top_k".to_string(), serde_json::Value::from(k)));
    }
    if let Some(m) = args.max_tokens {
        flags.push(("max_tokens".to_string(), serde_json::Value::from(m)));
    }
    if let Some(effort) = args.reasoning_effort {
        flags.push((
            "reasoning_effort".to_string(),
            serde_json::Value::String(effort.to_string()),
        ));
    }
    let mut input = PlanInput {
        recipe: args.recipe.clone(),
        variant: args.variant.clone(),
        no_recipe: args.no_recipe,
        yes: args.yes,
        provider_flag: args.backend.clone(),
        trust_provider: args.trust_provider.clone(),
        model_flag: args.model.clone(),
        flags,
        options: args.options.clone(),
        interactive: interactive(),
        providers: registry
            .config
            .providers
            .iter()
            .map(|p| ProviderRef {
                name: p.name.clone(),
                factory: p.factory.clone(),
            })
            .collect(),
        ..PlanInput::default()
    };
    // `providers.toml` names the factory only when it differs from the name. Factories already
    // loaded fill in the rest for free; the plan asks the other plugins for their type only
    // when it has to (a recipe without `--provider`).
    for (name, factory) in registry.list_bindings() {
        if let Some(p) = input
            .providers
            .iter_mut()
            .find(|p| p.name == name && p.factory.is_none())
        {
            p.factory = Some(factory.name().to_string());
        }
    }
    let env = match recipes::Env::from_environment() {
        Ok(env) => env,
        Err(e) if args.recipe.is_some() => return Err(e),
        Err(e) => {
            log::debug!("recipes unavailable: {e}");
            return Ok(recipes::plan::RunPlan::none());
        }
    };
    if args.recipe.is_none() {
        // An explicit model: a matching recipe may apply to it.
        let Ok((provider, model)) = resolve_provider_and_model(args, None, None).await else {
            return Ok(recipes::plan::RunPlan::none());
        };
        input.model = model.or(args.model.clone()).or_else(|| {
            args.options.iter().find_map(|(k, v)| {
                (k == "model")
                    .then(|| v.as_str().map(str::to_string))
                    .flatten()
            })
        });
        input.provider = Some(provider);
    }
    let host = recipes::host::RegistryHost { registry };
    plan_run(&input, &env, &host).await
}

/// Save and download as the plan says: summary, one question, progress, Ctrl+C.
async fn run_recipe_action(
    action: &recipes::step::Action,
    registry: &querymt::plugin::host::PluginRegistry,
) -> Result<()> {
    use recipes::step::{
        HfDownloader, PinIo, StdinPrompter, StepIo, StepOutcome, ctrl_c, run_step,
    };
    let host = recipes::host::RegistryHost { registry };
    let env = recipes::Env::from_environment()?;
    let terminal = recipes::dispatch::interactive();
    let mut err = io::stderr();
    let mut prompter = StdinPrompter;
    let mut io = StepIo {
        err: &mut err,
        prompter: &mut prompter,
        downloader: &HfDownloader,
        progress: terminal.then(recipes::step::terminal_progress_line),
        pin: Some(PinIo {
            checker: &host,
            fetcher: &host,
        }),
    };
    match run_step(action, &env, &mut io, ctrl_c()).await? {
        StepOutcome::Done => Ok(()),
        StepOutcome::Declined => Err(anyhow!("cancelled: nothing was saved or downloaded")),
        StepOutcome::Interrupted => Err(anyhow!("interrupted")),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let hf_download_config = querymt_provider_common::configure_hf_download_concurrency();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run(hf_download_config))
}

async fn run(
    hf_download_config: querymt_provider_common::HfDownloadConcurrencyConfig,
) -> Result<(), Box<dyn std::error::Error>> {
    let args = CliArgs::try_parse().unwrap_or_else(|error| {
        use clap::error::ErrorKind;
        if !matches!(
            error.kind(),
            ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
        ) && std::env::args_os().skip(1).any(|arg| arg == "compat")
        {
            eprintln!("Invalid compat arguments; see qmt compat --help.");
            std::process::exit(2);
        }
        error.exit();
    });
    // Compatibility probes never install the CLI log or trace sinks.
    if let Some(Commands::Compat(options)) = &args.command {
        std::panic::set_hook(Box::new(|_| eprintln!("A compatibility probe panicked")));
        return compat::run(&args, options).await;
    }
    setup_logging();
    querymt_provider_common::log_hf_download_concurrency(&hf_download_config);

    // Handle completion generation and exit early.
    if let Some(Commands::Completion { shell }) = &args.command {
        let mut cmd = CliArgs::command();
        clap_complete::generate(*shell, &mut cmd, "qmt", &mut io::stdout());
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    if let Err(error) = SecretStore::new_async().await {
        log::warn!("Credential storage unavailable: {error}");
    }

    #[cfg(feature = "service")]
    if let Some(Commands::Service { command }) = &args.command {
        handle_service_command(command).await?;
        return Ok(());
    }

    if let Some(Commands::Recipes { command }) = &args.command {
        recipes::dispatch::run_recipes_command(
            command.as_ref(),
            args.yes,
            args.trust_provider.clone(),
            args.provider_config.clone(),
        )
        .await?;
        return Ok(());
    }

    if let Some(Commands::Auth { command }) = &args.command {
        match command {
            AuthCommands::Login { provider, mode } => {
                let oauth_provider =
                    match querymt_utils::oauth::get_oauth_provider(provider, Some(mode)) {
                        Ok(p) => p,
                        Err(e) => {
                            eprintln!("{} {}", "Error:".bright_red(), e);
                            return Ok(());
                        }
                    };

                let mut store = SecretStore::new_async().await?;
                let console_ui = auth::ConsoleOAuthUI;
                querymt_utils::oauth::authenticate(
                    oauth_provider.as_ref(),
                    &mut store,
                    &console_ui,
                )
                .await?;
                return Ok(());
            }
            AuthCommands::Logout { provider } => {
                // Verify the provider supports OAuth
                if querymt_utils::oauth::get_oauth_provider(provider, None).is_err() {
                    eprintln!(
                        "{} Provider '{}' does not support OAuth",
                        "Error:".bright_red(),
                        provider
                    );
                    return Ok(());
                }

                let store = SecretStore::new_async().await?;
                let name = provider.clone();
                store
                    .run(move |store| store.delete_oauth_tokens(&name))
                    .await?;
                println!(
                    "{} Logged out from {}",
                    "✓".bright_green(),
                    provider.bright_cyan()
                );
                return Ok(());
            }
            AuthCommands::Status {
                provider,
                no_refresh,
            } => {
                let mut store = SecretStore::new_async().await?;
                let console_ui = auth::ConsoleOAuthUI;
                querymt_utils::oauth::show_auth_status(
                    &mut store,
                    provider.as_deref(),
                    !no_refresh,
                    &console_ui,
                )
                .await?;
                return Ok(());
            }
        }
    }

    match querymt::providers::update_providers_if_stale().await {
        Ok(true) => {
            log::info!("Providers - downloaded and cached new data");
        }
        Ok(false) => {
            log::info!("Providers - using existing cached data");
        }
        Err(e) => {
            log::error!("Failed to update providers data: {}", e);
        }
    }

    let registry = get_provider_registry(&args).await?;
    let tool_config = load_tool_config()?;

    if let Some(cmd) = &args.command {
        match cmd {
            Commands::Secrets { command } => match command {
                SecretsCommands::Set { key, value } => {
                    let store = SecretStore::new_async().await?;
                    let (name, value) = (key.clone(), value.clone());
                    store.run(move |store| store.set(name, value)).await?;
                    println!("{} Secret '{}' has been set.", "✓".bright_green(), key);
                    return Ok(());
                }
                SecretsCommands::Get { key } => {
                    let store = SecretStore::new_async().await?;
                    let name = key.clone();
                    match store.run(move |store| store.try_get(&name)).await? {
                        Some(val) => println!("{}: {}", key, val),
                        None => println!("{} Secret '{}' not found", "!".bright_yellow(), key),
                    }
                    return Ok(());
                }
                SecretsCommands::Delete { key } => {
                    let store = SecretStore::new_async().await?;
                    let name = key.clone();
                    store.run(move |store| store.delete(&name)).await?;
                    println!("{} Secret '{}' has been deleted.", "✓".bright_green(), key);
                    return Ok(());
                }
            },
            Commands::Providers => {
                let _span = ::tracing::info_span!("cli.providers").entered();
                // Load all plugins since we need to list all providers
                registry.load_all_plugins().await;
                for factory in registry.list() {
                    println!("- {}", factory.name());
                }
                return Ok(());
            }
            Commands::Models => {
                let _span = ::tracing::info_span!("cli.models").entered();
                // Load all plugins since we need to list models from all providers
                registry.load_all_plugins().await;
                for (name, factory) in registry.list_bindings() {
                    let openai = ProviderConfigBuilder::uses_openai_credentials(factory.as_ref());
                    let name = if openai { &name } else { factory.name() };
                    print!("{name}: ");
                    let mut cfg = ProviderConfigBuilder::from_registry_provider(&registry, name)?;
                    if factory.as_http().is_some()
                        && cfg
                            .get_str("api_key")
                            .is_none_or(|key| (if openai { key.trim() } else { key }).is_empty())
                    {
                        match get_provider_api_key(name, factory.as_ref(), &cfg).await {
                            Ok(Some(api_key)) => cfg.set("api_key", api_key.into()),
                            Ok(None) => {}
                            Err(e) => {
                                println!("error listing models: {e}");
                                continue;
                            }
                        }
                    }
                    let resolved_cfg = cfg.prune_for_factory(factory.as_ref())?;
                    if !resolved_cfg.pruned_keys.is_empty() {
                        log::debug!(
                            "qmt models pruned unsupported config keys for provider '{}': {}",
                            name,
                            resolved_cfg.pruned_keys.join(", ")
                        );
                    }
                    let models = factory.list_models(&resolved_cfg.pruned_config_str).await;

                    match models {
                        Ok(models) if !models.is_empty() => {
                            println!();
                            for model in models {
                                println!("  - {name}/{model}");
                            }
                        }
                        Ok(_) => {
                            println!("(no models returned)");
                        }
                        Err(e) => {
                            println!("error listing models: {}", e);
                        }
                    }
                }
                return Ok(());
            }
            Commands::Default { provider } => {
                if let Some(p) = provider {
                    let store = SecretStore::new_async().await?;
                    let provider = p.clone();
                    store
                        .run(move |store| store.set_default_provider(&provider))
                        .await?;
                    return Ok(());
                } else if provider.is_none() {
                    let store = SecretStore::new_async().await?;
                    match store.run(|store| Ok(store.get_default_provider())).await? {
                        Some(p) => println!("Default provider: {}", p),
                        None => println!("{} No default provider set", "!".bright_yellow()),
                    }
                    return Ok(());
                }
                eprintln!(
                    "{} Usage: qmt default <provider:model>",
                    "Error:".bright_red()
                );
                return Ok(());
            }
            Commands::Embed {
                encoding_format,
                dimensions,
                provider: sc_provider,
                model: sc_model,
                separator,
                text,
            } => {
                let _span = ::tracing::info_span!("cli.embed").entered();
                let (prov_name, opt_model) =
                    resolve_provider_and_model(&args, sc_provider.as_ref(), sc_model.as_ref())
                        .await?;
                let mut builder = registry.builder(prov_name.clone());
                if let Some(m) = opt_model {
                    builder = builder.model(m);
                }
                if let Some(url) = &args.base_url {
                    builder = builder.base_url(url.clone());
                }
                if let Some(key) = get_api_key(&prov_name, &args, &registry, &builder).await? {
                    builder = builder.api_key(key);
                }
                if let Some(ef) = encoding_format {
                    builder = builder.embedding_encoding_format(ef);
                }
                if let Some(dim) = dimensions {
                    builder = builder.embedding_dimensions(*dim);
                }

                let provider = builder.build().await?;
                let embeddings = embed_pipe(&*provider, text.as_ref(), separator.as_ref()).await?;

                // pretty-print as JSON
                println!("{}", serde_json::to_string_pretty(&embeddings)?);
                return Ok(());
            }
            Commands::Update => {
                let _span = ::tracing::info_span!("cli.update").entered();

                println!("{}", "Updating OCI provider plugins...".bright_blue());
                let mut oci_provider_count = 0usize;
                for provider_cfg in &registry.config.providers {
                    if provider_cfg.path.starts_with("oci://") {
                        oci_provider_count += 1;
                        let name = provider_cfg.name.clone();
                        let mut spinner =
                            Spinner::new(Spinners::Dots, format!("Updating {}...", name.bold()));

                        let image_reference = provider_cfg
                            .path
                            .strip_prefix("oci://")
                            .unwrap()
                            .to_string();

                        let name_for_cb = name.clone();
                        let progress: OciProgressCallback =
                            Arc::new(move |p: OciDownloadProgress| match &p.phase {
                                OciDownloadPhase::Downloading => {
                                    if let Some(pct) = p.percent {
                                        eprint!(
                                            "\r  {} Downloading... {:.1}%   ",
                                            name_for_cb, pct
                                        );
                                    }
                                }
                                OciDownloadPhase::Extracting => {
                                    eprint!("\r  {} Extracting...          ", name_for_cb);
                                }
                                OciDownloadPhase::Persisting => {
                                    eprint!("\r  {} Persisting...          ", name_for_cb);
                                }
                                _ => {}
                            });

                        match registry
                            .oci_downloader
                            .pull_and_extract(
                                &image_reference,
                                None,
                                &registry.cache_path,
                                true,
                                Some(progress),
                            )
                            .await
                        {
                            Ok(_) => {
                                eprint!("\r");
                                spinner.stop_and_persist(
                                    "🚀",
                                    format!("{} has been updated.", name.bold()),
                                );
                            }
                            Err(e) => {
                                eprint!("\r");
                                spinner.stop_and_persist(
                                    "💥",
                                    format!("Failed updating {}", name.bold()),
                                );
                                eprintln!("  {} {}", "Error:".bright_red(), e);
                            }
                        }
                    }
                }

                if oci_provider_count == 0 {
                    println!(
                        "{}",
                        "No OCI providers configured; nothing to update.".bright_yellow()
                    );
                }

                println!("{}", "Update check complete.".bright_blue());
                return Ok(());
            }
            Commands::Auth { command: _ } => {
                unreachable!("Auth commands are handled before plugin loading")
            }
            Commands::Recipes { .. } => {
                unreachable!("Recipes commands are handled before plugin loading")
            }
            #[cfg(feature = "service")]
            Commands::Service { command: _ } => {
                unreachable!("Service commands are handled before plugin loading")
            }
            // This command is handled before the match statement
            Commands::Completion { .. } | Commands::Compat(_) => unreachable!(),
        }
    }

    // Build provider + LLMBuilder
    let recipe_plan = plan_recipe(&args, &registry).await?;
    let (prov_name, opt_model) = match &recipe_plan.provider {
        Some(provider) => (provider.clone(), None),
        None => resolve_provider_and_model(&args, None, None).await?,
    };
    let using_recipe = recipe_plan.recipe.is_some();
    for message in &recipe_plan.messages {
        eprintln!("{message}");
    }
    if let Some(action) = &recipe_plan.action {
        run_recipe_action(action, &registry).await?;
    }

    let mut builder = registry.builder(prov_name.clone());
    // `--recipe` names the model itself; a matched recipe keeps the model the user named.
    let explicit_recipe = recipe_plan.provider.is_some();
    // The model named with `provider:model`, a saved default or `--model`.
    let resolved_model = opt_model.or(args.model.clone());
    if !explicit_recipe && let Some(m) = resolved_model.clone() {
        builder = builder.model(m);
    }
    for sys in &args.system {
        builder = builder.system(sys.clone());
    }
    if let Some(url) = &args.base_url {
        builder = builder.base_url(url.clone());
    }
    if using_recipe {
        // The plan holds the recipe's options, then the explicit flags, then `-o`: later wins.
        for (k, v) in &recipe_plan.params {
            builder = builder.parameter(k.clone(), v.clone());
        }
    } else {
        if let Some(t) = args.temperature {
            builder = builder.temperature(t);
        }
        if let Some(max) = args.max_tokens {
            builder = builder.max_tokens(max);
        }
        if let Some(effort) = args.reasoning_effort {
            builder = builder.reasoning_effort(effort);
        }
        if let Some(tp) = args.top_p {
            builder = builder.top_p(tp);
        }
        if let Some(tk) = args.top_k {
            builder = builder.top_k(tk);
        }
        for (k, v) in &args.options {
            builder = builder.parameter(k.clone(), v.clone());
        }
    }

    if let Some(key) = get_api_key(&prov_name, &args, &registry, &builder).await? {
        builder = builder.api_key(key);
    }

    // Validate provider-specific requirements
    // A provider whose type has the base `llama_cpp` needs a model, whatever it is called.
    let runs_llama = !explicit_recipe
        && registry
            .get(&prov_name)
            .await
            .is_some_and(|f| querymt_utils::provider_type::provider_base(f.name()) == "llama_cpp");
    if runs_llama {
        let has_model = args.options.iter().any(|(k, _)| k == "model") || resolved_model.is_some();
        if !has_model {
            eprintln!(
                "{} The llama_cpp provider requires 'model' to be specified.",
                "Error:".bright_red()
            );
            eprintln!("\n{}", "Usage examples:".bright_cyan());
            eprintln!("  {}", "Local file:".bright_yellow());
            eprintln!("    qmt -p llama_cpp -o model=\"/path/to/model.gguf\"");
            eprintln!("\n  {}", "HuggingFace model:".bright_yellow());
            eprintln!(
                "    qmt -p llama_cpp -o model=\"Qwen/Qwen3-VL-8B-Instruct-GGUF:Qwen3VL-8B-Instruct-Q4_K_M.gguf\""
            );
            eprintln!("\n  {}", "Recipe:".bright_yellow());
            eprintln!(
                "    qmt -r <recipe id, URL or link>   (see `qmt recipes` for the recipes you can run)"
            );
            eprintln!(
                "\n{}",
                "Or configure in ~/.qmt/providers.toml:".bright_cyan()
            );
            eprintln!("    [[providers]]");
            eprintln!("    name = \"llama_cpp\"");
            eprintln!("    path = \"target/debug/libqmt_llama_cpp.dylib\"");
            eprintln!("    [providers.config]");
            eprintln!("    model = \"/path/to/model.gguf\"");
            return Err("Missing required parameter 'model' for llama_cpp provider".into());
        }
    }

    // MCP tools injection
    let mut tool_stats = ToolLoadingStats::new();
    let mcp_clients;
    if let Some(cfg) = &args.mcp_config {
        let cfg = MCPConfig::load(cfg.clone()).await?;
        mcp_clients = cfg
            .create_mcp_clients(&querymt::mcp::Implementation::new(
                "querymt-cli",
                env!("QMT_BUILD_VERSION"),
            ))
            .await?;
        for (server_name, client) in mcp_clients.iter() {
            tool_stats.increment_server();
            let server = client.peer();
            let tools = server.list_all_tools().await?;
            for t in tools {
                let Some((effective_server, effective_tool)) =
                    parse_tool_names(server_name, &t.name)
                else {
                    tool_stats.increment_tool(false);
                    log::warn!(
                        "Invalid tool name format for server {}: {}",
                        server_name,
                        t.name
                    );
                    continue;
                };

                let state = tool_config
                    .tools
                    .as_ref()
                    .and_then(|tools| tools.get(effective_server))
                    .and_then(|server_tools| server_tools.get(effective_tool))
                    .or(tool_config.default.as_ref())
                    .unwrap_or(&ToolPolicyState::Ask);

                if *state == ToolPolicyState::Deny {
                    tool_stats.increment_tool(false);
                    log::debug!(
                        "Skipping denied tool: {}::{}",
                        effective_server,
                        effective_tool
                    );
                    continue;
                }

                tool_stats.increment_tool(true);
                if let Ok(adapter) = McpToolAdapter::try_new(t, server.clone(), server_name.clone())
                {
                    builder = builder.add_tool(adapter);
                }
            }
        }
    }
    tool_stats.log_summary();
    let provider = builder.build().await?;
    let is_pipe = !io::stdin().is_terminal();

    if is_pipe || args.prompt.is_some() {
        return chat_pipe(&*provider, args.prompt.as_ref(), &tool_config).await;
    }

    interactive_loop(&*provider, &prov_name, &tool_config).await
}
