use anyhow::{Context, Result, bail};
use std::io::ErrorKind;
use std::path::Path;
use toml::{Table, Value};

pub(super) fn load() -> Table {
    match querymt_utils::providers::config_dir() {
        Ok(dir) => load_file(&dir.join("config.toml")),
        Err(error) => {
            tracing::warn!("Could not resolve application config.toml: {error}");
            Table::new()
        }
    }
}

pub(super) fn load_file(path: &Path) -> Table {
    read_services(path).unwrap_or_else(|error| {
        tracing::warn!(
            "Could not load application configuration at {}: {error:#}",
            path.display()
        );
        Table::new()
    })
}

fn read_services(path: &Path) -> Result<Table> {
    let source = match std::fs::read_to_string(path) {
        Ok(source) => source,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Table::new()),
        Err(error) => return Err(error).context("could not read file"),
    };
    let mut document = source.parse::<Table>().map_err(|error| {
        // The usual parse diagnostic echoes the input, which can contain secrets.
        match error.span() {
            Some(span) => anyhow::anyhow!("invalid TOML at byte {}", span.start),
            None => anyhow::anyhow!("invalid TOML"),
        }
    })?;
    match document.remove("services") {
        None => Ok(Table::new()),
        Some(Value::Table(services)) => Ok(services),
        Some(_) => bail!("services must be a table"),
    }
}

pub(super) fn settings(entry: Value) -> Result<Option<Table>> {
    let Value::Table(mut table) = entry else {
        bail!("entry must be a table")
    };
    match table.remove("enable") {
        None | Some(Value::Boolean(true)) => Ok(Some(table)),
        Some(Value::Boolean(false)) => Ok(None),
        Some(_) => bail!("enable must be a boolean"),
    }
}
