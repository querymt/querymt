//! Where the model picker shows each model: under its provider, on this machine, on
//! another machine, or among the recipes to download.

use super::recipes::RowState;
use super::{AgentsStore, Model};

/// One place models come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    /// A provider the agent runs itself, by name.
    Provider(String),
    /// Files and downloaded recipes on the agent's own machine.
    Here,
    /// Another machine, by peer ID: everything it serves, whatever the provider.
    Node(String),
    /// Recipes that must be downloaded to the agent's own machine first.
    Download,
}

impl Source {
    /// Order of the kinds of sources; within a kind the catalog's order counts.
    fn rank(&self) -> u8 {
        match self {
            Self::Provider(_) => 0,
            Self::Here => 1,
            Self::Node(_) => 2,
            Self::Download => 3,
        }
    }
}

/// The models of one source.
#[derive(Clone, Debug)]
pub(crate) struct SourceModels {
    pub source: Source,
    pub name: String,
    pub models: Vec<Model>,
    /// Recipes listed apart, after the others: to download, those that do not fit this
    /// machine; of another machine, those whose files are not on its disk.
    pub apart: Vec<Model>,
}

impl AgentsStore {
    /// The source `m` belongs to, and whether it is listed apart there.
    pub(crate) fn model_source(&self, agent: &str, m: &Model) -> (Source, bool) {
        let recipe = m.recipe().map(|info| {
            let state = self.recipe_row_state(agent, &info);
            (info, state)
        });
        match (&m.node_id, recipe) {
            (Some(node), recipe) => {
                let absent = recipe.is_some_and(|(_, state)| state != RowState::Ready);
                (Source::Node(node.clone()), absent)
            }
            (None, Some((_, RowState::Ready))) => (Source::Here, false),
            // A download that runs or failed stays in view, whatever its fit.
            (None, Some((info, state))) => (
                Source::Download,
                state == RowState::Missing && info.fit == "no",
            ),
            (None, None) if m.is_cached_file() => (Source::Here, false),
            (None, None) => (Source::Provider(m.provider.clone()), false),
        }
    }

    /// `models` by source: providers, this machine, the other machines, downloads. Each
    /// source keeps the order of `models`.
    pub(crate) fn models_by_source(&self, agent: &str, models: Vec<Model>) -> Vec<SourceModels> {
        let mut sources: Vec<SourceModels> = Vec::new();
        for m in models {
            let (source, apart) = self.model_source(agent, &m);
            let at = match sources.iter().position(|s| s.source == source) {
                Some(at) => at,
                None => {
                    let name = match &source {
                        Source::Provider(provider) => provider.clone(),
                        Source::Here => "This machine".to_string(),
                        Source::Node(node) => self
                            .model_node_name(agent, &m)
                            .unwrap_or_else(|| node.clone()),
                        Source::Download => "Download".to_string(),
                    };
                    sources.push(SourceModels {
                        source,
                        name,
                        models: Vec::new(),
                        apart: Vec::new(),
                    });
                    sources.len() - 1
                }
            };
            if apart {
                sources[at].apart.push(m);
            } else {
                sources[at].models.push(m);
            }
        }
        sources.sort_by_key(|s| s.source.rank());
        sources
    }

    /// Puts `models` in the order a source lists them without a search: a provider's as the
    /// catalog has them, then recipes by title (the one that downloads first, those the
    /// provider does not support last), then files.
    pub(crate) fn sort_for_sources(&self, agent: &str, models: &mut [Model]) {
        models.sort_by_cached_key(|m| match m.recipe() {
            Some(info) => {
                let state = self.recipe_row_state(agent, &info);
                let downloading = matches!(state, RowState::Downloading { .. });
                let title = info.title.to_lowercase();
                (
                    1,
                    !downloading,
                    info.unsupported(),
                    title,
                    m.provider.clone(),
                )
            }
            None => {
                let kind = if m.is_cached_file() { 2 } else { 0 };
                (kind, false, false, String::new(), String::new())
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::store::recipes::DownloadView;

    const AGENT: &str = "test-agent";

    fn recipe(id: &str, title: &str, state: &str, fit: &str) -> Value {
        json!({ "id": format!("llama_cpp/recipe:{id}"), "provider": "llama_cpp", "source": "recipe",
            "recipe": { "id": id, "title": title, "state": state, "fit": fit } })
    }

    fn on_node(mut entry: Value) -> Value {
        entry["node_id"] = json!("peer-1");
        entry["node_label"] = json!("build-laptop");
        if entry.get("recipe").is_some() {
            entry["recipe"]["origin"] = json!("peer");
        }
        entry
    }

    /// The fixture's providers and `entries`, by source: name, models and what is apart.
    fn sources(store: &mut AgentsStore) -> Vec<(String, Vec<String>, Vec<String>)> {
        let mut models = store.models(AGENT).to_vec();
        store.sort_for_sources(AGENT, &mut models);
        let ids = |models: &[Model]| models.iter().map(|m| m.model.clone()).collect();
        store
            .models_by_source(AGENT, models)
            .iter()
            .map(|s| (s.name.clone(), ids(&s.models), ids(&s.apart)))
            .collect()
    }

    fn store(entries: Value) -> AgentsStore {
        let mut store = crate::store::launch::models_fixture(0);
        crate::store::launch::add_models_for_test(&mut store, entries);
        store
    }

    #[test]
    fn models_stand_where_they_can_be_used_and_downloads_apart() {
        let mut store = store(json!([
            recipe("big", "Big", "missing", "no"),
            recipe("small", "Small", "missing", "yes"),
            recipe("unknown", "Another", "missing", "unknown"),
            on_node(recipe("there", "There", "ready", "yes")),
            on_node(recipe("absent", "Absent", "missing", "yes")),
            on_node(json!({ "id": "anthropic/claude-x", "provider": "anthropic" })),
            { "id": "llama_cpp/file.gguf", "provider": "llama_cpp", "source": "cached" },
            recipe("tight", "Tight", "ready", "no"),
        ]));
        let s = |list: &[&str]| list.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let found = sources(&mut store);
        let names: Vec<&str> = found.iter().map(|(name, ..)| name.as_str()).collect();
        assert_eq!(
            names,
            [
                "anthropic",
                "openai",
                "google",
                "This machine",
                "build-laptop",
                "Download"
            ]
        );
        // What is on the disk is usable, also when it asks for more; recipes before files.
        assert_eq!(found[3].1, s(&["recipe:tight", "file.gguf"]));
        assert_eq!(found[4].1, s(&["claude-x", "recipe:there"]));
        assert_eq!(found[4].2, s(&["recipe:absent"]));
        // An unknown fit is not a "no".
        assert_eq!(found[5].1, s(&["recipe:unknown", "recipe:small"]));
        assert_eq!(found[5].2, s(&["recipe:big"]));
    }

    #[test]
    fn a_download_leads_and_its_failure_stays_in_view() {
        let mut store = store(json!([
            recipe("a", "A", "missing", "yes"),
            recipe("big", "Big", "missing", "no"),
        ]));
        let set = |store: &mut AgentsStore, view| {
            let rt = store.runtime.get_mut(AGENT).unwrap();
            rt.models_state.recipes.downloads.insert("big".into(), view);
        };
        set(
            &mut store,
            DownloadView::Downloading {
                done: 1,
                total: None,
            },
        );
        let download = sources(&mut store).pop().unwrap();
        assert_eq!(download.1, ["recipe:big", "recipe:a"]);
        set(&mut store, DownloadView::Failed("lost".into()));
        let download = sources(&mut store).pop().unwrap();
        assert_eq!(download.1, ["recipe:a", "recipe:big"]);
        assert!(download.2.is_empty());
    }
}
