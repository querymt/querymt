---
id: agent-providers
title: The providers package (querymt-agent-providers)
description: How the providers package plugs into the agent runtime as three extensions (auth, models, recipes), what it owns (provider accounts and OAuth, the model inventory and catalog, model recipes and their downloads) and which kernel items it calls.
tags: providers, oauth, models, recipes, extension
knowledge_paths: ["crates/agent-providers/src/*.rs", "crates/agent-providers/src/auth/*.rs", "crates/agent-providers/src/auth/service/*.rs", "crates/agent-providers/src/recipes/*.rs"]
knowledge_sources: ["crates/agent-providers/src/lib.rs", "crates/agent-providers/src/ext_auth.rs", "crates/agent-providers/src/ext_models.rs", "crates/agent-providers/src/ext_recipes.rs", "crates/agent-providers/src/model_inventory.rs", "crates/agent-providers/src/recipes.rs", "crates/agent-providers/src/recipe_downloads.rs"]
---

# The providers package

`querymt-agent-providers` (lib `querymt_agent_providers`, features `oauth` and `plugin-loaders`,
which `querymt-agent` forwards) holds the provider accounts and their OAuth flows, the model
inventory and the catalog, and the model recipes with their downloads. It was `auth/`,
`model_inventory.rs`, `model_registry.rs`, `session/recipes*` and the `ext_auth`, `ext_models`,
`ext_recipes`, `ext_providers` and `recipe_downloads` files of `querymt-agent-runtime`; the
runtime has no `querymt-recipes` dependency any more. Log and tracing targets start with
`querymt_agent_providers::`.

## How it plugs in

- `crates/agent-providers/src/lib.rs` returns the three `ExtensionFactory` values of
  `extensions()` in this order: `Auth`, `Models`, `Recipes`. The composition root
  (`crates/agent/src/lib.rs`, `extensions()`) lists them after the worktree and before the mesh,
  which reads the local models through the kernel's `LocalModels` port.
- The OAuth service and the model inventory are built once per runtime from its configuration and
  kept in the runtime's state map; `ModelInventory::of(&runtime)` finds the inventory. The recipes
  extension provides the kernel's `ModelSelection` port and the pins the provider asks for; its
  service is kept with the agent's `SessionProvider` (`RecipeState::of`).
- A member derived from a runtime that has the recipes extension gets the same three extensions
  (`ProvidersMember`). A derived member is not started, so `ProvidersMember` gives its inventory
  the model sources and the announcer once the member is built.
- The download sends `querymt/recipes/downloadProgress` through the `Notifier` that
  `b.notification::<DownloadProgress>()` returned at install.

## What stays in the kernel

`mcp_auth.rs` (the MCP credential store and its helpers), `session/oauth_key_resolver.rs`, the
`ModelSelection`, `LocalModels` and `ModelSource` ports and `SessionProvider` stay in
`querymt-agent-runtime`. The package calls two `SessionProvider` items (`provider_resolver`,
`catalog_listing_config`) and a few `test-support` items (`ModelSelectionRequest::new`,
`SessionConfigProjection::options`, the `*_for_tests` functions).

## Tests

Run `cargo t-providers`. The package's tests use the runtime's `test-support` fixtures. The mesh
package dev-depends on this package for seven tests that build a runtime with the real inventory
(design D1, deviations.md DEV-135); no production code of the mesh names it, and the package does
not depend on the mesh.
