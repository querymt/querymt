//! `qmt recipes export | init | pack | update | sources`.

use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::{Result, anyhow, bail};
use querymt_recipes::catalog::{Catalog, CatalogSource, Endpoint, Sources, pack, pack_check};
use querymt_recipes::document::{HfFile, Recipe};
use querymt_recipes::reference::encode_link;
use serde_json::Value;

use super::Env;
use super::matching::parse_hf_model;

/// `qmt recipes export <id> [--link]`: the document, or its link, and nothing else on stdout.
pub fn export(env: &Env, id: &str, link: bool, out: &mut dyn Write) -> Result<()> {
    let (set, _) = env.recipe_set();
    let found = set.find(id).map_err(|e| anyhow!("{e}"))?;
    let raw = &found.recipe.raw;
    if link {
        writeln!(out, "{}", encode_link(raw))?;
    } else {
        out.write_all(raw.as_bytes())?;
        if !raw.ends_with('\n') {
            writeln!(out)?;
        }
    }
    Ok(())
}

/// What `qmt recipes init` is given.
#[derive(Debug, Clone, Default)]
pub struct InitArgs {
    pub model: String,
    pub options: Vec<(String, Value)>,
    pub id: Option<String>,
    pub title: Option<String>,
    /// `--type`: the provider type the recipe is for (default `llama_cpp`).
    pub provider_type: Option<String>,
}

fn derived_id(file: &HfFile) -> String {
    let name = file.path.rsplit('/').next().unwrap_or(&file.path);
    let stem = name.strip_suffix(".gguf").unwrap_or(name).to_lowercase();
    let mut id = String::new();
    for c in stem.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-') {
            id.push(c);
        } else {
            id.push('-');
        }
    }
    let id = id.trim_matches(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()));
    id.chars().take(64).collect()
}

/// The recipe document for `args`, validated.
pub fn init_document(args: &InitArgs) -> Result<String> {
    let Some(file) = parse_hf_model(&args.model) else {
        bail!(
            "`{}` is not a Hugging Face model file; give it as hf:<owner>/<repo>:<path>, for example hf:unsloth/Qwen4-35B-A3B-GGUF:Qwen4-35B-A3B-UD-Q4_K_XL.gguf",
            args.model
        );
    };
    let id = args.id.clone().unwrap_or_else(|| derived_id(&file));
    let title = args.title.clone().unwrap_or_else(|| {
        let name = file.path.rsplit('/').next().unwrap_or(&file.path);
        name.strip_suffix(".gguf").unwrap_or(name).to_string()
    });
    let mut table = toml::Table::new();
    table.insert("format".into(), toml::Value::Integer(1));
    table.insert("id".into(), toml::Value::String(id));
    table.insert("title".into(), toml::Value::String(title));
    let mut provider = toml::Table::new();
    provider.insert(
        "factory".into(),
        toml::Value::String(
            args.provider_type
                .clone()
                .unwrap_or_else(|| "llama_cpp".to_string()),
        ),
    );
    table.insert("provider".into(), toml::Value::Table(provider));
    let mut model = toml::Table::new();
    model.insert(
        "ref".into(),
        toml::Value::String(format!("hf:{}:{}", file.repo, file.path)),
    );
    table.insert("model".into(), toml::Value::Table(model));
    if !args.options.is_empty() {
        let mut config = toml::Table::new();
        for (key, value) in &args.options {
            let value = toml::Value::try_from(value)
                .map_err(|e| anyhow!("the value of `{key}` cannot be written as TOML: {e}"))?;
            config.insert(key.clone(), value);
        }
        table.insert("config".into(), toml::Value::Table(config));
    }
    let text = toml::to_string(&table)?;
    // The document that is printed is a valid recipe, or nothing is printed.
    Recipe::parse(&text).map_err(|e| anyhow!("{e}"))?;
    Ok(text)
}

pub fn init(args: &InitArgs, out: &mut dyn Write) -> Result<()> {
    out.write_all(init_document(args)?.as_bytes())?;
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct PackArgs {
    pub name: Option<String>,
    pub out_file: Option<std::path::PathBuf>,
    pub check: bool,
}

/// `qmt recipes pack <folder>`.
pub fn pack_folder(folder: &Path, args: &PackArgs, out: &mut dyn Write) -> Result<()> {
    let name = match &args.name {
        Some(name) => name.clone(),
        None => folder
            .canonicalize()
            .ok()
            .as_deref()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| anyhow!("cannot derive a catalog name from the folder; give --name"))?,
    };
    if args.check {
        let file = args
            .out_file
            .as_deref()
            .ok_or_else(|| anyhow!("`--check` needs the catalog file given with `-o`"))?;
        return pack_check(folder, &name, file).map_err(|e| anyhow!("{e}"));
    }
    let bytes = pack(folder, &name).map_err(|e| anyhow!("{e}"))?;
    match &args.out_file {
        Some(file) => {
            std::fs::write(file, &bytes).map_err(|e| anyhow!("{}: {e}", file.display()))?
        }
        None => out.write_all(&bytes)?,
    }
    Ok(())
}

fn recipe_count(env: &Env, name: &str) -> Option<usize> {
    let loaded = env.catalogs.load();
    loaded
        .catalogs
        .iter()
        .find(|c: &&Catalog| c.name == name)
        .map(|c| c.recipes.len())
}

/// `qmt recipes update`: fetch every catalog now. Fails when a fetch failed.
pub async fn update(env: &Env, out: &mut dyn Write) -> Result<()> {
    let (endpoints, problem) = env.catalogs.endpoints();
    if let Some(problem) = problem {
        writeln!(out, "warning: {problem}")?;
    }
    let mut failed = 0usize;
    for endpoint in endpoints {
        match env
            .catalogs
            .fetch_one(env.transport.as_ref(), &endpoint)
            .await
        {
            Ok(_) => {
                let count = recipe_count(env, &endpoint.name).unwrap_or(0);
                writeln!(out, "{}: {count} recipes", endpoint.name)?;
            }
            Err(cause) => {
                failed += 1;
                writeln!(out, "{}: failed: {cause}", endpoint.name)?;
            }
        }
    }
    if failed > 0 {
        bail!("{failed} catalog(s) could not be fetched");
    }
    Ok(())
}

fn age_text(env: &Env, name: &str) -> String {
    let path = env
        .catalogs
        .dir()
        .join("catalogs")
        .join(format!("{name}.json"));
    match std::fs::metadata(path).and_then(|m| m.modified()) {
        Ok(modified) => {
            let secs = SystemTime::now()
                .duration_since(modified)
                .unwrap_or(Duration::ZERO)
                .as_secs();
            if secs < 90 {
                "just now".to_string()
            } else if secs < 3600 * 2 {
                format!("{} minutes ago", secs / 60)
            } else if secs < 3600 * 48 {
                format!("{} hours ago", secs / 3600)
            } else {
                format!("{} days ago", secs / 86400)
            }
        }
        Err(_) => "never".to_string(),
    }
}

/// `qmt recipes sources`.
pub fn sources_list(env: &Env, out: &mut dyn Write) -> Result<()> {
    let (endpoints, problem) = env.catalogs.endpoints();
    if let Some(problem) = problem {
        writeln!(out, "warning: {problem}")?;
    }
    for endpoint in endpoints {
        let count = recipe_count(env, &endpoint.name)
            .map(|c| c.to_string())
            .unwrap_or_else(|| "-".into());
        writeln!(
            out,
            "{}  {}  {} recipes  fetched {}",
            endpoint.name,
            endpoint.url,
            count,
            age_text(env, &endpoint.name)
        )?;
    }
    Ok(())
}

fn editable_sources(env: &Env) -> Result<Sources> {
    let (sources, problem) = Sources::load(env.catalogs.dir());
    if let Some(problem) = problem {
        bail!("{problem}; fix or remove the file first");
    }
    Ok(sources)
}

/// `qmt recipes sources add <name> <url>`: fetched first, saved only when usable.
pub async fn sources_add(env: &Env, name: &str, url: &str, out: &mut dyn Write) -> Result<()> {
    let mut sources = editable_sources(env)?;
    sources.sources.push(CatalogSource {
        name: name.to_string(),
        url: url.to_string(),
    });
    // Validates the name, the URL and uniqueness the same way reading the file does.
    let mut text = format!("builtin = {}\n", sources.builtin);
    for source in &sources.sources {
        text.push_str(&format!(
            "\n[[source]]\nname = {}\nurl = {}\n",
            toml::Value::String(source.name.clone()),
            toml::Value::String(source.url.clone())
        ));
    }
    Sources::parse(&text).map_err(|e| anyhow!("sources.toml: {e}"))?;
    let endpoint = Endpoint {
        name: name.to_string(),
        url: url.to_string(),
    };
    env.catalogs
        .fetch_one(env.transport.as_ref(), &endpoint)
        .await
        .map_err(|cause| anyhow!("`{url}` is not a usable catalog: {cause}"))?;
    sources
        .save(env.catalogs.dir())
        .map_err(|e| anyhow!("{e}"))?;
    let count = recipe_count(env, name).unwrap_or(0);
    writeln!(out, "Added catalog `{name}` with {count} recipes")?;
    Ok(())
}

/// `qmt recipes sources remove <name>`.
pub fn sources_remove(env: &Env, name: &str, out: &mut dyn Write) -> Result<()> {
    if name == querymt_recipes::catalog::BUILTIN_NAME {
        bail!(
            "the built-in catalog `{name}` cannot be removed; turn it off with `builtin = false` in sources.toml"
        );
    }
    let mut sources = editable_sources(env)?;
    let before = sources.sources.len();
    sources.sources.retain(|s| s.name != name);
    if sources.sources.len() == before {
        bail!("there is no catalog source named `{name}`");
    }
    sources
        .save(env.catalogs.dir())
        .map_err(|e| anyhow!("{e}"))?;
    let _ = std::fs::remove_file(
        env.catalogs
            .dir()
            .join("catalogs")
            .join(format!("{name}.json")),
    );
    writeln!(out, "Removed catalog `{name}`")?;
    Ok(())
}
