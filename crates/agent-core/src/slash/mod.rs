//! Slash-command items that the kernel, the worktree package and the skills
//! package share (design D1): the built-in commands (`/compact`, `/worktree`)
//! with their one parser, and the catalog descriptor every command carries.
//! Discovery, the registry and expansion of user commands stay in skills.

pub mod builtin;
pub mod descriptor;
