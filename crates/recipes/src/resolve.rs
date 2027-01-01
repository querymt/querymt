//! The set of known recipes (saved plus catalogs), lookup by id, and which recipe covers a
//! cached file.

use std::cmp::Ordering;

use crate::catalog::Catalog;
use crate::document::{Recipe, RecipeError};
use crate::machine::{Fit, MachineFacts, fit};
use crate::provider::{runs, support};
use crate::store::{Found, Source, find};

/// Saved recipes and catalogs, in lookup order.
#[derive(Debug, Clone, Default)]
pub struct RecipeSet {
    saved: Vec<Recipe>,
    catalogs: Vec<Catalog>,
}

impl RecipeSet {
    pub fn new(saved: Vec<Recipe>, catalogs: Vec<Catalog>) -> Self {
        Self { saved, catalogs }
    }

    pub fn saved(&self) -> &[Recipe] {
        &self.saved
    }

    pub fn catalogs(&self) -> &[Catalog] {
        &self.catalogs
    }

    /// The recipe with `id`: saved first, then the catalogs in order.
    pub fn find(&self, id: &str) -> Result<Found<'_>, RecipeError> {
        find(id, &self.saved, &self.catalogs)
    }

    /// Every recipe once. A saved recipe hides catalog recipes with its id, and an earlier
    /// catalog hides a later one.
    pub fn entries(&self) -> Vec<Found<'_>> {
        const SAVED: Source = Source::Saved;
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for recipe in &self.saved {
            if seen.insert(recipe.id.as_str()) {
                out.push(Found {
                    recipe,
                    source: &SAVED,
                });
            }
        }
        for catalog in &self.catalogs {
            for recipe in &catalog.recipes {
                if seen.insert(recipe.id.as_str()) {
                    out.push(Found {
                        recipe,
                        source: &catalog.source,
                    });
                }
            }
        }
        out
    }

    /// The recipes that cover the cached file `path` of `repo` under `provider`, best first (see
    /// [`default_recipe`](Self::default_recipe)). A recipe covers a file under a provider that
    /// runs it and does not find it unsupported; a file under another engine is never covered.
    pub fn covering(
        &self,
        repo: &str,
        path: &str,
        provider: &ProviderView<'_>,
        facts: &MachineFacts,
    ) -> Vec<Found<'_>> {
        let mut covering: Vec<(Found<'_>, Fit)> = self
            .entries()
            .into_iter()
            .filter(|found| {
                let recipe = found.recipe;
                recipe
                    .model
                    .model
                    .file()
                    .is_some_and(|file| file.repo == repo && file.path == path)
                    && runs(&recipe.provider.factory, provider.provider_type)
                    && !support(recipe, None, provider.schema, provider.provider_type)
                        .is_unsupported()
            })
            .map(|found| {
                let fit = fit(found.recipe.requires.as_ref(), facts);
                (found, fit)
            })
            .collect();
        let exact = |f: &Found<'_>| u8::from(f.recipe.provider.factory != provider.provider_type);
        covering.sort_by(|(a, a_fit), (b, b_fit)| {
            exact(a)
                .cmp(&exact(b))
                .then_with(|| compare(a, a_fit, b, b_fit))
        });
        covering.into_iter().map(|(found, _)| found).collect()
    }

    /// The best recipe of [`covering`](Self::covering) whose files are all in the cache at
    /// `cache_root`, at the revision `provider` fetches them at
    /// ([`crate::provider::fetch_revision`]).
    pub fn covering_ready(
        &self,
        repo: &str,
        path: &str,
        provider: &ProviderView<'_>,
        facts: &MachineFacts,
        cache_root: &std::path::Path,
    ) -> Option<Found<'_>> {
        self.covering(repo, path, provider, facts)
            .into_iter()
            .find(|found| {
                let revision = crate::provider::fetch_revision(
                    found.recipe,
                    provider.schema,
                    provider.provider_type,
                );
                crate::files::state_at(found.recipe, cache_root, revision)
                    == crate::files::State::Ready
            })
    }

    /// The recipe a cached file runs with by default under `provider`: a recipe for the
    /// provider's exact type before one for its base; a saved recipe before a catalog recipe;
    /// fit `yes` before `unknown` before `no`; status `production` before `caveats` before
    /// `experimental`; then the lowest id.
    pub fn default_recipe(
        &self,
        repo: &str,
        path: &str,
        provider: &ProviderView<'_>,
        facts: &MachineFacts,
    ) -> Option<Found<'_>> {
        self.covering(repo, path, provider, facts)
            .into_iter()
            .next()
    }
}

/// What the covering check needs to know about a provider: the type its plugin reports and, when
/// it could be read, its option schema.
#[derive(Debug, Clone, Copy)]
pub struct ProviderView<'a> {
    pub provider_type: &'a str,
    pub schema: Option<&'a serde_json::Value>,
}

fn compare(a: &Found<'_>, a_fit: &Fit, b: &Found<'_>, b_fit: &Fit) -> Ordering {
    let saved = |f: &Found<'_>| u8::from(*f.source != Source::Saved);
    saved(a)
        .cmp(&saved(b))
        .then(a_fit.rank().cmp(&b_fit.rank()))
        .then(a.recipe.status.cmp(&b.recipe.status))
        .then(a.recipe.id.cmp(&b.recipe.id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::fixtures::doc;

    const REPO: &str = "unsloth/Qwen4-35B-A3B-GGUF";

    fn recipe(id: &str, extra: &str, status: &str) -> Recipe {
        let text = format!("status = \"{status}\"\n{}", doc(extra)).replace("qwen4-q4", id);
        let text = if status == "caveats" {
            text.replace(
                "status = \"caveats\"\n",
                "status = \"caveats\"\ncaveats = [\"c\"]\n",
            )
        } else {
            text
        };
        Recipe::parse(&text).unwrap()
    }

    fn llama() -> ProviderView<'static> {
        ProviderView {
            provider_type: "llama_cpp",
            schema: None,
        }
    }

    fn machine() -> MachineFacts {
        MachineFacts {
            ram_gb: Some(64.0),
            gpus_gb: Some(vec![24.0]),
            unified: false,
        }
    }

    #[test]
    fn recipe_covers_a_cached_file() {
        let set = RecipeSet::new(
            vec![],
            vec![Catalog::new("c", vec![recipe("a", "", "experimental")])],
        );
        let found = set.covering(REPO, "Qwen4-35B-A3B-UD-Q4_K_XL.gguf", &llama(), &machine());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].recipe.id, "a");
    }

    #[test]
    fn other_quantization_is_not_covered() {
        let set = RecipeSet::new(
            vec![],
            vec![Catalog::new("c", vec![recipe("a", "", "experimental")])],
        );
        assert!(
            set.covering(REPO, "Qwen4-35B-A3B-UD-Q8_K_XL.gguf", &llama(), &machine())
                .is_empty()
        );
    }

    #[test]
    fn fitting_recipe_is_the_default() {
        let set = RecipeSet::new(
            vec![],
            vec![Catalog::new(
                "c",
                vec![
                    recipe("a-48g", "[requires]\nvram_gb = 48\n", "production"),
                    recipe("b-24g", "[requires]\nvram_gb = 24\n", "experimental"),
                ],
            )],
        );
        let default = set
            .default_recipe(REPO, "Qwen4-35B-A3B-UD-Q4_K_XL.gguf", &llama(), &machine())
            .unwrap();
        assert_eq!(default.recipe.id, "b-24g");
    }

    #[test]
    fn saved_recipe_is_the_default() {
        let set = RecipeSet::new(
            vec![recipe("mine", "", "experimental")],
            vec![Catalog::new("c", vec![recipe("a", "", "production")])],
        );
        let default = set
            .default_recipe(REPO, "Qwen4-35B-A3B-UD-Q4_K_XL.gguf", &llama(), &machine())
            .unwrap();
        assert_eq!(default.recipe.id, "mine");
        assert_eq!(*default.source, Source::Saved);
    }

    #[test]
    fn status_then_id_break_ties() {
        let set = RecipeSet::new(
            vec![],
            vec![Catalog::new(
                "c",
                vec![
                    recipe("z", "", "production"),
                    recipe("a", "", "caveats"),
                    recipe("b", "", "production"),
                ],
            )],
        );
        let ids: Vec<&str> = set
            .covering(REPO, "Qwen4-35B-A3B-UD-Q4_K_XL.gguf", &llama(), &machine())
            .iter()
            .map(|f| f.recipe.id.as_str())
            .collect();
        assert_eq!(ids, ["b", "z", "a"]);
    }

    #[test]
    fn saved_recipe_hides_a_catalog_recipe_with_its_id() {
        let set = RecipeSet::new(
            vec![recipe("same", "", "experimental")],
            vec![Catalog::new("c", vec![recipe("same", "", "production")])],
        );
        assert_eq!(set.entries().len(), 1);
        assert_eq!(*set.entries()[0].source, Source::Saved);
    }

    const FILE: &str = "Qwen4-35B-A3B-UD-Q4_K_XL.gguf";

    fn for_build(id: &str, factory: &str, config: &str) -> Recipe {
        let text = doc(config).replace("qwen4-q4", id).replace(
            "factory = \"llama_cpp\"",
            &format!("factory = \"{factory}\""),
        );
        Recipe::parse(&text).unwrap()
    }

    #[test]
    fn file_under_another_engine_is_not_covered() {
        let set = RecipeSet::new(
            vec![],
            vec![Catalog::new("c", vec![recipe("a", "", "experimental")])],
        );
        let mistral = ProviderView {
            provider_type: "mistralrs",
            schema: None,
        };
        assert!(set.covering(REPO, FILE, &mistral, &machine()).is_empty());
        assert!(
            set.default_recipe(REPO, FILE, &mistral, &machine())
                .is_none()
        );
    }

    #[test]
    fn build_recipe_is_the_default_on_its_build() {
        let set = RecipeSet::new(
            vec![],
            vec![Catalog::new(
                "c",
                vec![
                    for_build("a-base", "llama_cpp", ""),
                    for_build("z-build", "llama_cpp+club3090", ""),
                ],
            )],
        );
        let on_build = ProviderView {
            provider_type: "llama_cpp+club3090",
            schema: None,
        };
        let ids = |view: &ProviderView<'_>| -> Vec<String> {
            set.covering(REPO, FILE, view, &machine())
                .iter()
                .map(|f| f.recipe.id.clone())
                .collect()
        };
        assert_eq!(ids(&on_build), ["z-build", "a-base"]);
        // On the base provider the build recipe does not run at all.
        assert_eq!(ids(&llama()), ["a-base"]);
    }

    #[test]
    fn unsupported_recipe_does_not_cover() {
        let set = RecipeSet::new(
            vec![],
            vec![Catalog::new(
                "c",
                vec![
                    for_build(
                        "needs-window",
                        "llama_cpp+club3090",
                        "[config]\ndspark_window = 4\n",
                    ),
                    for_build("plain", "llama_cpp+club3090", ""),
                ],
            )],
        );
        let schema = serde_json::json!({
            "type": "object", "additionalProperties": false,
            "properties": {"model": {"type": "string"}}
        });
        let view = ProviderView {
            provider_type: "llama_cpp+club3090",
            schema: Some(&schema),
        };
        let ids: Vec<String> = set
            .covering(REPO, FILE, &view, &machine())
            .iter()
            .map(|f| f.recipe.id.clone())
            .collect();
        assert_eq!(ids, ["plain"]);
    }
}
