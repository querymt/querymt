//! Facade integration tests, merged into one test binary (`it`) so that the
//! build compiles and links a single target instead of one per file.

mod capabilities_golden;
mod config_baseline;
mod delegation_acp_tests;
mod delegation_fixtures;
#[cfg(feature = "remote")]
mod delegation_loop_mesh_tests;
#[cfg(feature = "remote")]
mod delegation_mesh_tests;
mod dotagents_manifest_preview_test;
mod dotagents_runtime_e2e_test;
#[cfg(feature = "remote")]
mod handle_mesh_tests;
mod hybrid_id_scheme_test;
#[cfg(feature = "remote")]
mod lan_mesh_capabilities;
#[cfg(feature = "remote")]
mod member_mesh_join;
mod member_skills;
mod model_switching_preserves_system_prompt_test;
#[cfg(feature = "remote")]
mod remote_members;
#[cfg(feature = "remote")]
mod remote_setup_tests;
mod repository_knowledge_matrix;
#[cfg(feature = "remote")]
mod root_mesh_tests;
#[cfg(feature = "remote")]
mod schedule_mesh;
mod set_planning_context_preserves_custom_params_test;
mod skill_approval_through_the_planner;
mod skill_session_tools;
mod skill_tool_calls;
mod target_registry_tests;

// Tests never touch the user's home: the test binary gets a scratch home and an
// in-memory credential store before `main` (`querymt_utils::test_home`).
#[cfg(test)]
#[ctor::ctor(unsafe)]
fn isolate_test_home() {
    querymt_utils::test_home::isolate();
}
