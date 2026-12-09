//! Saved recipes: the files `<dir>/<id>.toml`, and lookup of an id over saved recipes and
//! catalogs.

use std::path::{Path, PathBuf};

use crate::catalog::Catalog;
use crate::document::{Recipe, RecipeError};

/// A file in the recipes folder that is not a usable recipe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub file: String,
    pub error: String,
}

/// The saved recipes, and what was wrong with the other files.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Loaded {
    pub recipes: Vec<Recipe>,
    pub problems: Vec<Problem>,
}

/// What [`Store::save`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveOutcome {
    Created,
    /// The identical document was already saved.
    Unchanged,
    Replaced,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("a different recipe with the id `{0}` is already saved; ask to replace it")]
    Exists(String),
    #[error("{0}")]
    Io(String),
}

/// Where a looked-up recipe came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Saved,
    Catalog(String),
}

/// A recipe found by id.
#[derive(Debug, Clone, Copy)]
pub struct Found<'a> {
    pub recipe: &'a Recipe,
    pub source: &'a Source,
}

/// Saved recipes in one folder (`<config_dir>/recipes` in production).
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// `<config_dir>/recipes`.
    pub fn default_dir() -> Option<PathBuf> {
        querymt_utils::providers::config_dir()
            .ok()
            .map(|dir| dir.join("recipes"))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn path_of(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.toml"))
    }

    /// Read every `*.toml` file of the folder. A missing folder holds no recipes.
    pub fn load(&self) -> Loaded {
        let mut loaded = Loaded::default();
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return loaded;
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "toml"))
            .collect();
        files.sort();
        for path in files {
            let file = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let stem = path
                .file_stem()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let text = match std::fs::read_to_string(&path) {
                Ok(text) => text,
                Err(e) => {
                    loaded.problems.push(Problem {
                        file,
                        error: e.to_string(),
                    });
                    continue;
                }
            };
            match Recipe::parse(&text) {
                Ok(recipe) if recipe.id == stem => loaded.recipes.push(recipe),
                Ok(recipe) => loaded.problems.push(Problem {
                    error: format!(
                        "the file is named `{file}` but the recipe's id is `{}`",
                        recipe.id
                    ),
                    file,
                }),
                Err(e) => loaded.problems.push(Problem {
                    file,
                    error: e.to_string(),
                }),
            }
        }
        loaded
    }

    /// The saved recipe `id`, if there is a valid one.
    pub fn get(&self, id: &str) -> Option<Recipe> {
        let text = std::fs::read_to_string(self.path_of(id)).ok()?;
        Recipe::parse(&text).ok().filter(|r| r.id == id)
    }

    /// Write the exact document of `recipe` under its id. A different saved document with the
    /// same id is kept unless `replace` is set; the identical one is left alone.
    pub fn save(&self, recipe: &Recipe, replace: bool) -> Result<SaveOutcome, StoreError> {
        let path = self.path_of(&recipe.id);
        let existed = match std::fs::read_to_string(&path) {
            Ok(existing) if existing == recipe.raw => return Ok(SaveOutcome::Unchanged),
            Ok(_) => {
                if !replace {
                    return Err(StoreError::Exists(recipe.id.clone()));
                }
                true
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(StoreError::Io(format!("{}: {e}", path.display()))),
        };
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| StoreError::Io(format!("{}: {e}", self.dir.display())))?;
        let tmp = self.dir.join(format!(".{}.tmp", recipe.id));
        std::fs::write(&tmp, recipe.raw.as_bytes())
            .and_then(|()| std::fs::rename(&tmp, &path))
            .map_err(|e| StoreError::Io(format!("{}: {e}", path.display())))?;
        Ok(if existed {
            SaveOutcome::Replaced
        } else {
            SaveOutcome::Created
        })
    }

    /// Delete the saved recipe `id`. `Ok(false)` when none was saved, and for a text that is not
    /// a recipe id (so `../x` cannot name a file outside the folder).
    pub fn remove(&self, id: &str) -> Result<bool, StoreError> {
        if !crate::document::valid_id(id) {
            return Ok(false);
        }
        match std::fs::remove_file(self.path_of(id)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(StoreError::Io(format!(
                "{}: {e}",
                self.path_of(id).display()
            ))),
        }
    }
}

/// Look `id` up in the saved recipes first, then in the catalogs in their order.
pub fn find<'a>(
    id: &str,
    saved: &'a [Recipe],
    catalogs: &'a [Catalog],
) -> Result<Found<'a>, RecipeError> {
    const SAVED: Source = Source::Saved;
    if let Some(recipe) = saved.iter().find(|r| r.id == id) {
        return Ok(Found {
            recipe,
            source: &SAVED,
        });
    }
    // Catalog sources are built on demand; keep them alive in the catalog.
    for catalog in catalogs {
        if let Some(recipe) = catalog.recipes.iter().find(|r| r.id == id) {
            return Ok(Found {
                recipe,
                source: &catalog.source,
            });
        }
    }
    Err(RecipeError::general(format!(
        "no recipe with the id `{id}` is saved or in a catalog"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::fixtures::doc;

    fn recipe(id: &str, title: &str) -> Recipe {
        Recipe::parse(&doc("").replace("qwen4-q4", id).replace("Qwen4 Q4", title)).unwrap()
    }

    #[test]
    fn id_found_in_saved_recipes_first() {
        let saved = vec![recipe("qwen4-q4", "Saved")];
        let catalogs = vec![Catalog::new("querymt", vec![recipe("qwen4-q4", "Catalog")])];
        let found = find("qwen4-q4", &saved, &catalogs).unwrap();
        assert_eq!(found.recipe.title, "Saved");
        assert_eq!(*found.source, Source::Saved);
    }

    #[test]
    fn id_found_in_a_catalog() {
        let catalogs = vec![Catalog::new("querymt", vec![recipe("other", "Catalog")])];
        let found = find("other", &[], &catalogs).unwrap();
        assert_eq!(*found.source, Source::Catalog("querymt".into()));
    }

    #[test]
    fn unknown_id() {
        let error = find("no-such-recipe", &[], &[]).unwrap_err();
        assert!(error.message.contains("no-such-recipe"), "{error}");
    }

    #[test]
    fn saved_recipe_is_found_by_id() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("recipes"));
        let r = recipe("qwen4-q4", "Qwen4");
        assert_eq!(store.save(&r, false).unwrap(), SaveOutcome::Created);
        let text = std::fs::read_to_string(dir.path().join("recipes/qwen4-q4.toml")).unwrap();
        assert_eq!(text, r.raw);
        let loaded = store.load();
        assert!(loaded.problems.is_empty());
        let found = find("qwen4-q4", &loaded.recipes, &[]).unwrap();
        assert_eq!(found.recipe.digest, r.digest);
    }

    #[test]
    fn invalid_file_in_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        store.save(&recipe("good", "Good"), false).unwrap();
        std::fs::write(
            dir.path().join("broken.toml"),
            "format = 1\nid = \"broken\"\n",
        )
        .unwrap();
        let loaded = store.load();
        assert_eq!(loaded.recipes.len(), 1);
        assert_eq!(loaded.problems.len(), 1);
        assert_eq!(loaded.problems[0].file, "broken.toml");
        assert!(loaded.problems[0].error.contains("title"));
    }

    #[test]
    fn file_name_differs_from_id() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        std::fs::write(dir.path().join("a.toml"), recipe("b", "B").raw).unwrap();
        let loaded = store.load();
        assert!(loaded.recipes.is_empty());
        assert_eq!(loaded.problems.len(), 1);
        assert!(loaded.problems[0].file.contains("a.toml"));
        assert!(loaded.problems[0].error.contains('b'));
        assert!(loaded.problems[0].error.contains("a.toml"));
    }

    #[test]
    fn different_recipe_with_a_saved_id() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let first = recipe("qwen4-q4", "First");
        store.save(&first, false).unwrap();
        let error = store
            .save(&recipe("qwen4-q4", "Second"), false)
            .unwrap_err();
        assert!(error.to_string().contains("qwen4-q4"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("qwen4-q4.toml")).unwrap(),
            first.raw
        );
        // Asking to replace does replace.
        let second = recipe("qwen4-q4", "Second");
        assert_eq!(store.save(&second, true).unwrap(), SaveOutcome::Replaced);
        assert_eq!(store.get("qwen4-q4").unwrap().title, "Second");
    }

    #[test]
    fn same_recipe_saved_twice() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let r = recipe("qwen4-q4", "Qwen4");
        store.save(&r, false).unwrap();
        assert_eq!(store.save(&r, false).unwrap(), SaveOutcome::Unchanged);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("qwen4-q4.toml")).unwrap(),
            r.raw
        );
        assert!(store.remove("qwen4-q4").unwrap());
        assert!(!store.remove("qwen4-q4").unwrap());
    }

    #[test]
    fn remove_ignores_a_text_that_is_not_an_id() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside.toml");
        std::fs::write(&outside, "x").unwrap();
        let store = Store::new(dir.path().join("recipes"));
        std::fs::create_dir_all(dir.path().join("recipes")).unwrap();
        assert!(!store.remove("../outside").unwrap());
        assert!(outside.exists());
    }
}
