//! Text and JSON views of a recipe.

use std::path::Path;

use querymt_recipes::document::Recipe;
use querymt_recipes::files::{self, State};
use querymt_recipes::machine::{Fit, MachineFacts, fit};
use querymt_recipes::provider::{Support, TrustedPin};
use serde_json::{Value, json};

use super::Origin;

/// `1.5 GB`, `320 MB`, `12 KB`, `7 B` (decimal units).
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [(&str, f64); 3] = [("GB", 1e9), ("MB", 1e6), ("KB", 1e3)];
    for (unit, size) in UNITS {
        if bytes as f64 >= size {
            return format!("{:.1} {unit}", bytes as f64 / size);
        }
    }
    format!("{bytes} B")
}

/// The file's repository, as `<repo>` and `<path>`.
fn model_line(recipe: &Recipe) -> String {
    let artifact = &recipe.model.model;
    if let Some(file) = artifact.file() {
        format!("{} from {}", file.path, file.repo)
    } else {
        format!(
            "{} at {} (safetensors snapshot)",
            artifact.canonical(),
            recipe.model.revision.as_deref().unwrap_or("main")
        )
    }
}

/// What is printed before the one question: title, origin, model file and repository, the
/// download size when known, the caveats.
pub fn summary(
    recipe: &Recipe,
    origin: &Origin,
    download_bytes: Option<u64>,
    provider: Option<&str>,
) -> String {
    let mut text = format!("Recipe: {} ({})\n", recipe.title, recipe.id);
    match provider {
        Some(provider) => text.push_str(&format!(
            "  Provider: {} (runs on `{provider}`)\n",
            recipe.provider.factory
        )),
        None => text.push_str(&format!("  Provider: {}\n", recipe.provider.factory)),
    }
    text.push_str(&format!("  Origin:   {}\n", origin.label()));
    if let Some(source) = &recipe.source {
        text.push_str(&format!("  Source:   {source}\n"));
    }
    text.push_str(&format!("  Model:    {}\n", model_line(recipe)));
    if let Some(bytes) = download_bytes {
        text.push_str(&format!("  Download: {}\n", human_bytes(bytes)));
    }
    text.push_str(&format!("  Status:   {}\n", recipe.status.as_str()));
    for caveat in &recipe.caveats {
        text.push_str(&format!("  Caveat:   {caveat}\n"));
    }
    text.truncate(text.trim_end().len());
    text
}

/// The options of a JSON object as `key = value` lines.
fn options_lines(options: &serde_json::Map<String, Value>, indent: &str) -> Vec<String> {
    options
        .iter()
        .map(|(k, v)| format!("{indent}{k} = {v}"))
        .collect()
}

/// The fit of the recipe on `facts`, as text.
pub fn fit_text(fit: &Fit) -> String {
    match fit {
        Fit::No(reason) => format!("no ({reason})"),
        other => other.as_str().to_string(),
    }
}

/// The full, readable description of a recipe (`qmt recipes show`).
pub fn details(
    recipe: &Recipe,
    origin: &Origin,
    cache_root: &Path,
    facts: &MachineFacts,
) -> String {
    let state = files::state(recipe, cache_root);
    let fit = fit(recipe.requires.as_ref(), facts);
    let mut out = format!("{} ({})\n", recipe.title, recipe.id);
    out.push_str(&format!("Status:   {}\n", recipe.status.as_str()));
    out.push_str(&format!("Origin:   {}\n", origin.label()));
    if let Some(source) = &recipe.source {
        out.push_str(&format!("Source:   {source}\n"));
    }
    if let Some(author) = &recipe.author {
        out.push_str(&format!("Author:   {author}\n"));
    }
    if let Some(license) = &recipe.license {
        out.push_str(&format!("License:  {license}\n"));
    }
    out.push_str("\nFiles:\n");
    if recipe.model.model.file().is_none() {
        out.push_str(&format!("  {}\n", model_line(recipe)));
    }
    for file in recipe.file_refs() {
        out.push_str(&format!("  {} from {}\n", file.path, file.repo));
    }
    if let Some(bytes) = recipe.model.size_bytes {
        out.push_str(&format!("Size:     {}\n", human_bytes(bytes)));
    }
    out.push_str(&format!(
        "State:    {}\n",
        match state {
            State::Ready => "ready",
            State::Missing => "not downloaded",
        }
    ));
    if let Some(requires) = &recipe.requires {
        let mut parts = Vec::new();
        if let Some(vram) = requires.vram_gb {
            parts.push(format!("{} GPU(s) with {vram} GB", requires.gpus));
        }
        if let Some(ram) = requires.ram_gb {
            parts.push(format!("{ram} GB of system memory"));
        }
        out.push_str(&format!("Requires: {}\n", parts.join(", ")));
    }
    out.push_str(&format!("Fit:      {}\n", fit_text(&fit)));
    if !recipe.config.is_empty() {
        out.push_str("\nOptions:\n");
        for line in options_lines(&recipe.config, "  ") {
            out.push_str(&line);
            out.push('\n');
        }
    }
    for variant in &recipe.variants {
        out.push_str(&format!(
            "\nVariant `{}` ({}) changes:\n",
            variant.id, variant.name
        ));
        for line in options_lines(&variant.config, "  ") {
            out.push_str(&line);
            out.push('\n');
        }
    }
    if !recipe.caveats.is_empty() {
        out.push_str("\nCaveats:\n");
        for caveat in &recipe.caveats {
            out.push_str(&format!("  - {caveat}\n"));
        }
    }
    if !recipe.measured.is_empty() {
        out.push_str("\nMeasured:\n");
        for m in &recipe.measured {
            let mut parts = vec![m.hardware.clone()];
            if let Some(tps) = m.tokens_per_second {
                parts.push(format!("{tps} tokens/s"));
            }
            if let Some(vram) = m.vram_mib {
                parts.push(format!("{vram} MiB"));
            }
            if let Some(date) = &m.date {
                parts.push(date.clone());
            }
            if let Some(note) = &m.note {
                parts.push(note.clone());
            }
            out.push_str(&format!("  - {}\n", parts.join(", ")));
        }
    }
    out
}

/// The same as [`details`] as one JSON object.
pub fn details_json(
    recipe: &Recipe,
    origin: &Origin,
    cache_root: &Path,
    facts: &MachineFacts,
) -> Value {
    let state = files::state(recipe, cache_root);
    let fit = fit(recipe.requires.as_ref(), facts);
    let mut result = json!({
        "id": recipe.id,
        "title": recipe.title,
        "status": recipe.status.as_str(),
        "origin": origin.label(),
        "source": recipe.source,
        "author": recipe.author,
        "license": recipe.license,
        "files": recipe.file_refs().iter().map(|f| json!({"repo": f.repo, "path": f.path})).collect::<Vec<_>>(),
        "size_bytes": recipe.model.size_bytes,
        "state": match state { State::Ready => "ready", State::Missing => "not downloaded" },
        "requires": recipe.requires.map(|r| json!({"gpus": r.gpus, "vram_gb": r.vram_gb, "ram_gb": r.ram_gb})),
        "fit": fit.as_str(),
        "fit_reason": fit.reason(),
        "config": recipe.config,
        "variants": recipe.variants.iter().map(|v| json!({"id": v.id, "name": v.name, "config": v.config})).collect::<Vec<_>>(),
        "caveats": recipe.caveats,
        "measured": recipe.measured.iter().map(|m| json!({
            "hardware": m.hardware, "date": m.date, "vram_mib": m.vram_mib,
            "tokens_per_second": m.tokens_per_second, "note": m.note,
        })).collect::<Vec<_>>(),
    });
    if recipe.model.model.file().is_none() {
        result["model"] = json!({
            "ref": recipe.model.model.canonical(),
            "repo": recipe.model.model.repo(),
            "revision": recipe.model.revision.as_deref().unwrap_or("main"),
        });
    }
    result
}

/// One provider that runs a recipe, and whether its build supports the recipe.
#[derive(Debug, Clone)]
pub struct RunsOn {
    pub provider: String,
    pub support: Support,
}

/// The provider type, the pin and the providers that run the recipe, as lines for `show`.
pub fn provider_section(
    recipe: &Recipe,
    runs_on: &[RunsOn],
    trusted: Option<&TrustedPin>,
) -> String {
    let mut out = format!("Provider: {}\n", recipe.provider.factory);
    if let Some(pin) = &recipe.provider.pin {
        out.push_str(&format!("Pin:      {}\n", pin.artifact));
        out.push_str(&format!("  Digest:   {}\n", pin.digest()));
        if let Some(signer) = &pin.signer {
            out.push_str(&format!("  Signer:   {signer}\n"));
        }
        out.push_str(&format!(
            "  Trusted:  {}\n",
            match trusted {
                Some(entry) => format!("yes ({})", entry.trust.as_str()),
                None => "no (it is checked and asked about before it is fetched)".to_string(),
            }
        ));
    }
    if runs_on.is_empty() {
        out.push_str(match &recipe.provider.pin {
            Some(_) => "Runs on:  no configured provider; the pinned build above would be used\n",
            None => "Runs on:  no configured provider reports this type\n",
        });
    } else {
        out.push_str("Runs on:\n");
        for row in runs_on {
            let state = match &row.support {
                Support::Supported => "supported".to_string(),
                Support::Unsupported { reason, .. } => format!("not supported: {reason}"),
                Support::Unknown => "support unknown".to_string(),
            };
            out.push_str(&format!("  {}: {state}\n", row.provider));
        }
    }
    out
}

/// The same as [`provider_section`], as JSON.
pub fn provider_json(recipe: &Recipe, runs_on: &[RunsOn], trusted: Option<&TrustedPin>) -> Value {
    json!({
        "provider_type": recipe.provider.factory,
        "pin": recipe.provider.pin.as_ref().map(|pin| json!({
            "artifact": pin.artifact,
            "digest": pin.digest(),
            "signer": pin.signer,
            "trusted": trusted.is_some(),
            "trust": trusted.map(|t| t.trust.as_str()),
        })),
        "runs_on": runs_on.iter().map(|row| json!({
            "provider": row.provider,
            "support": row.support.as_str(),
            "support_reason": row.support.reason(),
        })).collect::<Vec<_>>(),
    })
}
