//! The set of known recipes (saved plus catalogs), lookup by id, and which recipe covers a
//! cached file.

use std::cmp::Ordering;

use crate::catalog::Catalog;
use crate::document::{Recipe, RecipeError};
use crate::machine::{Fit, MachineFacts, fit};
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

    /// The recipes that cover the cached file `path` of `repo`, best first (see
    /// [`default_recipe`](Self::default_recipe)).
    pub fn covering(&self, repo: &str, path: &str, facts: &MachineFacts) -> Vec<Found<'_>> {
        let mut covering: Vec<(Found<'_>, Fit)> = self
            .entries()
            .into_iter()
            .filter(|found| {
                let model = &found.recipe.model.model;
                model.repo == repo && model.path == path
            })
            .map(|found| {
                let fit = fit(found.recipe.requires.as_ref(), facts);
                (found, fit)
            })
            .collect();
        covering.sort_by(|(a, a_fit), (b, b_fit)| compare(a, a_fit, b, b_fit));
        covering.into_iter().map(|(found, _)| found).collect()
    }

    /// The recipe a cached file runs with by default: a saved recipe before a catalog recipe;
    /// fit `yes` before `unknown` before `no`; status `production` before `caveats` before
    /// `experimental`; then the lowest id.
    pub fn default_recipe(
        &self,
        repo: &str,
        path: &str,
        facts: &MachineFacts,
    ) -> Option<Found<'_>> {
        self.covering(repo, path, facts).into_iter().next()
    }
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
        let found = set.covering(REPO, "Qwen4-35B-A3B-UD-Q4_K_XL.gguf", &machine());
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
            set.covering(REPO, "Qwen4-35B-A3B-UD-Q8_K_XL.gguf", &machine())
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
            .default_recipe(REPO, "Qwen4-35B-A3B-UD-Q4_K_XL.gguf", &machine())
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
            .default_recipe(REPO, "Qwen4-35B-A3B-UD-Q4_K_XL.gguf", &machine())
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
            .covering(REPO, "Qwen4-35B-A3B-UD-Q4_K_XL.gguf", &machine())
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
}
