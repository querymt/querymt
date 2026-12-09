//! The recipe of an explicitly named model (`qmt -p llama_cpp --model hf:...`).

use std::path::Path;

use querymt_recipes::document::HfFile;
use querymt_recipes::files::{self, State};
use querymt_recipes::machine::MachineFacts;
use querymt_recipes::resolve::RecipeSet;
use querymt_recipes::store::Found;

/// The Hugging Face file a model string names: `hf:<owner>/<repo>:<file>` or
/// `<owner>/<repo>:<file>`. A local path, or a quantization tag, is not one.
pub fn parse_hf_model(model: &str) -> Option<HfFile> {
    let model = model.trim();
    if model.starts_with(['/', '.', '~']) || model.contains('\\') {
        return None;
    }
    let text = if model.starts_with("hf:") {
        model.to_string()
    } else {
        format!("hf:{model}")
    };
    HfFile::parse("model", &text, true).ok()
}

/// The recipe a ready covering recipe gives the file: the default recipe, or the next covering
/// one when the default's files are not all cached.
pub fn matching_recipe<'a>(
    set: &'a RecipeSet,
    file: &HfFile,
    facts: &MachineFacts,
    cache_root: &Path,
) -> Option<Found<'a>> {
    // Interim: group 16.1 passes the chosen provider's reported type and option schema.
    let provider = querymt_recipes::resolve::ProviderView {
        provider_type: "llama_cpp",
        schema: None,
    };
    set.covering(&file.repo, &file.path, &provider, facts)
        .into_iter()
        .find(|found| files::state(found.recipe, cache_root) == State::Ready)
}
