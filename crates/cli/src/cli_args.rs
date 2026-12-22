use crate::utils::parse_kv;
use clap::{Parser, Subcommand};
use clap_complete::Shell;
use querymt::chat::ReasoningEffort;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ToolPolicyState {
    Ask,
    Allow,
    Deny,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ToolConfig {
    pub default: Option<ToolPolicyState>,
    pub tools: Option<HashMap<String, HashMap<String, ToolPolicyState>>>,
}

/// Command line arguments for the LLM CLI
#[derive(Parser, Debug)]
#[clap(
    name = "qmt",
    about = "Interactive CLI interface for chatting with LLM providers",
    version = querymt_utils::CLI_VERSION,
    allow_hyphen_values = true
)]
pub struct CliArgs {
    #[command(subcommand)]
    pub command: Option<Commands>,

    /// The prompt to send to the LLM. If not provided, will enter interactive mode.
    #[arg()]
    pub prompt: Option<String>,

    /// LLM provider name
    #[arg(short = 'p', long = "provider")]
    pub backend: Option<String>,

    /// Model name to use
    #[arg(long)]
    pub model: Option<String>,

    /// System prompt to set context. Can be specified multiple times for multi-part prompts.
    #[arg(short, long, action = clap::ArgAction::Append)]
    pub system: Vec<String>,

    /// API key for the provider
    #[arg(long)]
    pub api_key: Option<String>,

    /// Base URL for the API
    #[arg(long)]
    pub base_url: Option<String>,

    /// Temperature setting (0.0-1.0)
    #[arg(long)]
    pub temperature: Option<f32>,

    #[arg(long)]
    pub top_p: Option<f32>,

    #[arg(long)]
    pub top_k: Option<u32>,

    /// Maximum tokens in the response
    #[arg(long)]
    pub max_tokens: Option<u32>,

    /// Reasoning effort level (none, low, medium, high, max); `none` turns
    /// reasoning off where the provider can
    #[arg(long)]
    pub reasoning_effort: Option<ReasoningEffort>,

    #[arg(long)]
    pub mcp_config: Option<String>,

    /// Custom providers config path
    #[arg(long, global = true)]
    pub provider_config: Option<String>,

    #[arg(short = 'o', value_parser = parse_kv, action = clap::ArgAction::Append)]
    pub options: Vec<(String, Value)>,

    /// Run with a model recipe: a recipe id, an https:// URL, a qmt://recipe/ link or a file
    #[arg(short = 'r', long = "recipe")]
    pub recipe: Option<String>,

    /// Variant of the recipe (or write the id as <id>@<variant>)
    #[arg(long)]
    pub variant: Option<String>,

    /// Do not apply a matching recipe to an explicit llama.cpp model
    #[arg(long)]
    pub no_recipe: bool,

    /// Answer yes to the question before saving or downloading a recipe
    #[arg(short = 'y', long, global = true)]
    pub yes: bool,

    /// Trust the pinned provider build with this digest (sha256:<hex>) without asking; --yes
    /// does not answer that question
    #[arg(long, global = true, value_name = "DIGEST")]
    pub trust_provider: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Manage OAuth authentication
    Auth {
        #[command(subcommand)]
        command: AuthCommands,
    },
    /// Manage secrets and credentials
    Secrets {
        #[command(subcommand)]
        command: SecretsCommands,
    },
    /// Manage QueryMT service authentication
    #[cfg(feature = "service")]
    Service {
        #[command(subcommand)]
        command: ServiceCommands,
    },
    /// List available providers
    Providers,
    /// List available models for providers
    Models,
    /// Get or set the default provider
    Default {
        #[arg()]
        provider: Option<String>,
    },
    /// Create an embedding for the provided text
    Embed {
        /// Document separator that marks the end of document
        #[arg(long, default_value = "\n")]
        separator: Option<String>,
        #[arg(long)]
        encoding_format: Option<String>,
        /// Number of dimensions for the embedding
        #[arg(short, long)]
        dimensions: Option<u32>,
        /// Provider override (e.g. "openai" or "openai:text-embedding-ada-002")
        #[arg(short = 'p', long = "provider")]
        provider: Option<String>,
        /// Model override (e.g. "text-embedding-ada-002")
        #[arg(short = 'm', long = "model")]
        model: Option<String>,
        /// Inline text to embed (otherwise read stdin)
        #[arg()]
        text: Option<String>,
    },
    /// Update provider plugins
    Update,
    /// Model recipes: list, show, add, pull, remove, export, init, pack, update, sources
    Recipes {
        #[command(subcommand)]
        command: Option<RecipesCommands>,
    },
    /// Generate shell completions
    Completion {
        #[arg(value_enum)]
        shell: Shell,
    },
}

#[derive(Subcommand, Debug)]
pub enum AuthCommands {
    /// Login to a provider using OAuth
    Login {
        /// Provider to authenticate with (e.g., "anthropic", "codex", "kimi-code")
        provider: String,
        /// OAuth mode (provider-specific, e.g., "max" or "console" for Anthropic)
        #[arg(long, default_value = "max")]
        mode: String,
    },
    /// Logout from an OAuth provider (remove stored tokens)
    Logout {
        /// Provider to logout from
        provider: String,
    },
    /// Check OAuth authentication status
    Status {
        /// Provider to check (defaults to all supported providers)
        provider: Option<String>,
        /// Skip automatic token refresh (show raw stored status)
        #[arg(long, default_value = "false")]
        no_refresh: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum RecipesCommands {
    /// List saved and catalog recipes
    List {
        /// Also list recipes that do not fit this machine
        #[arg(long)]
        all: bool,
        /// Print a JSON array
        #[arg(long)]
        json: bool,
    },
    /// Show a recipe without saving or downloading it
    Show {
        /// Recipe id, URL, qmt://recipe/ link or file
        reference: String,
        #[arg(long)]
        variant: Option<String>,
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Save a recipe
    Add {
        reference: String,
        /// Replace a different saved recipe with the same id
        #[arg(long)]
        replace: bool,
    },
    /// Save a recipe and download its missing files
    Pull { reference: String },
    /// Delete a saved recipe (downloaded files are kept)
    Remove { id: String },
    /// Print a saved or catalog recipe as TOML, or as a qmt://recipe/ link
    Export {
        id: String,
        #[arg(long)]
        link: bool,
    },
    /// Print a recipe document for a model file and options
    Init {
        /// Model file as hf:<owner>/<repo>:<path>
        model: String,
        #[arg(short = 'o', value_parser = parse_kv, action = clap::ArgAction::Append)]
        options: Vec<(String, Value)>,
        #[arg(long)]
        temperature: Option<f32>,
        #[arg(long)]
        top_p: Option<f32>,
        #[arg(long)]
        top_k: Option<u32>,
        #[arg(long)]
        max_tokens: Option<u32>,
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        title: Option<String>,
        /// Provider type the recipe is for: llama_cpp or a build, llama_cpp+<build>
        #[arg(long = "type", value_name = "PROVIDER_TYPE")]
        provider_type: Option<String>,
    },
    /// Build a catalog from a folder of recipes
    Pack {
        folder: std::path::PathBuf,
        /// Write the catalog to this file instead of stdout
        #[arg(short = 'o', long = "out")]
        out: Option<std::path::PathBuf>,
        /// Catalog name (default: the folder's name)
        #[arg(long)]
        name: Option<String>,
        /// Write nothing; fail when the file differs from what would be built
        #[arg(long)]
        check: bool,
    },
    /// Fetch every catalog now
    Update,
    /// List, add or remove catalog sources
    Sources {
        #[command(subcommand)]
        command: Option<SourcesCommands>,
    },
}

#[derive(Subcommand, Debug)]
pub enum SourcesCommands {
    /// Add a catalog source (fetched first to check it)
    Add { name: String, url: String },
    /// Remove a catalog source
    Remove { name: String },
}

#[cfg(feature = "service")]
#[derive(Subcommand, Debug)]
pub enum ServiceCommands {
    /// Login to QueryMT service using OAuth
    Login {
        /// Prompt for a pasted callback URL/query instead of opening a browser and listening locally
        #[arg(long)]
        manual: bool,
    },
    /// Logout from QueryMT service locally
    Logout,
    /// Check QueryMT service authentication and API status
    Status,
}

#[derive(Subcommand, Debug)]
pub enum SecretsCommands {
    /// Set a secret key/value pair
    Set { key: String, value: String },
    /// Get a secret value by key
    Get { key: String },
    /// Delete a secret key
    Delete { key: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_reasoning_effort_levels() {
        for (value, expected) in [
            ("none", ReasoningEffort::None),
            ("off", ReasoningEffort::None),
            ("low", ReasoningEffort::Low),
            ("medium", ReasoningEffort::Medium),
            ("high", ReasoningEffort::High),
            ("max", ReasoningEffort::Max),
        ] {
            let args = CliArgs::try_parse_from(["qmt", "--reasoning-effort", value])
                .expect("portable reasoning effort should parse");
            assert_eq!(args.reasoning_effort, Some(expected));
        }
    }

    #[test]
    fn rejects_provider_specific_reasoning_effort() {
        let error = CliArgs::try_parse_from(["qmt", "--reasoning-effort", "xhigh"])
            .expect_err("xhigh is provider-specific; portable max should be used");
        assert!(error.to_string().contains("none, low, medium, high, max"));
    }
}
