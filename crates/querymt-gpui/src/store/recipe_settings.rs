//! What a recipe and its variants set (`querymt/recipes/get`), read once per recipe and
//! kept for the connection. The model list does not say it, and a variant's name does not
//! either: only the settings tell that a variant does not think.

use std::collections::HashMap;

use gpui_kit::Context;
use serde_json::{Map, Value, json};

use super::{AgentsStore, Model};

/// The options a recipe sets, and what each of its variants sets on top, key by key.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct RecipeSettings {
    sets: Map<String, Value>,
    variants: HashMap<String, Map<String, Value>>,
}

impl RecipeSettings {
    /// The answer of `querymt/recipes/get`.
    fn parse(answer: &Value) -> Self {
        let sets = |v: &Value| v.get("sets").and_then(Value::as_object).cloned();
        let recipe = &answer["recipe"];
        let variants = recipe["variants"].as_array().into_iter().flatten();
        Self {
            sets: sets(recipe).unwrap_or_default(),
            variants: variants
                .filter_map(|v| Some((v["id"].as_str()?.to_owned(), sets(v).unwrap_or_default())))
                .collect(),
        }
    }

    fn get(&self, variant: Option<&str>, key: &str) -> Option<&Value> {
        variant
            .and_then(|id| self.variants.get(id)?.get(key))
            .or_else(|| self.sets.get(key))
    }
}

/// What one option of a recipe sets.
pub(crate) struct OptionSettings(Map<String, Value>);

impl OptionSettings {
    /// What it changes, in words, from the settings the app knows; `None` when it knows none
    /// of them.
    pub(crate) fn sentence(&self) -> Option<String> {
        let sets = &self.0;
        let mut words: Vec<String> = Vec::new();
        match sets.get("enable_thinking").and_then(Value::as_bool) {
            Some(false) => words.push("Answers at once, without thinking first.".into()),
            Some(true) => words.push("Thinks before it answers.".into()),
            None => {}
        }
        if sets.get("speculative").is_some_and(|v| !v.is_null()) {
            words.push("Guesses words ahead. Often faster, not on every machine.".into());
        }
        if sets.get("text_only") == Some(&json!(true)) {
            words.push("Reads text only, no images.".into());
        }
        if let Some(tokens) = sets.get("n_ctx").and_then(Value::as_u64) {
            words.push(format!("Context of {}K tokens.", tokens / 1024));
        }
        let sampling: Vec<String> = [
            "temperature",
            "top_p",
            "top_k",
            "min_p",
            "presence_penalty",
            "repeat_penalty",
        ]
        .iter()
        .filter_map(|key| Some(format!("{} {}", key.replace('_', " "), sets.get(*key)?)))
        .collect();
        if !sampling.is_empty() {
            words.push(if words.is_empty() {
                format!("Own sampling: {}.", sampling.join(", "))
            } else {
                "Own sampling.".into()
            });
        }
        (!words.is_empty()).then(|| words.join(" "))
    }

    /// The settings as they are, one per line.
    pub(crate) fn text(&self) -> String {
        let line = |(key, value): (&String, &Value)| format!("{key} = {value}");
        self.0.iter().map(line).collect::<Vec<_>>().join("\n")
    }
}

impl AgentsStore {
    /// What the variant `info` stands for sets, when its recipe's settings were read.
    pub(crate) fn option_settings(
        &self,
        agent: &str,
        info: &super::recipes::RecipeInfo,
    ) -> Option<OptionSettings> {
        let recipes = &self.runtime(agent)?.models_state.recipes;
        let settings = recipes.settings.get(&info.id)?.as_ref()?;
        let (variant, _) = info.variant.as_ref().filter(|_| !info.is_peer())?;
        Some(OptionSettings(settings.variants.get(variant)?.clone()))
    }

    /// Why the reasoning effort has no effect with `m`: a llama.cpp recipe whose settings turn
    /// thinking off is given none. `None` when it has, or when that is not known: a recipe
    /// on another machine, settings not read yet, any other model.
    pub(crate) fn effort_unused(&self, agent: &str, m: &Model) -> Option<String> {
        let info = m.recipe().filter(|_| m.node_id.is_none())?;
        let settings = self
            .runtime(agent)?
            .models_state
            .recipes
            .settings
            .get(&info.id)?
            .as_ref()?;
        let variant = info.variant.as_ref();
        let thinks = settings.get(variant.map(|(id, _)| id.as_str()), "enable_thinking");
        if !info.provider_type.starts_with("llama_cpp") || thinks != Some(&json!(false)) {
            return None;
        }
        Some(match variant {
            Some((_, name)) => format!("No effect: “{name}” does not think."),
            None => "No effect: this recipe does not think.".to_string(),
        })
    }

    /// `m` is a recipe of this machine whose settings were not asked for yet.
    pub(crate) fn wants_recipe_settings(&self, agent: &str, m: &Model) -> bool {
        let known = |id: &str| {
            self.runtime(agent)
                .is_some_and(|rt| rt.models_state.recipes.settings.contains_key(id))
        };
        m.node_id.is_none()
            && m.recipe_text("id").is_some_and(|id| !known(id))
            && self.supports_recipes(agent)
    }

    /// Read what the recipe of `m` sets, once.
    pub(crate) fn load_recipe_settings(&mut self, agent: &str, m: &Model, cx: &mut Context<Self>) {
        if !self.wants_recipe_settings(agent, m) {
            return;
        }
        let id = m.recipe_text("id").unwrap_or_default().to_owned();
        let request = self.recipe_call(agent, "querymt/recipes/get", json!({ "id": id }));
        let (Some(rt), Some(request)) = (self.runtime.get_mut(agent), request) else {
            return;
        };
        rt.models_state.recipes.settings.insert(id.clone(), None);
        let (agent, generation) = (agent.to_owned(), rt.connection.generation);
        let task = cx.spawn(async move |this, cx| {
            let Ok(answer) = request.await else { return };
            let _ = this.update(cx, |s, cx| {
                if let Some(rt) = s.live(&agent, generation) {
                    let settings = RecipeSettings::parse(&answer);
                    rt.models_state.recipes.settings.insert(id, Some(settings));
                    cx.notify();
                }
            });
        });
        rt.connection.tasks.push(task);
    }

    /// The recipe `id` was replaced or removed: what it sets is read again when needed.
    pub(crate) fn forget_recipe_settings(&mut self, agent: &str, id: &str) {
        if let Some(rt) = self.runtime.get_mut(agent) {
            rt.models_state.recipes.settings.remove(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sentence_comes_from_the_settings() {
        let sentence = |sets: Value| OptionSettings(sets.as_object().unwrap().clone()).sentence();
        assert_eq!(
            sentence(json!({ "enable_thinking": false, "temperature": 0.7 })).as_deref(),
            Some("Answers at once, without thinking first. Own sampling.")
        );
        assert_eq!(
            sentence(json!({ "top_p": 0.95 })).as_deref(),
            Some("Own sampling: top p 0.95.")
        );
        assert_eq!(
            sentence(json!({ "n_ctx": 393216 })).as_deref(),
            Some("Context of 384K tokens.")
        );
        assert_eq!(sentence(json!({ "fit_min_ctx": 16384 })), None);
    }

    /// A variant overrides the recipe key by key; a name says nothing.
    #[test]
    fn only_settings_say_that_the_effort_is_not_used() {
        const AGENT: &str = "test-agent";
        let entry = |id: &str, variant: Option<&str>, extra: Value| {
            let mut v = json!({ "id": format!("llama_cpp/{id}{}", variant.unwrap_or_default()),
                "provider": "llama_cpp", "recipe": { "id": id, "provider_type": "llama_cpp" } });
            if let Some(variant) = variant {
                v["recipe"]["variant"] = json!({ "id": variant, "name": "No thinking" });
            }
            for (key, value) in extra.as_object().unwrap() {
                v[key] = value.clone();
            }
            v
        };
        let mut store = crate::store::launch::models_fixture(0);
        let before = store.models(AGENT).len();
        let models = json!([
            entry("a", None, json!({})),
            entry("a", Some("off"), json!({})),
            entry("a", Some("fast"), json!({})),
            entry("b", None, json!({})),
            entry("b", Some("on"), json!({})),
            entry("a", Some("off"), json!({ "node_id": "peer-1" })),
            entry("unread", Some("off"), json!({})),
        ]);
        crate::store::launch::add_models_for_test(&mut store, models);
        let answer = |sets: Value, variants: Value| {
            let recipe = json!({ "recipe": { "sets": sets, "variants": variants } });
            Some(RecipeSettings::parse(&recipe))
        };
        let rt = store.runtime.get_mut(AGENT).unwrap();
        rt.models_state.recipes.settings.extend([
            (
                "a".into(),
                answer(
                    json!({ "n_ctx": 4096 }),
                    json!([{ "id": "off", "sets": { "enable_thinking": false } },
                           { "id": "fast", "sets": { "temperature": 0.3 } }]),
                ),
            ),
            (
                "b".into(),
                answer(
                    json!({ "enable_thinking": false }),
                    json!([{ "id": "on", "sets": { "enable_thinking": true } }]),
                ),
            ),
            ("unread".into(), None),
        ]);
        let unused: Vec<bool> = store.models(AGENT)[before..]
            .iter()
            .map(|m| store.effort_unused(AGENT, m).is_some())
            .collect();
        assert_eq!(unused, [false, true, false, true, false, false, false]);
    }
}
