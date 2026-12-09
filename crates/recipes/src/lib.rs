//! Model recipes: one TOML document per runnable setup of a local model.

pub mod allowed;
pub mod catalog;
pub mod document;
pub mod files;
pub mod machine;
pub mod provider;
pub mod reference;
pub mod resolve;
pub mod store;

#[cfg(test)]
mod docs_tests {
    use crate::document::Recipe;

    const PAGE: &str = include_str!("../../../docs/docs/core/recipes.md");

    /// The fenced block that follows `<!-- marker -->` in the recipes page.
    pub(crate) fn documented_block(marker: &str) -> &'static str {
        let after = PAGE
            .split(&format!("<!-- {marker} -->"))
            .nth(1)
            .unwrap_or_else(|| panic!("marker {marker} not found"));
        let start = after.find("```").expect("fence") + 3;
        let body = &after[start..];
        let body = &body[body.find('\n').expect("fence line") + 1..];
        &body[..body.find("```").expect("closing fence")]
    }

    #[test]
    fn documented_recipe_example_is_valid() {
        let recipe = Recipe::parse(documented_block("recipe-example")).unwrap();
        assert_eq!(recipe.id, "qwen4-35b-a3b-q4");
        assert_eq!(recipe.variants.len(), 1);
    }

    #[test]
    fn documented_sources_example_parses() {
        let sources = crate::catalog::Sources::parse(documented_block("sources-example")).unwrap();
        assert!(sources.builtin);
        assert_eq!(sources.sources.len(), 1);
        assert_eq!(sources.sources[0].name, "club");
    }

    #[test]
    fn documented_pins_example_parses() {
        let pins = crate::provider::Pins::parse(documented_block("pins-example")).unwrap();
        assert_eq!(pins.entries().len(), 1);
        let entry = &pins.entries()[0];
        assert_eq!(entry.factory, "llama_cpp+club3090");
        assert_eq!(entry.trust, crate::provider::Trust::Signer);
        assert_eq!(entry.provider_name(), "llama_cpp+club3090-3f2a9c1e77b0");
    }

    #[test]
    fn documented_catalog_example_is_valid() {
        let page = include_str!("../../../docs/docs/core/recipes.md");
        let after = page.split("### The catalog document").nth(1).unwrap();
        let start = after.find("```json\n").unwrap() + 8;
        let body = &after[start..];
        let body = &body[..body.find("```").unwrap()];
        let read = crate::catalog::Catalog::from_json(body.as_bytes(), None).unwrap();
        assert!(read.problems.is_empty(), "{:?}", read.problems);
        assert_eq!(read.catalog.recipes.len(), 1);
    }
}
