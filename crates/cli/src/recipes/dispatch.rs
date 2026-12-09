//! Runs a parsed `qmt recipes` command against the real environment.

use std::io::{IsTerminal, stdout};

use anyhow::Result;
use serde_json::Value;

use crate::cli_args::{RecipesCommands, SourcesCommands};

use super::Env;
use super::authoring::{self, InitArgs, PackArgs};
use super::commands::{self, Ask, ListArgs};
use super::host::RegistryHost;
use super::step::{HfDownloader, PinIo, StdinPrompter, StepIo, ctrl_c, terminal_progress_line};

/// A float flag as a JSON number that prints as typed (`0.2`, not `0.20000000298`).
pub fn f32_value(value: f32) -> Value {
    format!("{value}")
        .parse::<f64>()
        .ok()
        .and_then(serde_json::Number::from_f64)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

pub fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

pub async fn run_recipes_command(
    command: Option<&RecipesCommands>,
    yes: bool,
    trust_provider: Option<String>,
) -> Result<()> {
    let env = Env::from_environment()?;
    let mut out = stdout().lock();
    let mut err = std::io::stderr();
    let command = command.unwrap_or(&RecipesCommands::List {
        all: false,
        json: false,
    });
    match command {
        RecipesCommands::List { all, json } => {
            commands::list(
                &env,
                ListArgs {
                    all: *all,
                    json: *json,
                },
                &mut out,
                &mut err,
            )
            .await
        }
        RecipesCommands::Show {
            reference,
            variant,
            json,
        } => {
            let registry = querymt::plugin::host::PluginRegistry::from_default_config().ok();
            let host = registry.as_ref().map(|registry| RegistryHost { registry });
            commands::show(
                &env,
                reference,
                variant.as_deref(),
                *json,
                host.as_ref().map(|h| h as &dyn super::plan::ProviderLoader),
                &mut out,
            )
            .await
        }
        RecipesCommands::Add { reference, replace } => {
            let mut prompter = StdinPrompter;
            let mut err_io = std::io::stderr();
            let terminal = interactive();
            let mut ask = Ask {
                yes,
                trust_provider: None,
                interactive: terminal,
                io: StepIo {
                    err: &mut err_io,
                    prompter: &mut prompter,
                    downloader: &HfDownloader,
                    progress: terminal.then(terminal_progress_line),
                    pin: None,
                },
                out: &mut out,
            };
            commands::add(&env, reference, *replace, &mut ask, ctrl_c()).await
        }
        RecipesCommands::Pull { reference } => {
            let mut prompter = StdinPrompter;
            let mut err_io = std::io::stderr();
            let terminal = interactive();
            // The registry is only needed for a recipe pinned to a provider build.
            let registry = querymt::plugin::host::PluginRegistry::from_default_config().ok();
            let host = registry.as_ref().map(|registry| RegistryHost { registry });
            let mut ask = Ask {
                yes,
                trust_provider,
                interactive: terminal,
                io: StepIo {
                    err: &mut err_io,
                    prompter: &mut prompter,
                    downloader: &HfDownloader,
                    progress: terminal.then(terminal_progress_line),
                    pin: host.as_ref().map(|host| PinIo {
                        checker: host,
                        fetcher: host,
                    }),
                },
                out: &mut out,
            };
            commands::pull(
                &env,
                reference,
                host.as_ref().map(|h| h as &dyn super::plan::ProviderLoader),
                &mut ask,
                ctrl_c(),
            )
            .await
        }
        RecipesCommands::Remove { id } => commands::remove(&env, id, &mut out),
        RecipesCommands::Export { id, link } => authoring::export(&env, id, *link, &mut out),
        RecipesCommands::Init {
            model,
            options,
            temperature,
            top_p,
            top_k,
            max_tokens,
            id,
            title,
            provider_type,
        } => {
            let mut all = options.clone();
            let mut flag = |key: &str, value: Value| all.push((key.to_string(), value));
            if let Some(t) = temperature {
                flag("temperature", f32_value(*t));
            }
            if let Some(p) = top_p {
                flag("top_p", f32_value(*p));
            }
            if let Some(k) = top_k {
                flag("top_k", Value::from(*k));
            }
            if let Some(m) = max_tokens {
                flag("max_tokens", Value::from(*m));
            }
            authoring::init(
                &InitArgs {
                    model: model.clone(),
                    options: all,
                    id: id.clone(),
                    title: title.clone(),
                    provider_type: provider_type.clone(),
                },
                &mut out,
            )
        }
        RecipesCommands::Pack {
            folder,
            out: out_file,
            name,
            check,
        } => authoring::pack_folder(
            folder,
            &PackArgs {
                name: name.clone(),
                out_file: out_file.clone(),
                check: *check,
            },
            &mut out,
        ),
        RecipesCommands::Update => authoring::update(&env, &mut out).await,
        RecipesCommands::Sources { command } => match command {
            None => authoring::sources_list(&env, &mut out),
            Some(SourcesCommands::Add { name, url }) => {
                authoring::sources_add(&env, name, url, &mut out).await
            }
            Some(SourcesCommands::Remove { name }) => {
                authoring::sources_remove(&env, name, &mut out)
            }
        },
    }
}
