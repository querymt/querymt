//! Catalogs of recipes: the JSON document, configured sources, cached copies with a daily
//! refresh, the embedded copy, and building a catalog from a folder.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{Map, Value};

use crate::document::{Recipe, RecipeError};
use crate::reference::{FETCH_TIMEOUT, Transport};
use crate::store::Source;

/// Largest catalog document, in bytes.
pub const MAX_CATALOG_BYTES: usize = 4 * 1024 * 1024;
/// The catalog format this build reads.
pub const CATALOG_FORMAT: i64 = 1;
/// A cached copy older than this is fetched again.
pub const REFRESH_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
/// Name of the catalog QueryMT ships with.
pub const BUILTIN_NAME: &str = "querymt";
/// Where the built-in catalog is fetched from (override with `QMT_RECIPE_CATALOG_URL`).
pub const DEFAULT_CATALOG_URL: &str =
    "https://raw.githubusercontent.com/querymt/querymt/main/recipes/catalog.json";
/// The built-in catalog as it was when this build was made.
pub const EMBEDDED_CATALOG: &str = include_str!("../../../recipes/catalog.json");

/// The recipes of one catalog, in the catalog's order.
#[derive(Debug, Clone, PartialEq)]
pub struct Catalog {
    pub name: String,
    /// `Source::Catalog(name)`, kept so lookups can borrow it.
    pub source: Source,
    pub recipes: Vec<Recipe>,
}

impl Catalog {
    pub fn new(name: impl Into<String>, recipes: Vec<Recipe>) -> Self {
        let name = name.into();
        Self {
            source: Source::Catalog(name.clone()),
            name,
            recipes,
        }
    }
}

/// An entry of a catalog that was skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryProblem {
    /// The entry's id, or `recipes[<position>]` when it has none.
    pub entry: String,
    pub error: String,
}

impl std::fmt::Display for EntryProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.entry, self.error)
    }
}

/// A catalog read from a document, and the entries that were skipped.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadCatalog {
    pub catalog: Catalog,
    pub problems: Vec<EntryProblem>,
}

/// A recipe as the JSON object a catalog holds.
pub fn recipe_to_json(recipe: &Recipe) -> Result<Value, RecipeError> {
    let table: toml::Table = toml::from_str(&recipe.raw)
        .map_err(|e| RecipeError::general(format!("not a valid TOML document: {e}")))?;
    serde_json::to_value(table).map_err(|e| RecipeError::general(e.to_string()))
}

/// The recipe a catalog entry holds. The recipe's document is the entry written as TOML.
fn recipe_from_json(entry: &Value) -> Result<Recipe, RecipeError> {
    if !entry.is_object() {
        return Err(RecipeError::general("the entry is not an object"));
    }
    let value = toml::Value::try_from(entry)
        .map_err(|e| RecipeError::general(format!("the entry cannot be written as TOML: {e}")))?;
    let text = toml::to_string(&value)
        .map_err(|e| RecipeError::general(format!("the entry cannot be written as TOML: {e}")))?;
    Recipe::parse(&text)
}

impl Catalog {
    /// Read a catalog document. `name` replaces the name inside the document (a configured
    /// source is known by its configured name). The document as a whole is unusable when it is
    /// too large, not JSON, or of another format; invalid entries are skipped one by one.
    pub fn from_json(bytes: &[u8], name: Option<&str>) -> Result<ReadCatalog, RecipeError> {
        if bytes.len() > MAX_CATALOG_BYTES {
            return Err(RecipeError::general(format!(
                "the catalog is larger than the {} MiB limit",
                MAX_CATALOG_BYTES / (1024 * 1024)
            )));
        }
        let document: Value = serde_json::from_slice(bytes)
            .map_err(|e| RecipeError::general(format!("the catalog is not valid JSON: {e}")))?;
        let Value::Object(mut document) = document else {
            return Err(RecipeError::general("the catalog is not a JSON object"));
        };
        match document.remove("format").and_then(|f| f.as_i64()) {
            Some(CATALOG_FORMAT) => {}
            Some(n) if n > CATALOG_FORMAT => {
                return Err(RecipeError::new(
                    "format",
                    format!("{n} needs a newer QueryMT; this one reads format {CATALOG_FORMAT}"),
                ));
            }
            _ => return Err(RecipeError::new("format", "must be the integer 1")),
        }
        let document_name = match document.remove("name") {
            Some(Value::String(n)) if (1..=64).contains(&n.chars().count()) => n,
            _ => {
                return Err(RecipeError::new(
                    "name",
                    "must be a string of 1-64 characters",
                ));
            }
        };
        let Some(Value::Array(entries)) = document.remove("recipes") else {
            return Err(RecipeError::new("recipes", "must be an array"));
        };

        let mut recipes: Vec<Recipe> = Vec::new();
        let mut problems = Vec::new();
        for (position, entry) in entries.iter().enumerate() {
            let label = entry
                .get("id")
                .and_then(Value::as_str)
                .map_or_else(|| format!("recipes[{position}]"), str::to_string);
            match recipe_from_json(entry) {
                Ok(recipe) if recipes.iter().any(|r| r.id == recipe.id) => {
                    problems.push(EntryProblem {
                        entry: label,
                        error: "duplicate id; the first entry with this id is used".into(),
                    });
                }
                Ok(recipe) => recipes.push(recipe),
                Err(e) => problems.push(EntryProblem {
                    entry: label,
                    error: e.to_string(),
                }),
            }
        }
        Ok(ReadCatalog {
            catalog: Catalog::new(name.unwrap_or(&document_name), recipes),
            problems,
        })
    }
}

// ---- sources -------------------------------------------------------------------------------

/// One `[[source]]` of `sources.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogSource {
    pub name: String,
    pub url: String,
}

/// `recipes/sources.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sources {
    pub builtin: bool,
    pub sources: Vec<CatalogSource>,
}

impl Default for Sources {
    fn default() -> Self {
        Self {
            builtin: true,
            sources: Vec::new(),
        }
    }
}

/// File name of the sources file in the recipes folder.
pub const SOURCES_FILE: &str = "sources.toml";

impl Sources {
    pub fn parse(text: &str) -> Result<Sources, RecipeError> {
        let mut table: toml::Table = toml::from_str(text)
            .map_err(|e| RecipeError::general(format!("not a valid TOML document: {e}")))?;
        let builtin = match table.remove("builtin") {
            None => true,
            Some(toml::Value::Boolean(b)) => b,
            Some(_) => return Err(RecipeError::new("builtin", "must be true or false")),
        };
        let entries = match table.remove("source") {
            None => Vec::new(),
            Some(toml::Value::Array(items)) => items,
            Some(_) => return Err(RecipeError::new("source", "must be an array of tables")),
        };
        if let Some(key) = table.keys().next() {
            return Err(RecipeError::new(key, "is not a key of sources.toml"));
        }
        let mut sources: Vec<CatalogSource> = Vec::new();
        for (i, entry) in entries.into_iter().enumerate() {
            let path = format!("source[{i}]");
            let toml::Value::Table(mut entry) = entry else {
                return Err(RecipeError::new(path, "must be a table"));
            };
            let name = match entry.remove("name") {
                Some(toml::Value::String(n)) => n,
                Some(_) => {
                    return Err(RecipeError::new(format!("{path}.name"), "must be a string"));
                }
                None => return Err(RecipeError::new(format!("{path}.name"), "is required")),
            };
            let valid = (1..=32).contains(&name.len())
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
            if !valid {
                return Err(RecipeError::new(
                    format!("{path}.name"),
                    "must be 1-32 characters from a-z, 0-9 and '-'",
                ));
            }
            if name == BUILTIN_NAME {
                return Err(RecipeError::new(
                    format!("{path}.name"),
                    format!("`{BUILTIN_NAME}` is reserved for the built-in catalog"),
                ));
            }
            if sources.iter().any(|s| s.name == name) {
                return Err(RecipeError::new(
                    format!("{path}.name"),
                    format!("`{name}` is used by two sources"),
                ));
            }
            let url = match entry.remove("url") {
                Some(toml::Value::String(u)) => u,
                Some(_) => return Err(RecipeError::new(format!("{path}.url"), "must be a string")),
                None => return Err(RecipeError::new(format!("{path}.url"), "is required")),
            };
            if !url.starts_with("https://") {
                return Err(RecipeError::new(
                    format!("{path}.url"),
                    "must be an https:// URL",
                ));
            }
            if let Some(key) = entry.keys().next() {
                return Err(RecipeError::new(
                    format!("{path}.{key}"),
                    "is not a key of a source",
                ));
            }
            sources.push(CatalogSource { name, url });
        }
        Ok(Sources { builtin, sources })
    }

    /// Read `<recipes_dir>/sources.toml`. Without the file, or when it is invalid, the default
    /// is used; an invalid file is also returned as a problem naming the file and the key.
    pub fn load(recipes_dir: &Path) -> (Sources, Option<String>) {
        let path = recipes_dir.join(SOURCES_FILE);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return (Sources::default(), None);
            }
            Err(e) => {
                return (Sources::default(), Some(format!("{SOURCES_FILE}: {e}")));
            }
        };
        match Sources::parse(&text) {
            Ok(sources) => (sources, None),
            Err(e) => (Sources::default(), Some(format!("{SOURCES_FILE}: {e}"))),
        }
    }

    /// Write the file. The folder is created.
    pub fn save(&self, recipes_dir: &Path) -> std::io::Result<()> {
        let mut text = format!("builtin = {}\n", self.builtin);
        for source in &self.sources {
            text.push_str(&format!(
                "\n[[source]]\nname = {}\nurl = {}\n",
                toml::Value::String(source.name.clone()),
                toml::Value::String(source.url.clone())
            ));
        }
        std::fs::create_dir_all(recipes_dir)?;
        std::fs::write(recipes_dir.join(SOURCES_FILE), text)
    }
}

/// A catalog and where it is fetched from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub name: String,
    pub url: String,
}

// ---- cached copies and refresh -------------------------------------------------------------

/// What a refresh did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RefreshReport {
    /// Catalogs that were fetched and their copy replaced.
    pub fetched: Vec<String>,
    /// Whether any copy now differs from before (the list of recipes may have changed).
    pub changed: bool,
    /// Failures and skipped entries, each naming the catalog.
    pub problems: Vec<String>,
}

/// The local copies of the catalogs of one recipes folder.
#[derive(Debug, Clone)]
pub struct CatalogManager {
    dir: PathBuf,
    embedded: String,
}

/// The catalogs read from the local copies.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LoadedCatalogs {
    pub catalogs: Vec<Catalog>,
    pub problems: Vec<String>,
}

impl CatalogManager {
    /// Catalogs kept under `<recipes_dir>/catalogs`, with the embedded built-in catalog.
    pub fn new(recipes_dir: impl Into<PathBuf>) -> Self {
        Self::with_embedded(recipes_dir, EMBEDDED_CATALOG)
    }

    /// Like [`new`](Self::new) with another carried copy of the built-in catalog.
    pub fn with_embedded(recipes_dir: impl Into<PathBuf>, embedded: impl Into<String>) -> Self {
        Self {
            dir: recipes_dir.into(),
            embedded: embedded.into(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn copy_path(&self, name: &str) -> PathBuf {
        self.dir.join("catalogs").join(format!("{name}.json"))
    }

    /// The catalogs in lookup order: the built-in one (unless turned off), then the sources.
    /// The second value is the problem with `sources.toml`, if any.
    pub fn endpoints(&self) -> (Vec<Endpoint>, Option<String>) {
        let (sources, problem) = Sources::load(&self.dir);
        let mut endpoints = Vec::new();
        if sources.builtin {
            let url = std::env::var("QMT_RECIPE_CATALOG_URL")
                .ok()
                .filter(|u| !u.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_CATALOG_URL.to_string());
            endpoints.push(Endpoint {
                name: BUILTIN_NAME.to_string(),
                url,
            });
        }
        endpoints.extend(sources.sources.into_iter().map(|s| Endpoint {
            name: s.name,
            url: s.url,
        }));
        (endpoints, problem)
    }

    /// Read the catalogs from their local copies, without any network access. Until the
    /// built-in catalog has been fetched once, the carried copy is used for it.
    pub fn load(&self) -> LoadedCatalogs {
        let (endpoints, sources_problem) = self.endpoints();
        let mut loaded = LoadedCatalogs::default();
        loaded.problems.extend(sources_problem);
        for endpoint in endpoints {
            let copy = std::fs::read(self.copy_path(&endpoint.name)).ok();
            let bytes = match (copy, endpoint.name == BUILTIN_NAME) {
                (Some(bytes), _) => bytes,
                (None, true) => self.embedded.clone().into_bytes(),
                (None, false) => continue,
            };
            match Catalog::from_json(&bytes, Some(&endpoint.name)) {
                Ok(read) => {
                    loaded.problems.extend(
                        read.problems
                            .iter()
                            .map(|p| format!("catalog `{}`: {p}", endpoint.name)),
                    );
                    loaded.catalogs.push(read.catalog);
                }
                Err(e) => loaded
                    .problems
                    .push(format!("catalog `{}`: {e}", endpoint.name)),
            }
        }
        loaded
    }

    /// Whether the copy of `name` is missing or older than 24 hours at `now`.
    pub fn is_stale(&self, name: &str, now: SystemTime) -> bool {
        let modified = std::fs::metadata(self.copy_path(name)).and_then(|m| m.modified());
        match modified {
            Ok(modified) => now
                .duration_since(modified)
                .is_ok_and(|age| age > REFRESH_AFTER),
            Err(_) => true,
        }
    }

    /// Fetch every catalog whose copy is stale at `now` (all of them with `force`). A fetched
    /// document that is unusable does not replace the copy; failures are reported, not raised.
    pub async fn refresh(
        &self,
        transport: &dyn Transport,
        now: SystemTime,
        force: bool,
    ) -> RefreshReport {
        let (endpoints, sources_problem) = self.endpoints();
        let mut report = RefreshReport::default();
        report.problems.extend(sources_problem);
        for endpoint in endpoints {
            if !force && !self.is_stale(&endpoint.name, now) {
                continue;
            }
            match self.fetch_one(transport, &endpoint).await {
                Ok((changed, problems)) => {
                    report.fetched.push(endpoint.name.clone());
                    report.changed |= changed;
                    report.problems.extend(
                        problems
                            .iter()
                            .map(|p| format!("catalog `{}`: {p}", endpoint.name)),
                    );
                }
                Err(e) => report
                    .problems
                    .push(format!("catalog `{}`: {e}", endpoint.name)),
            }
        }
        report
    }

    /// Fetch one catalog. `Ok((changed, skipped entries))`.
    pub async fn fetch_one(
        &self,
        transport: &dyn Transport,
        endpoint: &Endpoint,
    ) -> Result<(bool, Vec<EntryProblem>), String> {
        let host = crate::reference::split_url(&endpoint.url).map_or("host", |(h, _)| h);
        let body = transport
            .get(&endpoint.url, MAX_CATALOG_BYTES + 1, FETCH_TIMEOUT)
            .await
            .map_err(|e| match e {
                crate::reference::FetchError::Timeout => format!(
                    "{host} did not answer within {} seconds",
                    FETCH_TIMEOUT.as_secs()
                ),
                crate::reference::FetchError::Status(s) => {
                    format!("{host} answered with HTTP status {s}")
                }
                crate::reference::FetchError::Other(cause) => {
                    format!("could not read from {host}: {cause}")
                }
            })?;
        let read = Catalog::from_json(&body, Some(&endpoint.name)).map_err(|e| e.to_string())?;
        let path = self.copy_path(&endpoint.name);
        let before = std::fs::read(&path).ok().or_else(|| {
            (endpoint.name == BUILTIN_NAME).then(|| self.embedded.clone().into_bytes())
        });
        let changed = before.as_deref() != Some(body.as_slice());
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, &body)
            .and_then(|()| std::fs::rename(&tmp, &path))
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok((changed, read.problems))
    }
}

// ---- building a catalog from a folder ------------------------------------------------------

fn collect_toml(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect_toml(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "toml") {
            out.push(path);
        }
    }
    Ok(())
}

/// Build the catalog document called `name` from every `*.toml` file of `folder` and its
/// subfolders. Fails naming the file when one is not a valid recipe or two share an id. Recipes
/// are in id order, so the same folder gives the same bytes.
pub fn pack(folder: &Path, name: &str) -> Result<Vec<u8>, String> {
    let mut files = Vec::new();
    collect_toml(folder, &mut files).map_err(|e| format!("{}: {e}", folder.display()))?;
    files.sort();
    let mut recipes: Vec<(String, std::path::PathBuf, Value)> = Vec::new();
    for file in files {
        let shown = file
            .strip_prefix(folder)
            .unwrap_or(&file)
            .display()
            .to_string();
        let text = std::fs::read_to_string(&file).map_err(|e| format!("{shown}: {e}"))?;
        let recipe = Recipe::parse(&text).map_err(|e| format!("{shown}: {e}"))?;
        if let Some((_, other, _)) = recipes.iter().find(|(id, _, _)| *id == recipe.id) {
            return Err(format!(
                "{shown}: the id `{}` is also used by {}",
                recipe.id,
                other.strip_prefix(folder).unwrap_or(other).display()
            ));
        }
        let json = recipe_to_json(&recipe).map_err(|e| format!("{shown}: {e}"))?;
        recipes.push((recipe.id, file, json));
    }
    recipes.sort_by(|a, b| a.0.cmp(&b.0));
    let mut document = Map::new();
    document.insert("format".into(), Value::from(CATALOG_FORMAT));
    document.insert("name".into(), Value::from(name));
    document.insert(
        "recipes".into(),
        Value::Array(recipes.into_iter().map(|(_, _, json)| json).collect()),
    );
    let mut bytes =
        serde_json::to_vec_pretty(&Value::Object(document)).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// Check that `catalog_file` is what [`pack`] builds from `folder` today.
pub fn pack_check(folder: &Path, name: &str, catalog_file: &Path) -> Result<(), String> {
    let built = pack(folder, name)?;
    let existing =
        std::fs::read(catalog_file).map_err(|e| format!("{}: {e}", catalog_file.display()))?;
    if built == existing {
        Ok(())
    } else {
        Err(format!(
            "{} is out of date; rebuild it with `qmt recipes pack {} -o {} --name {name}`",
            catalog_file.display(),
            folder.display(),
            catalog_file.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) fn entry(id: &str) -> Value {
        json!({
            "format": 1, "id": id, "title": format!("Recipe {id}"),
            "provider": {"factory": "llama_cpp"},
            "model": {"ref": "hf:o/r:m.gguf"},
            "config": {"temperature": 1.0, "top_k": 20}
        })
    }

    #[allow(clippy::needless_pass_by_value)]
    pub(crate) fn document(entries: Vec<Value>) -> Vec<u8> {
        serde_json::to_vec(&json!({"format": 1, "name": "club", "recipes": entries})).unwrap()
    }

    #[test]
    fn catalog_with_two_recipes() {
        let read = Catalog::from_json(&document(vec![entry("a"), entry("b")]), None).unwrap();
        assert_eq!(read.catalog.name, "club");
        assert_eq!(read.catalog.recipes.len(), 2);
        assert!(read.problems.is_empty());
        let options = read.catalog.recipes[0].effective_options(None).unwrap();
        assert_eq!(options["temperature"], json!(1.0));
        assert_eq!(options["top_k"], json!(20));
    }

    #[test]
    fn newer_catalog_format() {
        let bytes = serde_json::to_vec(&json!({"format": 2, "name": "x", "recipes": []})).unwrap();
        let error = Catalog::from_json(&bytes, None).unwrap_err();
        assert!(error.message.contains("newer QueryMT"), "{error}");
        assert!(Catalog::from_json(b"not json", None).is_err());
    }

    #[test]
    fn one_entry_sets_a_forbidden_option() {
        let mut bad = entry("bad");
        bad["config"]["system"] = json!("You are");
        let read = Catalog::from_json(&document(vec![entry("a"), bad, entry("c")]), None).unwrap();
        assert_eq!(read.catalog.recipes.len(), 2);
        assert_eq!(read.problems.len(), 1);
        assert_eq!(read.problems[0].entry, "bad");
        assert!(read.problems[0].error.contains("config.system"));
    }

    #[test]
    fn duplicate_id_in_a_catalog() {
        let mut second = entry("qwen4-q4");
        second["title"] = json!("Second");
        let read = Catalog::from_json(&document(vec![entry("qwen4-q4"), second]), None).unwrap();
        assert_eq!(read.catalog.recipes.len(), 1);
        assert_eq!(read.catalog.recipes[0].title, "Recipe qwen4-q4");
        assert!(read.problems[0].error.contains("duplicate"));
    }

    #[test]
    fn entry_without_an_id_is_reported_by_position() {
        let read =
            Catalog::from_json(&document(vec![entry("a"), json!({"format": 1})]), None).unwrap();
        assert_eq!(read.problems[0].entry, "recipes[1]");
    }
}

#[cfg(test)]
mod sources_tests {
    use super::*;

    #[test]
    fn no_sources_file() {
        let dir = tempfile::tempdir().unwrap();
        let manager = CatalogManager::new(dir.path());
        let (endpoints, problem) = manager.endpoints();
        assert!(problem.is_none());
        assert_eq!(endpoints.len(), 1);
        assert_eq!(endpoints[0].name, "querymt");
        assert_eq!(Sources::load(dir.path()).0, Sources::default());
    }

    #[test]
    fn extra_source_after_the_built_in() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("sources.toml"),
            "[[source]]\nname = \"club\"\nurl = \"https://example.com/c.json\"\n",
        )
        .unwrap();
        let manager = CatalogManager::new(dir.path());
        let (endpoints, _) = manager.endpoints();
        let names: Vec<_> = endpoints.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["querymt", "club"]);

        // Both catalogs have `qwen4-q4`: the built-in one wins.
        let entry = |title: &str| {
            let mut e = crate::catalog::tests::entry("qwen4-q4");
            e["title"] = title.into();
            e
        };
        let catalogs = vec![
            Catalog::from_json(
                &crate::catalog::tests::document(vec![entry("Built-in")]),
                Some("querymt"),
            )
            .unwrap()
            .catalog,
            Catalog::from_json(
                &crate::catalog::tests::document(vec![entry("Club")]),
                Some("club"),
            )
            .unwrap()
            .catalog,
        ];
        let found = crate::store::find("qwen4-q4", &[], &catalogs).unwrap();
        assert_eq!(found.recipe.title, "Built-in");
    }

    #[test]
    fn built_in_catalog_turned_off() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("sources.toml"),
            "builtin = false\n[[source]]\nname = \"club\"\nurl = \"https://example.com/c.json\"\n",
        )
        .unwrap();
        let (endpoints, problem) = CatalogManager::new(dir.path()).endpoints();
        assert!(problem.is_none());
        assert_eq!(endpoints.len(), 1);
        assert_eq!(endpoints[0].name, "club");
    }

    #[test]
    fn source_with_a_plain_http_url() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("sources.toml"),
            "[[source]]\nname = \"club\"\nurl = \"http://example.com/c.json\"\n",
        )
        .unwrap();
        let (endpoints, problem) = CatalogManager::new(dir.path()).endpoints();
        let problem = problem.unwrap();
        assert!(
            problem.contains("sources.toml") && problem.contains("source[0].url"),
            "{problem}"
        );
        assert_eq!(endpoints.len(), 1);
        assert_eq!(endpoints[0].name, "querymt");
    }

    #[test]
    fn reserved_source_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("sources.toml"),
            "[[source]]\nname = \"querymt\"\nurl = \"https://example.com/c.json\"\n",
        )
        .unwrap();
        let (endpoints, problem) = CatalogManager::new(dir.path()).endpoints();
        assert!(problem.unwrap().contains("source[0].name"));
        assert_eq!(endpoints.len(), 1);
    }

    #[test]
    fn rejected_values() {
        for (text, key) in [
            ("unknown = 1\n", "unknown"),
            ("builtin = \"yes\"\n", "builtin"),
            (
                "[[source]]\nname = \"A\"\nurl = \"https://x.y/c.json\"\n",
                "source[0].name",
            ),
            (
                "[[source]]\nname = \"a\"\nurl = \"https://x.y/c.json\"\n[[source]]\nname = \"a\"\nurl = \"https://x.y/d.json\"\n",
                "source[1].name",
            ),
            ("[[source]]\nname = \"a\"\n", "source[0].url"),
            (
                "[[source]]\nname = \"a\"\nurl = \"https://x.y/c\"\nextra = 1\n",
                "source[0].extra",
            ),
        ] {
            let error = Sources::parse(text).unwrap_err();
            assert_eq!(error.key, key, "{text}");
        }
    }

    #[test]
    fn documented_sources_round_trip() {
        let sources = Sources {
            builtin: false,
            sources: vec![CatalogSource {
                name: "club".into(),
                url: "https://example.com/c.json".into(),
            }],
        };
        let dir = tempfile::tempdir().unwrap();
        sources.save(dir.path()).unwrap();
        assert_eq!(Sources::load(dir.path()).0, sources);
    }
}

#[cfg(test)]
mod refresh_tests {
    use std::time::SystemTime;

    use super::tests::{document, entry};
    use super::*;
    use crate::reference::FetchError;
    use crate::reference::fake::FakeTransport;

    const URL: &str = "https://example.com/c.json";

    fn setup() -> (tempfile::TempDir, CatalogManager) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("sources.toml"),
            format!("builtin = false\n[[source]]\nname = \"club\"\nurl = \"{URL}\"\n"),
        )
        .unwrap();
        let manager = CatalogManager::new(dir.path());
        (dir, manager)
    }

    fn put_copy(dir: &Path, name: &str, bytes: &[u8], age_hours: u64) -> SystemTime {
        let path = dir.join("catalogs").join(format!("{name}.json"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        let now = SystemTime::now();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(now - Duration::from_secs(age_hours * 3600))
            .unwrap();
        now
    }

    #[tokio::test]
    async fn fresh_copy_is_not_fetched() {
        let (dir, manager) = setup();
        let now = put_copy(dir.path(), "club", &document(vec![entry("a")]), 2);
        let transport = FakeTransport::default();
        let report = manager.refresh(&transport, now, false).await;
        assert!(transport.requested().is_empty());
        assert!(report.fetched.is_empty());
        assert_eq!(manager.load().catalogs[0].recipes.len(), 1);
    }

    #[tokio::test]
    async fn stale_copy_is_refreshed() {
        let (dir, manager) = setup();
        let now = put_copy(dir.path(), "club", &document(vec![entry("a")]), 30);
        let transport = FakeTransport::with(URL, Ok(document(vec![entry("a"), entry("b")])));
        let report = manager.refresh(&transport, now, false).await;
        assert_eq!(transport.requested(), [URL]);
        assert_eq!(report.fetched, ["club"]);
        assert!(report.changed);
        assert_eq!(manager.load().catalogs[0].recipes.len(), 2);
        assert!(!manager.is_stale("club", now));
    }

    #[tokio::test]
    async fn fetch_fails() {
        let (dir, manager) = setup();
        let now = put_copy(dir.path(), "club", &document(vec![entry("a")]), 30);
        let transport = FakeTransport::with(URL, Err(FetchError::Other("unreachable".into())));
        let report = manager.refresh(&transport, now, false).await;
        assert!(report.fetched.is_empty());
        assert!(report.problems[0].contains("club") && report.problems[0].contains("unreachable"));
        assert_eq!(manager.load().catalogs[0].recipes.len(), 1);
    }

    #[tokio::test]
    async fn fetched_catalog_is_broken() {
        let (dir, manager) = setup();
        let now = put_copy(dir.path(), "club", &document(vec![entry("a")]), 30);
        let transport = FakeTransport::with(URL, Ok(b"<html>".to_vec()));
        let report = manager.refresh(&transport, now, false).await;
        assert!(
            report.problems[0].contains("not valid JSON"),
            "{:?}",
            report.problems
        );
        assert_eq!(manager.load().catalogs[0].recipes.len(), 1);
        assert!(manager.is_stale("club", now));
    }

    #[test]
    fn first_run_without_network() {
        let dir = tempfile::tempdir().unwrap();
        let carried = document(vec![entry("carried")]);
        let manager =
            CatalogManager::with_embedded(dir.path(), String::from_utf8(carried).unwrap());
        let loaded = manager.load();
        assert_eq!(loaded.catalogs.len(), 1);
        assert_eq!(loaded.catalogs[0].name, "querymt");
        assert_eq!(loaded.catalogs[0].recipes[0].id, "carried");
    }

    #[test]
    fn fetched_copy_replaces_the_carried_one() {
        let dir = tempfile::tempdir().unwrap();
        let carried = String::from_utf8(document(vec![entry("carried")])).unwrap();
        let manager = CatalogManager::with_embedded(dir.path(), carried);
        put_copy(
            dir.path(),
            "querymt",
            &document(vec![entry("carried"), entry("fetched")]),
            1,
        );
        let ids: Vec<_> = manager.load().catalogs[0]
            .recipes
            .iter()
            .map(|r| r.id.clone())
            .collect();
        assert_eq!(ids, ["carried", "fetched"]);
    }
}

#[cfg(test)]
mod pack_tests {
    use super::*;
    use crate::document::fixtures::doc;

    fn write(dir: &Path, name: &str, id: &str) {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, doc("").replace("qwen4-q4", id)).unwrap();
    }

    #[test]
    fn folder_with_valid_recipes() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "z.toml", "zeta");
        write(dir.path(), "sub/a.toml", "alpha");
        write(dir.path(), "m.toml", "mid");
        let bytes = pack(dir.path(), "mine").unwrap();
        let read = Catalog::from_json(&bytes, None).unwrap();
        assert!(read.problems.is_empty());
        let ids: Vec<_> = read.catalog.recipes.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["alpha", "mid", "zeta"]);
        assert_eq!(read.catalog.name, "mine");
    }

    #[test]
    fn invalid_recipe_fails_the_build() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "ok.toml", "ok");
        let bad = doc("[config]\nsystem = \"x\"\n").replace("qwen4-q4", "bad");
        std::fs::write(dir.path().join("bad.toml"), bad).unwrap();
        let error = pack(dir.path(), "mine").unwrap_err();
        assert!(
            error.contains("bad.toml") && error.contains("config.system"),
            "{error}"
        );
    }

    #[test]
    fn duplicate_ids_fail_the_build() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.toml", "same");
        write(dir.path(), "b.toml", "same");
        let error = pack(dir.path(), "mine").unwrap_err();
        assert!(
            error.contains("same") && error.contains("a.toml"),
            "{error}"
        );
    }

    #[test]
    fn same_folder_gives_the_same_bytes() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.toml", "a");
        write(dir.path(), "b.toml", "b");
        assert_eq!(
            pack(dir.path(), "n").unwrap(),
            pack(dir.path(), "n").unwrap()
        );
    }

    #[test]
    fn catalog_out_of_date_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        write(dir.path(), "a.toml", "a");
        let file = out.path().join("catalog.json");
        std::fs::write(&file, pack(dir.path(), "n").unwrap()).unwrap();
        assert!(pack_check(dir.path(), "n", &file).is_ok());
        write(dir.path(), "b.toml", "b");
        let error = pack_check(dir.path(), "n", &file).unwrap_err();
        assert!(error.contains("out of date"), "{error}");
    }
}

#[cfg(test)]
mod repository_tests {
    use super::*;

    fn recipes_folder() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../recipes")
    }

    /// `recipes/catalog.json` is what `qmt recipes pack recipes/ --name querymt` builds from the
    /// recipes in the repository: a recipe edited without rebuilding the catalog fails here.
    #[test]
    fn repository_catalog_is_current() {
        let folder = recipes_folder();
        pack_check(&folder, BUILTIN_NAME, &folder.join("catalog.json")).unwrap();
    }

    #[test]
    fn embedded_catalog_has_no_unusable_entries() {
        let read = Catalog::from_json(EMBEDDED_CATALOG.as_bytes(), None).unwrap();
        assert!(read.problems.is_empty(), "{:?}", read.problems);
        assert_eq!(read.catalog.name, BUILTIN_NAME);
        assert!(!read.catalog.recipes.is_empty());
    }
}
