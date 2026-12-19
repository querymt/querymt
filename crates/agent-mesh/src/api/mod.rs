//! The mesh's part of the public API; `querymt-agent` re-exports it next to
//! `Agent`.

pub mod mesh;

pub use mesh::{AgentMesh, MeshJoinOutcome, MeshLeaveOutcome, MeshSpec};
