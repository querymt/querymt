//! What each feature gives a member runtime (design D3, task 7.8): the
//! installers of the skills, middleware, worktree and repository knowledge
//! delivery features. The hooks give a member nothing (a member has had no
//! hooks of its own at any time) and the mesh's installer is the mesh
//! package's. Each feature's in-place extension registers its own
//! [`MemberInstaller`] on the runtime's port and takes its inputs from the
//! runtime's configuration when it is installed; a member is derived by
//! running the port of its parent. The port lists the installers in the order
//! the parts were applied before they were installers: skills, middleware,
//! worktree, repository knowledge delivery (the order the extensions are
//! installed in, `LocalAgentHandle::default_extensions`).

use crate::agent::agent_config::AgentConfig;
use crate::config::{MemberBuildSpec, RuntimeScope};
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

/// An in-place extension that contributes one installer to the port. A
/// runtime without a roster derives no members and provides none.
struct Installs {
    id: &'static str,
    installer: Arc<dyn MemberInstaller>,
}

impl Extension for Installs {
    fn id(&self) -> ExtensionId {
        ExtensionId::new(self.id)
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        b.ports().member_installer(self.installer.clone());
        Ok(())
    }
}

/// Whether the runtime derives members: the composition root listed an
/// extension that provides the member-runtimes port (the delegation
/// extension `members`, which every root that has a roster lists). Only
/// such a runtime registers the installers; a member derives no members.
pub(crate) fn derives_members(extras: &[Arc<dyn Extension>]) -> bool {
    extras
        .iter()
        .any(|extension| extension.id().as_str() == MEMBER_RUNTIMES_EXTENSION)
}

/// The id of the extension that provides the member-runtimes port, as the
/// composition root lists it (`delegation::members`).
const MEMBER_RUNTIMES_EXTENSION: &str = "members";

fn installs(
    derives_members: bool,
    id: &'static str,
    installer: impl FnOnce() -> Arc<dyn MemberInstaller>,
) -> Option<Arc<dyn Extension>> {
    derives_members.then(|| {
        Arc::new(Installs {
            id,
            installer: installer(),
        }) as Arc<dyn Extension>
    })
}

/// The skills extension's installer: the members' skill catalogs, from the
/// folder the runtime discovers skills in.
pub(crate) fn skills_installs(
    derives_members: bool,
    config: &AgentConfig,
) -> Option<Arc<dyn Extension>> {
    installs(derives_members, "member skills", || {
        Arc::new(SkillsMember {
            project_root: config.project_root.clone(),
        })
    })
}

/// The middleware extension's installer.
pub(crate) fn middleware_installs(derives_members: bool) -> Option<Arc<dyn Extension>> {
    installs(derives_members, "member middleware", || {
        Arc::new(MiddlewareMember)
    })
}

/// The worktree extension's installer: the runtime's workspace service.
pub(crate) fn worktree_installer(
    derives_members: bool,
    config: &AgentConfig,
) -> Option<Arc<dyn MemberInstaller>> {
    derives_members.then(|| {
        Arc::new(WorktreeMember {
            service: config.workspace_service(),
        }) as Arc<dyn MemberInstaller>
    })
}

/// The repository knowledge delivery extension's installer: the runtime's
/// registry and retrieval marker.
pub(crate) fn knowledge_installs(
    derives_members: bool,
    config: &AgentConfig,
) -> Option<Arc<dyn Extension>> {
    installs(derives_members, "member knowledge delivery", || {
        Arc::new(KnowledgeMember {
            registry: config.repository_knowledge.clone(),
            retrieval_usable: config.repository_retrieval_usable.clone(),
        })
    })
}

/// What a member of a roster that belongs to no runtime gets (the standalone
/// rosters of tests): the skills and the mesh's part.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn standalone_installers(
    composition: Arc<CompositionMember>,
) -> Vec<Arc<dyn MemberInstaller>> {
    vec![
        Arc::new(SkillsMember {
            project_root: ".".into(),
        }),
        composition,
    ]
}

/// The extension that registers the mesh's part of a member. The root's
/// build adds it to the extensions of the runtime, after the ones above and
/// before the composition root's own.
pub(crate) fn composition_installs(composition: Arc<CompositionMember>) -> Arc<dyn Extension> {
    Arc::new(Installs {
        id: "member mesh",
        installer: composition,
    })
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
