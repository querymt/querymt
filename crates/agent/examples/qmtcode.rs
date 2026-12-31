//! QMT Code Agent Example
//!
//! Multi-mode agent that can run as ACP stdio server, API server, embedded web dashboard, or mesh node.
//!
//! ## Usage
//!
//! ```bash
//! # ACP stdio mode
//! cargo run --example qmtcode -- --acp
//!
//! # API server mode (ACP WebSocket and SFT export)
//! cargo run --example qmtcode --features api -- --api
//! cargo run --example qmtcode --features api -- --api=0.0.0.0:8080
//!
//! # Embedded QueryMT Desktop web dashboard mode (from the workspace root;
//! # the first build compiles crates/querymt-gpui for wasm32)
//! cargo run --example qmtcode --features dashboard -- --dashboard
//! cargo run --example qmtcode --features dashboard -- --dashboard=0.0.0.0:8080
//!
//! # Mesh mode: LAN plus any previously joined/hosted Iroh meshes
//! cargo run --example qmtcode --features remote -- --mesh
//! cargo run --example qmtcode --features remote -- --mesh=/ip4/0.0.0.0/tcp/0
//! cargo run --example qmtcode --features remote -- --mesh --mesh-no-lan
//!
//! # UDP offload compatibility override (also works with --profile and --mesh-join)
//! cargo run --example qmtcode --features remote -- --mesh --mesh-iroh-gso=false
//! QMT_MESH_IROH_GSO=false cargo run --example qmtcode --features remote -- --mesh
//!
//! # Dashboard mode with mesh enabled
//! cargo run --example qmtcode --features "dashboard remote" -- --dashboard --mesh
//! cargo run --example qmtcode --features "dashboard remote" -- --dashboard --mesh --mesh-no-lan
//!
//! # Internet mesh: host and print a new invite token
//! cargo run --example qmtcode --features "remote" -- --mesh --mesh-invite
//! cargo run --example qmtcode --features "remote" -- --mesh --mesh-invite="My Dev Mesh"
//!
//! # Internet mesh: first-time join via invite token
//! cargo run --example qmtcode --features "remote" -- --mesh-join=qmt://mesh/join/TOKEN
//! # Future runs after joining only need --mesh
//!
//! # Running a built binary with embedded default config
//! ./qmtcode --mesh
//! ```

use clap::{ArgAction, ArgGroup, Parser};
#[cfg(feature = "remote")]
use querymt_agent::agent::remote::RemoteMeshExt as _;
use querymt_agent::global_services::{ServiceCatalog, ServiceRegistry};
use querymt_agent::prelude::*;
use querymt_agent::profiles::{
    DEFAULT_EMBEDDED_PROFILE_KEY, LocalProfileCatalog, ProfileCatalog, ProfileConfigKind,
    ProfileSource, embedded_coder_team_profile_toml, ensure_unique_profile_ids,
    standard_embedded_profile_catalog_builder,
};
#[cfg(any(feature = "api", feature = "dashboard-server"))]
use querymt_agent::server::ServerMode;
use std::path::PathBuf;
use std::sync::Arc;

#[cfg(feature = "api")]
const DEFAULT_SERVER_ADDR: &str = "127.0.0.1:3000";
const DEFAULT_ACP_WS_ADDR: &str = "127.0.0.1:3030";
/// How long teardown (agent, profiles, mesh) may take once serving ended.
/// A process that hangs past its client (an app that quit and closed stdin)
/// is never cleaned up; on Windows it also keeps `qmtcode.exe` locked.
const SHUTDOWN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// How long exporting the last telemetry may take; an unreachable collector
/// would otherwise hold the exit for the exporters' retries.
const TELEMETRY_FLUSH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
/// How long the runtime waits for blocking tasks before the process exits.
const RUNTIME_SHUTDOWN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
#[cfg(feature = "remote")]
const DEFAULT_MESH_ADDR: &str = "/ip4/0.0.0.0/tcp/0";
#[cfg(feature = "remote")]
const DEFAULT_MESH_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);
#[cfg(feature = "remote")]
const DEFAULT_MESH_STREAM_RECONNECT_GRACE: std::time::Duration =
    std::time::Duration::from_secs(120);
#[derive(Debug, Parser)]
#[command(name = "qmtcode")]
#[command(version = querymt_utils::CLI_VERSION)]
#[command(
    about = "Run QueryMT coder agent in ACP mode, API mode, dashboard mode, or as a mesh node"
)]
#[command(
    after_help = "Examples:\n  qmtcode --acp\n  qmtcode --acp-ws\n  qmtcode --acp-ws=0.0.0.0:42069\n  qmtcode --api\n  qmtcode --api=0.0.0.0:8080\n  qmtcode --dashboard\n  qmtcode --dashboard=0.0.0.0:8080\n  qmtcode --mesh\n  qmtcode --mesh=/ip4/0.0.0.0/tcp/9001\n  qmtcode --api --mesh\n  qmtcode --mesh --mesh-invite\n  qmtcode --mesh --mesh-invite=\"My Mesh\"\n  qmtcode --mesh-join=qmt://mesh/join/TOKEN\n  qmtcode --mesh --mesh-peer=/ip4/127.0.0.1/tcp/9001/p2p/PEER_ID\n  qmtcode path/to/config.toml --acp"
)]
#[cfg_attr(
    all(feature = "api", feature = "dashboard-server"),
    command(group(ArgGroup::new("transport").args(["acp", "acp_ws", "api", "dashboard"]).multiple(false)))
)]
#[cfg_attr(
    all(feature = "api", not(feature = "dashboard-server")),
    command(group(ArgGroup::new("transport").args(["acp", "acp_ws", "api"]).multiple(false)))
)]
#[cfg_attr(
    all(not(feature = "api"), feature = "dashboard-server"),
    command(group(ArgGroup::new("transport").args(["acp", "acp_ws", "dashboard"]).multiple(false)))
)]
#[cfg_attr(
    all(not(feature = "api"), not(feature = "dashboard-server")),
    command(group(ArgGroup::new("transport").args(["acp", "acp_ws"]).multiple(false)))
)]
struct Cli {
    /// Path to TOML config.
    ///
    /// If omitted, uses an embedded copy of `examples/confs/single_coder.toml`.
    config_file: Option<PathBuf>,

    /// Directory containing local TOML profiles.
    #[arg(long, value_name = "path", action = ArgAction::Append)]
    profiles_dir: Vec<PathBuf>,

    /// Profile id to load from the local profile catalog.
    #[arg(long, value_name = "id")]
    profile: Option<String>,

    /// List local profiles and exit.
    #[arg(long)]
    list_profiles: bool,

    /// Path to the shared sessions SQLite database.
    ///
    /// Overrides QMT_SESSIONS_DB and the default ~/.qmt/sessions.db runtime path.
    #[arg(long, value_name = "path")]
    db: Option<PathBuf>,

    /// Run as ACP stdio server (for subprocess spawning)
    #[arg(long)]
    acp: bool,

    /// Run as ACP WebSocket server; optionally set bind address
    #[arg(long, value_name = "addr", num_args = 0..=1, default_missing_value = DEFAULT_ACP_WS_ADDR)]
    acp_ws: Option<String>,

    /// Run API server for alternate UIs; optionally set bind address
    #[cfg(feature = "api")]
    #[arg(long, value_name = "addr", num_args = 0..=1, default_missing_value = DEFAULT_SERVER_ADDR)]
    api: Option<String>,

    /// Serve the embedded QueryMT Desktop web UI over same-origin ACP; optionally set bind address
    #[cfg(feature = "dashboard-server")]
    #[arg(long, value_name = "addr", num_args = 0..=1, default_missing_value = DEFAULT_SERVER_ADDR)]
    dashboard: Option<String>,

    /// Enable mesh networking for cross-machine sessions.
    ///
    /// Starts LAN discovery/listening and also reconnects any previously joined
    /// or hosted Iroh meshes persisted in `~/.qmt/mesh_state.json`.
    ///
    /// Optionally specify the LAN multiaddr to listen on
    /// (default: /ip4/0.0.0.0/tcp/0).
    ///
    /// Examples:
    ///   --mesh                          → listen on /ip4/0.0.0.0/tcp/0 (OS-assigned random port)
    ///   --mesh=/ip4/0.0.0.0/tcp/9001   → listen on port 9001
    ///   --mesh=/ip4/0.0.0.0/tcp/0      → OS-assigned random port
    ///
    /// Requires the `remote` cargo feature.
    #[cfg(feature = "remote")]
    #[arg(long, value_name = "addr", num_args = 0..=1, default_missing_value = DEFAULT_MESH_ADDR)]
    mesh: Option<String>,

    /// Disable LAN listen/mDNS when running mesh mode.
    ///
    /// Useful for cloud deployments that should only reconnect hosted/joined
    /// Iroh meshes and must not use mDNS.
    #[cfg(feature = "remote")]
    #[arg(long)]
    mesh_no_lan: bool,

    /// Override iroh actor-endpoint GSO (UDP segmentation offload).
    ///
    /// Precedence: CLI > QMT_MESH_IROH_GSO > config/profile TOML > true.
    /// Set false as a UDP offload compatibility workaround; restart to change it.
    #[cfg(feature = "remote")]
    #[arg(long, env = "QMT_MESH_IROH_GSO", value_name = "true|false", action = ArgAction::Set)]
    mesh_iroh_gso: Option<bool>,

    /// Create and print a signed mesh invite token, then host that Iroh mesh.
    ///
    /// Requires --mesh. The invite is signed with the node's ed25519 identity
    /// keypair (~/.qmt/mesh_identity.key). Optionally specify a human-readable
    /// mesh name.
    ///
    /// Examples:
    ///   --mesh --mesh-invite                    → generate invite, print, start
    ///   --mesh --mesh-invite="My Agent Mesh"    → with a name
    #[cfg(feature = "remote")]
    #[arg(long, value_name = "name", num_args = 0..=1, default_missing_value = "")]
    mesh_invite: Option<String>,

    /// Time-to-live for invite tokens. Default: 24h.
    ///
    /// Examples: 1h, 7d, 30m, none (no expiry)
    #[cfg(feature = "remote")]
    #[arg(long, value_name = "duration", default_value = "24h")]
    invite_ttl: Option<String>,

    /// Maximum number of uses for invite tokens. Default: 1 (single-use).
    ///
    /// Set to 0 for unlimited uses.
    #[cfg(feature = "remote")]
    #[arg(long, value_name = "n", default_value = "1")]
    invite_uses: Option<u32>,

    /// Join an existing mesh using an invite token.
    ///
    /// This is the first-join path. After a successful join, future runs only
    /// need `--mesh`, which reloads stored memberships automatically.
    ///
    /// Examples:
    ///   --mesh-join=qmt://mesh/join/eyJpbnZ...
    ///   --mesh-join=eyJpbnZ...
    #[cfg(feature = "remote")]
    #[arg(long, value_name = "token")]
    mesh_join: Option<String>,

    /// Dial a static mesh peer at startup (repeatable). Implies --mesh.
    ///
    /// The address must include the peer id (`/p2p/<peer_id>`), which the remote
    /// node prints as `peer_id=` at startup. Combined with `[[mesh.peers]]` from
    /// the config. Useful for reaching a node through an SSH port forward.
    ///
    /// Example:
    ///   --mesh-peer=/ip4/127.0.0.1/tcp/9001/p2p/12D3KooW...
    #[cfg(feature = "remote")]
    #[arg(
        long,
        value_name = "multiaddr",
        action = ArgAction::Append,
        conflicts_with = "mesh_join"
    )]
    mesh_peer: Vec<String>,

    /// Access for peers on a private-network LAN connection that have no saved grant.
    ///
    /// Precedence: CLI > QMT_MESH_LAN_ACCESS > `[mesh] lan_access` > none.
    /// `full` shares sessions, files, the unsandboxed shell and all models with
    /// any such peer; use it only on networks you trust. A per-peer grant saved
    /// over ACP always takes precedence.
    #[cfg(feature = "remote")]
    #[arg(long, env = "QMT_MESH_LAN_ACCESS", value_name = "none|full", value_parser = ["none", "full"])]
    mesh_lan_access: Option<String>,

    /// Sign a trust-scope membership token for PEER_ID with this node's identity
    /// key, print it, and exit. Requires --mesh-trust-scope.
    ///
    /// Hosts that list this node's peer ID as the scope `authority` in
    /// `[[mesh.trust]]` give the token holder that scope's access. The authority
    /// does not need to be online, and no internet access is required.
    #[cfg(feature = "remote")]
    #[arg(long, value_name = "peer_id", requires = "mesh_trust_scope")]
    mesh_trust_issue: Option<String>,

    /// Trust scope name for --mesh-trust-issue.
    #[cfg(feature = "remote")]
    #[arg(long, value_name = "name")]
    mesh_trust_scope: Option<String>,

    /// Lifetime of an issued trust token. Default: 30d. Use `none` for no expiry.
    ///
    /// Expiry is the only way to revoke a token other than removing the scope
    /// or saving a per-peer grant on the host.
    #[cfg(feature = "remote")]
    #[arg(long, value_name = "duration", default_value = "30d")]
    mesh_trust_ttl: String,
}

/// Host defaults from `[mesh]` (`lan_access`, `[[mesh.trust]]`), with the CLI
/// LAN override applied.
#[cfg(feature = "remote")]
fn mesh_access(
    config: &Config,
    lan_override: Option<&str>,
) -> querymt_remote::peer_access::MeshAccessConfig {
    use querymt_remote::peer_access::PeerGrant;
    let mesh = match config {
        Config::Single(config) => &config.mesh,
        Config::Multi(config) => &config.mesh,
    };
    let mut access = mesh.access_config();
    match lan_override {
        Some("full") => access.lan = PeerGrant::Full,
        Some("none") => access.lan = PeerGrant::None,
        _ => {}
    }
    access
}

/// Issue a trust-scope token signed by this node's identity.
#[cfg(feature = "remote")]
fn issue_trust_token(cli: &Cli, peer: &str) -> anyhow::Result<()> {
    let scope = cli
        .mesh_trust_scope
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("--mesh-trust-issue requires --mesh-trust-scope"))?;
    let ttl = match cli.mesh_trust_ttl.trim() {
        "none" | "never" | "0" => None,
        ttl => Some(
            querymt_agent::agent::remote::invite::parse_duration_secs(ttl)
                .ok_or_else(|| anyhow::anyhow!("invalid --mesh-trust-ttl '{ttl}'"))?,
        ),
    };
    let identity = querymt_agent::agent::remote::identity::load_or_generate_keypair(None)?;
    let token =
        querymt_remote::peer_access::defaults::issue_trust_token(&identity, scope, peer, ttl)?;
    let authority = identity.public().to_peer_id();
    let expiry = ttl.map_or_else(
        || "no expiry".to_string(),
        |secs| {
            format!(
                "expires in {}",
                querymt_agent::agent::remote::invite::format_duration_human(secs)
            )
        },
    );
    eprintln!("Trust token for {peer} in scope '{scope}' ({expiry}).");
    eprintln!("Hosts trust it with:\n");
    eprintln!(
        "  [[mesh.trust]]\n  name = \"{scope}\"\n  authority = \"{authority}\"\n  access = \"full\"  # or a custom grant\n"
    );
    eprintln!("The member adds the token to the same entry:\n");
    println!("{token}");
    Ok(())
}

/// Peers declared in `[[mesh.peers]]` of the loaded config.
#[cfg(feature = "remote")]
fn mesh_peers(config: &Config) -> Vec<String> {
    let peers = match config {
        Config::Single(config) => &config.mesh.peers,
        Config::Multi(config) => &config.mesh.peers,
    };
    peers.iter().map(|peer| peer.addr.clone()).collect()
}

/// Merge CLI and TOML static peers (CLI first, duplicates removed) and require
/// every address to carry a `/p2p/<peer_id>` component.
#[cfg(feature = "remote")]
fn merge_mesh_peers(cli_peers: &[String], toml_peers: &[String]) -> anyhow::Result<Vec<String>> {
    let mut merged: Vec<String> = Vec::new();
    for addr in cli_peers.iter().chain(toml_peers) {
        let addr = addr.trim();
        let parsed: libp2p::Multiaddr = addr
            .parse()
            .map_err(|e| anyhow::anyhow!("invalid mesh peer address '{addr}': {e}"))?;
        anyhow::ensure!(
            parsed
                .iter()
                .any(|p| matches!(p, libp2p::multiaddr::Protocol::P2p(_))),
            "mesh peer '{addr}' must include /p2p/<peer_id> (the remote prints it as peer_id= at startup)"
        );
        if !merged.iter().any(|existing| existing == addr) {
            merged.push(addr.to_string());
        }
    }
    Ok(merged)
}

/// Profile id under which an explicit config path is registered.
const CONFIG_FILE_PROFILE_ID: &str = "config-file";

fn qmtcode_profile_catalog(
    profiles_dirs: &[PathBuf],
    config_file: Option<&std::path::Path>,
) -> anyhow::Result<LocalProfileCatalog> {
    let catalog = qmtcode_profile_catalog_with_user_dir(profiles_dirs, None)?;
    // An explicit config is just another profile, so its sessions get a persisted
    // binding and the profiles in ~/.qmt/profiles stay selectable.
    Ok(match config_file {
        Some(path) => catalog.with_explicit_profile_file(CONFIG_FILE_PROFILE_ID, path),
        None => catalog,
    })
}

fn qmtcode_profile_catalog_with_user_dir(
    profiles_dirs: &[PathBuf],
    user_profiles_dir: Option<PathBuf>,
) -> anyhow::Result<LocalProfileCatalog> {
    // qmtcode also offers the `coder-team` example profile (the mobile catalog,
    // which shares the standard builder, does not).
    let mut builder = standard_embedded_profile_catalog_builder()?
        .embedded_profile_toml(embedded_coder_team_profile_toml()?)?;

    // ~/.qmt/profiles is the conventional user-local profile directory; missing dirs are ignored.
    builder = match user_profiles_dir {
        Some(dir) => builder.default_user_dir(dir),
        None => builder.include_default_user_dir(true),
    };

    for dir in profiles_dirs {
        builder = builder.local_dir(dir.clone());
    }

    Ok(builder.build())
}

#[cfg(feature = "remote")]
fn configure_mesh_iroh_gso(mut config: Config, override_value: Option<bool>) -> (Config, bool) {
    let mesh = match &mut config {
        Config::Single(config) => &mut config.mesh,
        Config::Multi(config) => &mut config.mesh,
    };
    mesh.iroh_gso = override_value.unwrap_or(mesh.iroh_gso);
    let iroh_gso = mesh.iroh_gso;
    (config, iroh_gso)
}

#[cfg(feature = "remote")]
fn mesh_dns(config: &Config) -> Option<querymt_remote::IrohDnsConfig> {
    match config {
        Config::Single(config) => config.mesh.iroh_dns.clone(),
        Config::Multi(config) => config.mesh.iroh_dns.clone(),
    }
}

// Keep the process-wide endpoint settings consistent across profile switches/reloads.
#[cfg(feature = "remote")]
struct MeshGsoProfileCatalog {
    inner: LocalProfileCatalog,
    iroh_gso: bool,
    iroh_dns: Option<querymt_remote::IrohDnsConfig>,
}

#[cfg(feature = "remote")]
#[async_trait::async_trait]
impl ProfileCatalog for MeshGsoProfileCatalog {
    async fn list_profiles(&self) -> anyhow::Result<Vec<querymt_agent::profiles::ProfileMetadata>> {
        self.inner.list_profiles().await
    }

    async fn load_profile(
        &self,
        id: &str,
    ) -> anyhow::Result<querymt_agent::profiles::ProfileDocument> {
        let mut document = self.inner.load_profile(id).await?;
        let (mut config, _) = configure_mesh_iroh_gso(document.config, Some(self.iroh_gso));
        match &mut config {
            Config::Single(config) => config.mesh.iroh_dns = self.iroh_dns.clone(),
            Config::Multi(config) => config.mesh.iroh_dns = self.iroh_dns.clone(),
        }
        document.config = config;
        Ok(document)
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        self.inner.watch_roots()
    }
}

fn validate_profile_args(cli: &Cli) -> anyhow::Result<()> {
    if cli.config_file.is_some() && cli.profile.is_some() {
        anyhow::bail!("--profile cannot be used with explicit config path");
    }
    Ok(())
}

fn selected_profile_id(cli: &Cli) -> &str {
    if cli.config_file.is_some() {
        return CONFIG_FILE_PROFILE_ID;
    }
    cli.profile
        .as_deref()
        .unwrap_or(DEFAULT_EMBEDDED_PROFILE_KEY)
}

fn profile_kind_label(kind: Option<ProfileConfigKind>) -> &'static str {
    match kind {
        Some(ProfileConfigKind::Single) => "single",
        Some(ProfileConfigKind::Quorum) => "quorum",
        None => "unknown",
    }
}

fn profile_source_label(source: &ProfileSource) -> String {
    match source {
        ProfileSource::Embedded { key } | ProfileSource::EmbeddedToml { key } => {
            format!("embedded:{key}")
        }
        ProfileSource::LocalPath { path } => format!("local:{}", path.display()),
    }
}

const PROFILE_LIST_HEADERS: [&str; 5] = ["ID", "Name", "Kind", "Source", "Tags"];
const PROFILE_LIST_CAPS: [usize; 5] = [24, 28, 8, 64, 40];

fn truncate_cell(value: &str, max_chars: usize) -> String {
    let char_count = value.chars().count();
    if char_count <= max_chars {
        return value.to_string();
    }

    if max_chars <= 3 {
        return ".".repeat(max_chars);
    }

    let prefix: String = value.chars().take(max_chars - 3).collect();
    format!("{prefix}...")
}

fn padded_cell(value: &str, width: usize) -> String {
    format!("{value:<width$}")
}

fn compact_table(headers: &[&str], rows: &[Vec<String>], caps: &[usize]) -> String {
    let truncated_rows: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            row.iter()
                .zip(caps.iter())
                .map(|(value, cap)| truncate_cell(value, *cap))
                .collect()
        })
        .collect();

    let widths: Vec<usize> = headers
        .iter()
        .enumerate()
        .map(|(column, header)| {
            let row_width = truncated_rows
                .iter()
                .filter_map(|row| row.get(column))
                .map(|value| value.chars().count())
                .max()
                .unwrap_or(0);
            header.chars().count().max(row_width).min(caps[column])
        })
        .collect();

    let format_row = |cells: Vec<String>| -> String {
        cells
            .into_iter()
            .enumerate()
            .map(|(column, value)| {
                if column + 1 == widths.len() {
                    value
                } else {
                    format!("{}  ", padded_cell(&value, widths[column]))
                }
            })
            .collect::<String>()
            .trim_end()
            .to_string()
    };

    let mut lines = vec![format_row(
        headers.iter().map(|header| header.to_string()).collect(),
    )];
    lines.extend(truncated_rows.into_iter().map(format_row));
    lines.join("\n")
}

fn format_profile_list(profiles: &[querymt_agent::profiles::ProfileMetadata]) -> String {
    let rows: Vec<Vec<String>> = profiles
        .iter()
        .map(|profile| {
            vec![
                profile.id.clone(),
                profile.name.clone(),
                profile_kind_label(profile.config_kind).to_string(),
                profile_source_label(&profile.source),
                profile.tags.join(", "),
            ]
        })
        .collect();

    compact_table(&PROFILE_LIST_HEADERS, &rows, &PROFILE_LIST_CAPS)
}

/// Register the standard mesh actors (RemoteNodeManager, ProviderHostActor)
/// on a bootstrapped mesh using scoped DHT names.
#[cfg(feature = "remote")]
async fn register_mesh_actors(
    runner: &querymt_agent::prelude::AgentRunner,
    mesh: &querymt_agent::agent::remote::MeshHandle,
) {
    runner.handle().set_mesh(mesh.clone());
    if let Err(e) = runner.handle().ensure_mesh_published(None).await {
        eprintln!("Warning: failed to publish mesh actors: {e}");
    }
}

#[cfg(feature = "remote")]
fn load_stored_iroh_scopes() -> anyhow::Result<Vec<querymt_agent::agent::remote::IrohMeshConfig>> {
    use querymt_agent::agent::remote::IrohMeshConfig;
    use querymt_agent::agent::remote::mesh_state::{MeshStateStore, default_mesh_state_path};

    let path = default_mesh_state_path()?;
    let store = MeshStateStore::shared(&path)?;
    Ok(store
        .read()
        .active_mesh_ids()
        .into_iter()
        .map(|mesh_id| IrohMeshConfig {
            mesh_id,
            invite: None,
            name: None,
        })
        .collect())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let hf_download_config = querymt_provider_common::configure_hf_download_concurrency();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(run(hf_download_config));
    // Dropping the runtime would wait for every blocking task without limit.
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
    result
}

async fn run(
    hf_download_config: querymt_provider_common::HfDownloadConcurrencyConfig,
) -> Result<(), Box<dyn std::error::Error>> {
    querymt_provider_common::log_hf_download_concurrency(&hf_download_config);
    let cli = Cli::parse();
    let is_acp = cli.acp;
    let is_acp_ws = cli.acp_ws.is_some();
    #[cfg(feature = "api")]
    let is_api = cli.api.is_some();
    #[cfg(not(feature = "api"))]
    let is_api = false;
    #[cfg(feature = "dashboard-server")]
    let is_dashboard = cli.dashboard.is_some();
    #[cfg(not(feature = "dashboard-server"))]
    let is_dashboard = false;
    #[cfg(feature = "remote")]
    let has_mesh_join = cli.mesh_join.is_some();
    #[cfg(not(feature = "remote"))]
    let has_mesh_join = false;

    // --mesh-invite implies --mesh (iroh host mode).
    #[cfg(feature = "remote")]
    let has_mesh_invite = cli.mesh_invite.is_some();
    #[cfg(not(feature = "remote"))]
    let has_mesh_invite = false;

    #[cfg(feature = "remote")]
    let has_mesh =
        cli.mesh.is_some() || has_mesh_join || has_mesh_invite || !cli.mesh_peer.is_empty();
    #[cfg(not(feature = "remote"))]
    let has_mesh = has_mesh_join || has_mesh_invite;

    validate_profile_args(&cli)?;

    #[cfg(feature = "remote")]
    if let Some(peer) = cli.mesh_trust_issue.as_deref() {
        issue_trust_token(&cli, peer)?;
        return Ok(());
    }

    let profile_catalog = qmtcode_profile_catalog(&cli.profiles_dir, cli.config_file.as_deref())?;
    if cli.list_profiles {
        let profiles = profile_catalog.list_profiles().await?;
        ensure_unique_profile_ids(&profiles)?;
        println!("{}", format_profile_list(&profiles));
        return Ok(());
    }

    if !is_acp && !is_acp_ws && !is_api && !is_dashboard && !has_mesh {
        return Err(
            "No mode selected. Use --acp, --acp-ws, --api, --dashboard, --mesh, or --mesh-join."
                .into(),
        );
    }

    // Setup telemetry: ACP mode writes console logs to stderr (stdout is
    // reserved for JSON-RPC); dashboard/mesh modes use stdout.
    // OTLP export (traces + logs over gRPC) is active in all modes.
    querymt_utils::telemetry::setup_telemetry("qmtcode", querymt_utils::BUILD_VERSION, is_acp);

    #[cfg(target_os = "linux")]
    if let Err(error) = querymt_utils::secret_store::SecretStore::new_async().await {
        log::warn!("Credential storage unavailable: {error}");
    }

    let shared_infra = AgentInfra::shared_with_db_path(cli.db.clone()).await?;
    let result = ServiceCatalog::new(vec![querymt_agent::session_title::registration()])?
        .run(
            &shared_infra,
            SHUTDOWN_TIMEOUT,
            ServingState::default(),
            async |services, state| {
                serve(
                    &cli,
                    profile_catalog,
                    &shared_infra,
                    services,
                    state,
                    is_api,
                    is_dashboard,
                )
                .await
            },
            ServingState::shutdown,
        )
        .await;
    querymt_utils::telemetry::flush_telemetry_within(TELEMETRY_FLUSH_TIMEOUT);
    result
}

#[derive(Default)]
struct ServingState {
    runner: Option<AgentRunner>,
    #[cfg(feature = "remote")]
    mesh: Option<querymt_agent::agent::remote::MeshRuntimeHandle>,
}

impl ServingState {
    async fn shutdown(self) {
        if let Some(runner) = self.runner {
            runner.shutdown().await;
        }
        #[cfg(feature = "remote")]
        if let Some(runtime) = self.mesh {
            runtime.shutdown().await;
        }
    }
}

#[cfg_attr(
    feature = "remote",
    expect(
        clippy::excessive_nesting,
        reason = "baseline debt; split, do not copy"
    )
)]
async fn serve(
    cli: &Cli,
    profile_catalog: LocalProfileCatalog,
    shared_infra: &AgentInfra,
    services: ServiceRegistry,
    state: &mut ServingState,
    is_api: bool,
    is_dashboard: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(feature = "remote")]
    let mesh_iroh_gso;
    #[cfg(feature = "remote")]
    let mesh_iroh_dns;
    #[cfg(feature = "remote")]
    let mesh_toml_peers;
    #[cfg(feature = "remote")]
    let mesh_access_config;

    let runner = {
        let selected_profile = selected_profile_id(cli).to_string();
        if let Some(config_path) = &cli.config_file {
            eprintln!(
                "Loading agent from: {} (profile '{selected_profile}'; other profiles stay available)",
                config_path.display()
            );
        } else {
            eprintln!("Loading agent from profile: {selected_profile}");
        }
        #[cfg(feature = "remote")]
        let profile_catalog = {
            let document = profile_catalog.load_profile(&selected_profile).await?;
            let (config, gso) = configure_mesh_iroh_gso(document.config, cli.mesh_iroh_gso);
            mesh_iroh_gso = gso;
            mesh_iroh_dns = mesh_dns(&config);
            mesh_toml_peers = mesh_peers(&config);
            mesh_access_config = mesh_access(&config, cli.mesh_lan_access.as_deref());
            MeshGsoProfileCatalog {
                inner: profile_catalog,
                iroh_gso: gso,
                iroh_dns: mesh_iroh_dns.clone(),
            }
        };
        let catalog: Arc<dyn ProfileCatalog> = Arc::new(profile_catalog);
        let profiles = AgentProfiles::new_with_global_services(
            catalog,
            selected_profile,
            shared_infra.clone(),
            services,
        );
        let runtime = profiles.active_runtime().await?;
        AgentRunner::new(runtime.agent().clone()).with_profiles(profiles)
    };

    eprintln!("Agent loaded successfully!\n");

    let runner = state.runner.insert(runner);

    // ── Phase 6: Mesh Bootstrap ───────────────────────────────────────────────
    //
    // Simplified mesh modes:
    //   1. --mesh: LAN + any stored Iroh memberships
    //   2. --mesh --mesh-invite: same as --mesh, plus create/print a new invite
    //   3. --mesh-join=TOKEN: first-time join via invite token
    //
    // After a successful --mesh-join, future runs only need --mesh.

    // ── Mode 3: Join via invite token ─────────────────────────────────────────
    #[cfg(feature = "remote")]
    if let Some(ref token) = cli.mesh_join {
        use querymt_agent::agent::remote::invite::SignedInviteGrant;
        use querymt_agent::mesh_access::join_mesh_via_invite_with_dns;

        let invite =
            SignedInviteGrant::decode(token).map_err(|e| format!("Invalid invite token: {e}"))?;
        invite
            .verify()
            .map_err(|e| format!("Invite verification failed: {e}"))?;

        eprintln!(
            "Joining mesh{} via inviter {}...",
            invite
                .grant
                .mesh_name
                .as_ref()
                .map(|n| format!(" \"{}\"", n))
                .unwrap_or_default(),
            invite.grant.inviter_peer_id
        );

        match join_mesh_via_invite_with_dns(&invite, None, mesh_iroh_gso, mesh_iroh_dns.clone())
            .await
        {
            Ok(runtime) => {
                let mesh = runtime.as_mesh_handle().clone();
                eprintln!("Joined mesh: peer_id={}", mesh.peer_id());
                register_mesh_actors(runner, &mesh).await;
                runner.handle().set_mesh(mesh.clone());
                runner.set_profiles_mesh(mesh).await;
                state.mesh = Some(runtime);
            }
            Err(e) => {
                eprintln!("Warning: mesh join failed: {}", e);
                eprintln!("Continuing without mesh networking...");
            }
        }
    }

    #[cfg(feature = "remote")]
    let effective_mesh = cli.mesh.clone().or_else(|| {
        if cli.mesh_invite.is_some() || !cli.mesh_peer.is_empty() {
            Some(DEFAULT_MESH_ADDR.to_string())
        } else {
            None
        }
    });

    #[cfg(feature = "remote")]
    if let Some(ref mesh_addr) = effective_mesh
        && cli.mesh_join.is_none()
    {
        use querymt_agent::agent::remote::{
            IrohMeshConfig, LanDiscovery, LanMeshConfig, MeshRuntimeConfig,
        };
        use querymt_agent::mesh_access::bootstrap_mesh_runtime;

        let mut iroh_scopes = load_stored_iroh_scopes()?;
        if cli.mesh_invite.is_some() && iroh_scopes.is_empty() {
            let identity = querymt_agent::agent::remote::identity::load_or_generate_keypair(None)?;
            let host_peer_id = identity.public().to_peer_id().to_string();
            let mesh_name = cli.mesh_invite.as_ref().and_then(|name| {
                if name.is_empty() {
                    None
                } else {
                    Some(name.as_str())
                }
            });
            iroh_scopes.push(IrohMeshConfig {
                mesh_id: querymt_agent::agent::remote::invite::mesh_id_for(
                    &host_peer_id,
                    mesh_name,
                ),
                invite: None,
                name: cli.mesh_invite.clone().filter(|name| !name.is_empty()),
            });
        }

        let runtime_config = MeshRuntimeConfig {
            enabled: true,
            lan: if cli.mesh_no_lan {
                None
            } else {
                Some(LanMeshConfig {
                    listen: Some(mesh_addr.clone()),
                    discovery: LanDiscovery::Mdns,
                    directory: querymt_agent::agent::remote::DirectoryMode::default(),
                })
            },
            iroh_enabled: true,
            iroh_gso: mesh_iroh_gso,
            iroh_dns: mesh_iroh_dns.clone(),
            iroh_scopes,
            identity_file: None,
            request_timeout: DEFAULT_MESH_REQUEST_TIMEOUT,
            stream_reconnect_grace: DEFAULT_MESH_STREAM_RECONNECT_GRACE,
            node_name: None,
            peers: merge_mesh_peers(&cli.mesh_peer, &mesh_toml_peers)?,
            auto_fallback: false,
            access: mesh_access_config.clone(),
        };

        match bootstrap_mesh_runtime(&runtime_config).await {
            Ok(runtime) => {
                let mesh = runtime.as_mesh_handle().clone();
                eprintln!("Kameo mesh bootstrapped: peer_id={}", mesh.peer_id());
                if runtime_config.lan.is_some() {
                    eprintln!("Mesh listening on: {}", mesh_addr);
                }
                match (
                    runtime_config.lan.is_some(),
                    runtime_config.iroh_scopes.is_empty(),
                ) {
                    (true, true) => eprintln!("Mesh transports: LAN"),
                    (true, false) => eprintln!(
                        "Mesh transports: LAN + {} stored/hosted Iroh scope(s)",
                        runtime_config.iroh_scopes.len()
                    ),
                    (false, false) => eprintln!(
                        "Mesh transports: Iroh ({} stored/hosted scope(s))",
                        runtime_config.iroh_scopes.len()
                    ),
                    (false, true) => eprintln!("Mesh transports: none"),
                }
                if !runtime_config.peers.is_empty() {
                    eprintln!("Mesh static peers: {}", runtime_config.peers.join(", "));
                }
                match &runtime_config.access.lan {
                    querymt_remote::peer_access::PeerGrant::None => eprintln!(
                        "Mesh LAN access: none (grant peers over ACP, or use --mesh-lan-access=full on a trusted network)"
                    ),
                    querymt_remote::peer_access::PeerGrant::Full => eprintln!(
                        "Mesh LAN access: FULL for private-network peers without a saved grant"
                    ),
                    _ => eprintln!("Mesh LAN access: custom default for private-network peers"),
                }
                for scope in &runtime_config.access.trust {
                    eprintln!(
                        "Mesh trust scope '{}' (authority {}){}",
                        scope.name,
                        scope.authority,
                        if scope.token.is_some() {
                            ", presenting a token"
                        } else {
                            ""
                        }
                    );
                }

                if let Some(name) = &cli.mesh_invite {
                    let mesh_name = if name.is_empty() {
                        None
                    } else {
                        Some(name.clone())
                    };
                    let ttl_secs = cli
                        .invite_ttl
                        .as_deref()
                        .and_then(querymt_agent::agent::remote::invite::parse_duration_secs);
                    let max_uses = cli.invite_uses;

                    match mesh.create_invite(mesh_name, ttl_secs, max_uses, false) {
                        Ok(invite) => {
                            let ttl_label = match ttl_secs {
                                Some(s) => {
                                    querymt_agent::agent::remote::invite::format_duration_human(s)
                                }
                                None => "no expiry".to_string(),
                            };
                            let uses_label = match max_uses {
                                Some(0) | None if max_uses == Some(0) => "unlimited".to_string(),
                                Some(1) => "single-use".to_string(),
                                Some(n) => format!("{n} uses"),
                                None => "single-use".to_string(),
                            };
                            let url = invite.to_url();

                            eprintln!();
                            eprintln!("────────────────────────────────────────────");
                            eprintln!("Mesh invite ({uses_label}, expires in {ttl_label}):");
                            eprintln!();
                            eprintln!("  {url}");
                            eprintln!();
                            if let Some(qr) =
                                querymt_agent::agent::remote::qr::render_to_terminal(&url)
                            {
                                for line in qr.lines() {
                                    eprintln!("  {line}");
                                }
                                eprintln!();
                            }
                            eprintln!("────────────────────────────────────────────");
                            eprintln!();
                        }
                        Err(e) => {
                            eprintln!("Warning: failed to create invite: {e}");
                        }
                    }
                }

                register_mesh_actors(runner, &mesh).await;
                runner.handle().set_mesh(mesh.clone());
                runner.set_profiles_mesh(mesh).await;
                state.mesh = Some(runtime);
            }
            Err(e) => {
                eprintln!("Warning: mesh bootstrap failed: {}", e);
                eprintln!("Continuing without mesh networking...");
            }
        }
    }

    if cli.acp {
        eprintln!("Starting ACP stdio server...");
        runner.acp("stdio").await?;
    } else if let Some(addr) = cli.acp_ws.as_deref() {
        log::info!("Starting ACP WebSocket server at ws://{addr}/acp/ws...");
        let transport = format!("ws://{addr}");
        runner.acp(&transport).await?;
    } else if is_api {
        #[cfg(feature = "api")]
        {
            let addr = cli.api.as_deref().unwrap_or(DEFAULT_SERVER_ADDR);
            eprintln!("Starting API server at http://{}", addr);
            runner.server().run(addr, ServerMode::Api).await?;
        }
        #[cfg(not(feature = "api"))]
        {
            return Err("--api requires the `api` feature.".into());
        }
    } else if is_dashboard {
        #[cfg(feature = "dashboard-server")]
        {
            let addr = cli.dashboard.as_deref().unwrap_or(DEFAULT_SERVER_ADDR);
            #[cfg(not(feature = "dashboard"))]
            eprintln!(
                "Warning: built without the `dashboard` feature; the page only says the \
                 web UI is not embedded (ACP at /acp/ws works)."
            );
            eprintln!("Starting dashboard at http://{}", addr);
            runner.server().run(addr, ServerMode::Dashboard).await?;
        }
        #[cfg(not(feature = "dashboard-server"))]
        {
            return Err("--dashboard requires the `dashboard` feature.".into());
        }
    } else {
        eprintln!("Mesh node running. Press Ctrl+C to stop.");
        tokio::signal::ctrl_c().await?;
        eprintln!("Received Ctrl+C, shutting down mesh node...");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn profile_args_reject_explicit_config_and_profile() {
        let cli = Cli::try_parse_from(["qmtcode", "agent.toml", "--profile", "default"])
            .expect("CLI args should parse");

        let err = validate_profile_args(&cli).expect_err("combination should be rejected");
        assert!(
            err.to_string()
                .contains("--profile cannot be used with explicit config path")
        );
    }

    #[test]
    fn profile_list_format_includes_required_columns() {
        let output = format_profile_list(&[querymt_agent::profiles::ProfileMetadata {
            id: "default".to_string(),
            name: "Default".to_string(),
            description: None,
            tags: vec!["coding".to_string(), "planner".to_string()],
            source: ProfileSource::EmbeddedToml {
                key: "default".to_string(),
            },
            config_kind: Some(ProfileConfigKind::Single),
            fingerprint: None,
        }]);

        let header = output.lines().next().expect("header line");
        assert!(header.contains("ID"));
        assert!(header.contains("Name"));
        assert!(header.contains("Kind"));
        assert!(header.contains("Source"));
        assert!(header.contains("Tags"));
        assert!(!output.contains('\t'));
    }

    #[test]
    fn profile_list_format_aligns_rows_and_spaces_tags() {
        let output = format_profile_list(&[
            querymt_agent::profiles::ProfileMetadata {
                id: "default".to_string(),
                name: "Default".to_string(),
                description: None,
                tags: Vec::new(),
                source: ProfileSource::EmbeddedToml {
                    key: "default".to_string(),
                },
                config_kind: Some(ProfileConfigKind::Single),
                fingerprint: None,
            },
            querymt_agent::profiles::ProfileMetadata {
                id: "coder-delegate".to_string(),
                name: "Coder Delegate".to_string(),
                description: None,
                tags: vec!["coding".to_string(), "planner".to_string()],
                source: ProfileSource::LocalPath {
                    path: PathBuf::from("/home/me/.qmt/profiles/coder.toml"),
                },
                config_kind: Some(ProfileConfigKind::Quorum),
                fingerprint: None,
            },
        ]);

        assert_eq!(
            output,
            "ID              Name            Kind    Source                                   Tags\n\
             default         Default         single  embedded:default\n\
             coder-delegate  Coder Delegate  quorum  local:/home/me/.qmt/profiles/coder.toml  coding, planner"
        );
    }

    #[test]
    fn profile_list_format_truncates_wide_cells() {
        let output = format_profile_list(&[querymt_agent::profiles::ProfileMetadata {
            id: "profile-id-that-is-far-too-wide-for-the-list".to_string(),
            name: "Profile name that is also far too wide for the list".to_string(),
            description: None,
            tags: vec!["tag".repeat(20)],
            source: ProfileSource::LocalPath {
                path: PathBuf::from(format!("/{}", "very-long-segment/".repeat(8))),
            },
            config_kind: Some(ProfileConfigKind::Single),
            fingerprint: None,
        }]);

        let row = output.lines().nth(1).expect("profile row");
        assert!(row.contains("..."));
        assert!(row.len() <= 24 + 28 + 8 + 64 + 40 + (4 * 2));
    }

    #[tokio::test]
    async fn qmtcode_catalog_uses_inline_embedded_default() {
        let temp = tempfile::tempdir().expect("temp dir");
        let missing_user_dir = temp.path().join("missing");
        let catalog = qmtcode_profile_catalog_with_user_dir(&[], Some(missing_user_dir))
            .expect("catalog should build");
        let profiles = catalog.list_profiles().await.expect("profiles should list");

        assert_eq!(profiles.len(), 3);
        assert!(profiles.iter().any(|profile| profile.id == "coder-team"));
        let default = profiles
            .iter()
            .find(|profile| profile.id == DEFAULT_EMBEDDED_PROFILE_KEY)
            .expect("default profile should be listed");
        assert_eq!(default.name, "Default");
        assert_eq!(default.tags, vec!["coding", "single-agent"]);
        assert_eq!(default.config_kind, Some(ProfileConfigKind::Single));
        assert!(matches!(default.source, ProfileSource::EmbeddedToml { .. }));

        let document = catalog
            .load_profile(DEFAULT_EMBEDDED_PROFILE_KEY)
            .await
            .expect("inline embedded profile should load");
        assert!(matches!(document.config, Config::Single(_)));
    }

    #[tokio::test]
    async fn qmtcode_catalog_lists_and_loads_coder_delegate() {
        let temp = tempfile::tempdir().expect("temp dir");
        let missing_user_dir = temp.path().join("missing");
        let catalog = qmtcode_profile_catalog_with_user_dir(&[], Some(missing_user_dir))
            .expect("catalog should build");
        let profiles = catalog.list_profiles().await.expect("profiles should list");
        let coder_delegate = profiles
            .iter()
            .find(|profile| profile.id == "coder-delegate")
            .expect("coder delegate profile should be listed");

        assert_eq!(coder_delegate.name, "Coder Delegate");
        assert_eq!(
            coder_delegate.description.as_deref(),
            Some("Multi-agent coder profile with planner, coder, and explorer delegates")
        );
        assert_eq!(
            coder_delegate.tags,
            vec!["coding", "delegation", "multi-agent"]
        );
        assert_eq!(coder_delegate.config_kind, Some(ProfileConfigKind::Single));

        let document = catalog
            .load_profile("coder-delegate")
            .await
            .expect("inline embedded profile should load");
        assert!(matches!(document.config, Config::Single(_)));
    }

    #[tokio::test]
    async fn qmtcode_catalog_lists_default_user_dir_profiles() {
        let user_dir = tempfile::tempdir().expect("temp dir");
        std::fs::write(
            user_dir.path().join("user-coder.toml"),
            r#"
[agent]
provider = "test"
model = "test-model"
system = "inline"
"#,
        )
        .expect("write profile");
        let catalog =
            qmtcode_profile_catalog_with_user_dir(&[], Some(user_dir.path().to_path_buf()))
                .expect("catalog should build");

        let profiles = catalog.list_profiles().await.expect("profiles should list");
        assert!(profiles.iter().any(|profile| profile.id == "user-coder"));
    }

    #[test]
    fn profile_flags_are_exposed_without_remote_service_flags() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--profiles-dir"));
        assert!(help.contains("--profile"));
        assert!(help.contains("--list-profiles"));
        assert!(!help.contains("--profiles-url"));
    }

    #[cfg(feature = "remote")]
    fn parse_gso_cli(args: &[&str]) -> Result<Cli, clap::Error> {
        use clap::FromArgMatches;
        // Ignore the caller's environment without mutating process-global state.
        let matches = Cli::command()
            .mut_arg("mesh_iroh_gso", |arg| arg.env(None::<&str>))
            .try_get_matches_from(args)?;
        Cli::from_arg_matches(&matches)
    }

    #[cfg(feature = "remote")]
    #[test]
    fn mesh_iroh_gso_cli_accepts_explicit_values_for_all_mesh_modes() {
        for mode in ["--mesh", "--mesh-invite=Test", "--mesh-join=TOKEN"] {
            let cli = parse_gso_cli(&["qmtcode", "--profile=default", mode]).unwrap();
            assert_eq!(cli.mesh_iroh_gso, None);
            for value in [false, true] {
                let arg = format!("--mesh-iroh-gso={value}");
                let cli = parse_gso_cli(&["qmtcode", "--profile=default", mode, &arg]).unwrap();
                assert_eq!(cli.mesh_iroh_gso, Some(value));
            }
        }
    }

    #[cfg(feature = "remote")]
    #[test]
    fn mesh_iroh_gso_cli_rejects_invalid_or_missing_values() {
        for arg in [
            "--mesh-iroh-gso=invalid",
            "--mesh-iroh-gso=0",
            "--mesh-iroh-gso",
        ] {
            assert!(parse_gso_cli(&["qmtcode", "--mesh", arg]).is_err());
        }
    }

    #[cfg(feature = "remote")]
    #[test]
    fn mesh_iroh_gso_environment_and_cli_precedence() {
        const CASE_ENV: &str = "QMT_TEST_MESH_IROH_GSO_CASE";
        if let Ok(case) = std::env::var(CASE_ENV) {
            let mut args = vec!["qmtcode", "--profile=default", "--mesh"];
            if case == "cli-on" {
                args.push("--mesh-iroh-gso=true");
            } else if case == "cli-off" {
                args.push("--mesh-iroh-gso=false");
            }
            let parsed = Cli::try_parse_from(args);
            if case == "invalid" {
                assert!(parsed.is_err());
            } else {
                let expected = match case.as_str() {
                    "on" | "cli-on" => Some(true),
                    "off" | "cli-off" => Some(false),
                    "unset" => None,
                    _ => panic!("unexpected test case: {case}"),
                };
                assert_eq!(parsed.unwrap().mesh_iroh_gso, expected);
            }
            return;
        }
        // Subprocesses isolate environment tests from the parallel test runner.
        for (case, value) in [
            ("unset", None),
            ("on", Some("true")),
            ("off", Some("false")),
            ("invalid", Some("invalid")),
            ("cli-on", Some("false")),
            ("cli-off", Some("true")),
        ] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args([
                "--exact",
                "tests::mesh_iroh_gso_environment_and_cli_precedence",
            ]);
            child.env(CASE_ENV, case).env_remove("QMT_MESH_IROH_GSO");
            if let Some(value) = value {
                child.env("QMT_MESH_IROH_GSO", value);
            }
            let output = child.output().unwrap();
            assert!(
                output.status.success(),
                "case {case}: {}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    #[cfg(feature = "remote")]
    #[tokio::test]
    async fn mesh_iroh_gso_overrides_config_and_profile_before_startup() {
        let dir = tempfile::tempdir().unwrap();
        let inner = LocalProfileCatalog::builder()
            .include_default_user_dir(false)
            .local_dir(dir.path())
            .embedded_config_toml("single", "Single", None,
                "[agent]\nprovider = 'test'\nmodel = 'test'\n[mesh]\nenabled = true\ntransport = 'iroh'\niroh_gso = false")
            .embedded_config_toml("multi", "Multi", None,
                "[quorum]\n[planner]\nprovider = 'test'\nmodel = 'test'\n[mesh]\nenabled = true\ntransport = 'iroh'\niroh_gso = false")
            .build();
        for id in ["single", "multi"] {
            let document = inner.load_profile(id).await.unwrap();
            let (config, gso) = configure_mesh_iroh_gso(document.config, None);
            assert!(!gso);
            let (config, gso) = configure_mesh_iroh_gso(config, Some(true));
            assert!(gso);
            let (_, gso) = configure_mesh_iroh_gso(config, Some(false));
            assert!(!gso);
        }
        for gso in [false, true] {
            let catalog = MeshGsoProfileCatalog {
                inner: inner.clone(),
                iroh_gso: gso,
                iroh_dns: Some(querymt_remote::IrohDnsConfig::default()),
            };
            assert_eq!(catalog.watch_roots(), inner.watch_roots());
            assert_eq!(
                catalog.list_profiles().await.unwrap().len(),
                inner.list_profiles().await.unwrap().len()
            );
            for id in ["single", "multi"] {
                let document = catalog.load_profile(id).await.unwrap();
                assert_eq!(mesh_dns(&document.config), catalog.iroh_dns);
                let (_, resolved) = configure_mesh_iroh_gso(document.config, None);
                assert_eq!(resolved, gso);
            }
        }
    }

    #[cfg(feature = "remote")]
    #[test]
    fn mesh_iroh_gso_help_exposes_cli_environment_and_precedence() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--mesh-iroh-gso <true|false>"));
        assert!(help.contains("QMT_MESH_IROH_GSO"));
        assert!(help.contains("CLI > QMT_MESH_IROH_GSO > config/profile TOML > true"));
    }

    #[cfg(feature = "remote")]
    #[test]
    fn mesh_peer_flag_is_repeatable_and_conflicts_with_join() {
        let cli = Cli::try_parse_from([
            "qmtcode",
            "--mesh-peer=/ip4/127.0.0.1/tcp/9001/p2p/A",
            "--mesh-peer=/ip4/127.0.0.1/tcp/9002/p2p/B",
        ])
        .unwrap();
        assert_eq!(cli.mesh_peer.len(), 2);
        assert!(
            Cli::try_parse_from([
                "qmtcode",
                "--mesh-join=TOKEN",
                "--mesh-peer=/ip4/127.0.0.1/tcp/9001/p2p/A",
            ])
            .is_err()
        );
    }

    #[cfg(feature = "remote")]
    #[test]
    fn merge_mesh_peers_requires_peer_id_and_dedups() {
        let id = libp2p::identity::Keypair::generate_ed25519()
            .public()
            .to_peer_id();
        let with_id = format!("/ip4/127.0.0.1/tcp/9001/p2p/{id}");

        let merged = merge_mesh_peers(
            std::slice::from_ref(&with_id),
            std::slice::from_ref(&with_id),
        )
        .unwrap();
        assert_eq!(merged, vec![with_id.clone()]);

        let err = merge_mesh_peers(&["/ip4/127.0.0.1/tcp/9001".to_string()], &[]).unwrap_err();
        assert!(err.to_string().contains("/p2p/<peer_id>"));

        assert!(merge_mesh_peers(&["not-a-multiaddr".to_string()], &[]).is_err());
        assert!(merge_mesh_peers(&[], &[with_id]).is_ok());
    }

    #[cfg(not(feature = "remote"))]
    #[test]
    fn mesh_iroh_gso_flag_requires_remote_feature() {
        assert!(Cli::try_parse_from(["qmtcode", "--mesh-iroh-gso=false"]).is_err());
    }

    #[test]
    fn db_flag_is_exposed() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--db <path>"));
        assert!(help.contains("QMT_SESSIONS_DB"));
    }

    #[cfg(feature = "remote")]
    #[test]
    fn mesh_lan_access_flag_accepts_only_known_modes() {
        let cli = Cli::try_parse_from(["qmtcode", "--mesh", "--mesh-lan-access=full"]).unwrap();
        assert_eq!(cli.mesh_lan_access.as_deref(), Some("full"));
        assert!(
            Cli::try_parse_from(["qmtcode", "--mesh", "--mesh-lan-access=everything"]).is_err()
        );
        assert!(Cli::try_parse_from(["qmtcode", "--mesh-trust-issue=PEER"]).is_err());
        let cli = Cli::try_parse_from([
            "qmtcode",
            "--mesh-trust-issue=PEER",
            "--mesh-trust-scope=eng",
        ])
        .unwrap();
        assert_eq!(cli.mesh_trust_ttl, "30d");
    }

    #[test]
    fn acp_ws_flag_defaults_to_localhost() {
        let cli = Cli::try_parse_from(["qmtcode", "--acp-ws"]).expect("CLI args should parse");
        assert_eq!(cli.acp_ws.as_deref(), Some(DEFAULT_ACP_WS_ADDR));
    }

    #[test]
    fn acp_ws_flag_accepts_bind_override() {
        let cli = Cli::try_parse_from(["qmtcode", "--acp-ws=0.0.0.0:42069"])
            .expect("CLI args should parse");
        assert_eq!(cli.acp_ws.as_deref(), Some("0.0.0.0:42069"));
    }

    #[test]
    fn acp_and_acp_ws_are_mutually_exclusive() {
        assert!(Cli::try_parse_from(["qmtcode", "--acp", "--acp-ws"]).is_err());
    }

    #[cfg(feature = "dashboard-server")]
    #[test]
    fn dashboard_flag_defaults_to_localhost() {
        let cli = Cli::try_parse_from(["qmtcode", "--dashboard"]).expect("CLI args should parse");
        assert_eq!(cli.dashboard.as_deref(), Some(DEFAULT_SERVER_ADDR));
    }
}
