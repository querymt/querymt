//! What each feature gives a member runtime (design D3, task 7.8): the
//! installers of the skills, middleware, worktree and repository knowledge
//! delivery features. The hooks give a member nothing (a member has had no
//! hooks of its own at any time) and the mesh's installer is the mesh
//! package's. Written the way the features' extensions will provide them:
//! one [`MemberInstaller`] each, listed in the order the parts were applied
//! before they were installers.

use crate::config::{MemberBuildSpec, RuntimeScope};
use crate::delegation::member::DelegateBuildParams;
use crate::extension::{
    AgentRuntimeBuilder, Extension, ExtensionId, InstallError, MemberBuilder, MemberInstaller,
};
use std::path::PathBuf;
use std::sync::Arc;

/// The repository knowledge a runtime shares with its members.
pub type SharedRepositoryKnowledge = Arc<crate::knowledge::repository::RepositoryKnowledgeRegistry>;

fn failed(
    extension: &'static str,
    error: impl Into<Box<dyn std::error::Error + Send + Sync>>,
) -> InstallError {
    InstallError::Failed {
        extension: ExtensionId::new(extension),
        source: error.into(),
    }
}

/// The member's skill catalog, from its own `skills` configuration and
/// tool selection (every scope).
struct SkillsMember {
    project_root: PathBuf,
}

impl MemberInstaller for SkillsMember {
    fn install_member(
        &self,
        member: &MemberBuildSpec,
        builder: &mut MemberBuilder,
    ) -> Result<(), InstallError> {
        if let Some(catalog) = crate::skills::SkillCatalog::for_agent(
            member.skills.as_ref(),
            &member.tools,
            &self.project_root,
        ) {
            builder.configure(|config| config.with_skill_catalog(catalog));
        }
        Ok(())
    }
}

/// The member's middleware: its configured entries and the shared defaults,
/// through the assembly path of `AgentBuilder::build`.
struct MiddlewareMember;

impl MemberInstaller for MiddlewareMember {
    fn install_member(
        &self,
        member: &MemberBuildSpec,
        builder: &mut MemberBuilder,
    ) -> Result<(), InstallError> {
        if member.scope != RuntimeScope::Inherit {
            return Ok(());
        }
        apply_middleware_from_config(builder.config_mut(), &member.middleware)
            .map_err(|error| failed("middleware", error))
    }
}

/// The runtime's workspace service, shared with the member.
struct WorktreeMember {
    service: Option<Arc<crate::worktree::WorkspaceService>>,
}

impl MemberInstaller for WorktreeMember {
    fn install_member(
        &self,
        member: &MemberBuildSpec,
        builder: &mut MemberBuilder,
    ) -> Result<(), InstallError> {
        if member.scope == RuntimeScope::Inherit
            && let Some(service) = self.service.clone()
        {
            builder.configure(|config| config.with_workspace_service(service));
        }
        Ok(())
    }
}

/// The runtime's repository knowledge, shared with the member, and the
/// member's own delivery override.
struct KnowledgeMember {
    registry: Option<SharedRepositoryKnowledge>,
    retrieval_usable: Arc<std::sync::atomic::AtomicUsize>,
}

impl MemberInstaller for KnowledgeMember {
    fn install_member(
        &self,
        member: &MemberBuildSpec,
        builder: &mut MemberBuilder,
    ) -> Result<(), InstallError> {
        if member.scope == RuntimeScope::Inherit {
            let registry = self.registry.clone();
            let delivery = member.repository_delivery.clone();
            let marker = self.retrieval_usable.clone();
            builder.configure(|config| {
                config
                    .with_repository_knowledge(registry)
                    .with_repository_delivery_override(delivery)
                    .with_repository_retrieval_marker(marker)
            });
        }
        Ok(())
    }
}

/// The installers of the features that live in this package, in the order
/// their parts were applied to a member: skills, middleware, worktree,
/// repository knowledge delivery.
#[must_use]
pub fn in_place_member_installers(params: &DelegateBuildParams) -> Vec<Arc<dyn MemberInstaller>> {
    vec![
        Arc::new(SkillsMember {
            project_root: params.skills_project_root.clone(),
        }),
        Arc::new(MiddlewareMember),
        Arc::new(WorktreeMember {
            service: params.workspace_service.clone(),
        }),
        Arc::new(KnowledgeMember {
            registry: params.repository_knowledge.clone(),
            retrieval_usable: params.repository_retrieval_usable.clone(),
        }),
    ]
}

/// The mesh's part of a member: the extensions the composition root lists
/// for members (the mesh's, which a member needs to join the mesh) and the
/// mesh the member joins when the runtime has joined one. It is the mesh
/// extension's installer in everything but its package: the mesh package
/// takes it over with task 7.9, when `set_member_mesh` goes.
#[derive(Default)]
pub(crate) struct CompositionMember {
    extensions: parking_lot::Mutex<Option<crate::extension::MemberExtensions>>,
    mesh: Arc<parking_lot::Mutex<Option<Arc<dyn crate::extension::MemberMesh>>>>,
}

impl CompositionMember {
    pub(crate) fn set_extensions(&self, make: Option<crate::extension::MemberExtensions>) {
        *self.extensions.lock() = make;
    }

    pub(crate) fn set_mesh(&self, mesh: Option<Arc<dyn crate::extension::MemberMesh>>) {
        *self.mesh.lock() = mesh;
    }
}

impl MemberInstaller for CompositionMember {
    fn install_member(
        &self,
        _member: &MemberBuildSpec,
        builder: &mut MemberBuilder,
    ) -> Result<(), InstallError> {
        let make = self.extensions.lock().clone();
        for factory in make.map(|make| make()).unwrap_or_default() {
            builder.extension(factory);
        }
        // The mesh is read once the member is built, as `build_local_member`
        // did, so a mesh joined while the member was being built is joined.
        let mesh = self.mesh.clone();
        builder.after_build(move |member| {
            let joined = mesh.lock().clone();
            if let Some(mesh) = joined {
                mesh.join(member);
            }
        });
        Ok(())
    }
}

/// Provides the installers of a runtime on its `MemberInstaller` port.
pub(crate) struct MemberInstallers {
    pub(crate) installers: Vec<Arc<dyn MemberInstaller>>,
}

impl Extension for MemberInstallers {
    fn id(&self) -> ExtensionId {
        ExtensionId::new("member installers")
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        for installer in &self.installers {
            b.ports().member_installer(installer.clone());
        }
        Ok(())
    }
}

/// Applies middleware from config entries (plus the shared defaults) to a builder.
///
/// Uses the same assembly path as `AgentBuilder::build`, so an invalid entry
/// fails identically for single agents, planners and delegates.
///
/// # Errors
///
/// Fails when an entry has an unknown type or invalid configuration.
fn apply_middleware_from_config(
    builder: &mut crate::agent::agent_config_builder::AgentConfigBuilder,
    entries: &[crate::config::MiddlewareEntry],
) -> anyhow::Result<()> {
    use crate::agent::agent_config_builder::AgentConfigBuilder;
    use crate::config::RuntimeExecutionPolicy;

    // Lightweight snapshot of the config built so far: factories only read the
    // compaction policy, event journal/sink and tool registry from it.
    let ephemeral_policy = RuntimeExecutionPolicy {
        compaction: builder.compaction_config().clone(),
        ..Default::default()
    };
    let factory_config = AgentConfigBuilder::from_provider(
        builder.storage().clone(),
        builder.provider().clone(),
        builder.event_journal(),
    )
    .with_execution_policy(ephemeral_policy)
    .with_tool_registry(builder.tool_registry_snapshot())
    .build();

    let existing = builder.middleware_snapshot();
    for driver in crate::middleware::build_from_entries(entries, &existing, &factory_config)? {
        builder.push_middleware(driver);
    }
    Ok(())
}
