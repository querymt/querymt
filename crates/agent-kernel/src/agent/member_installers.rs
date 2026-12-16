//! What the kernel's own features give a member runtime (design D3, task
//! 7.8): the installer of the repository knowledge delivery. The installers of
//! the skills, the middleware and the mesh are their packages' (the
//! middleware's takes the table the root's drivers were assembled from, task
//! 8.8); the hooks give a member nothing (a member has had no hooks of its own
//! at any time). Each feature's extension registers its own
//! [`MemberInstaller`] on the runtime's port; a member is derived by running
//! the port of its parent, in the order the extensions are installed in
//! (`Core::default_extensions`: this one, then the composition root's).

use crate::agent::agent_config::KernelContext;
use crate::config::{MemberBuildSpec, RuntimeScope};
use crate::extension::{
    AgentRuntimeBuilder, Extension, ExtensionId, InstallError, MemberBuilder, MemberInstaller,
};
use std::sync::Arc;

/// The repository knowledge a runtime shares with its members.
pub type SharedRepositoryKnowledge = Arc<crate::knowledge::repository::RepositoryKnowledgeRegistry>;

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

/// The repository knowledge delivery extension's installer: the runtime's
/// registry and retrieval marker.
pub(crate) fn knowledge_installs(
    derives_members: bool,
    config: &KernelContext,
) -> Option<Arc<dyn Extension>> {
    installs(derives_members, "member knowledge delivery", || {
        Arc::new(KnowledgeMember {
            registry: config.repository_knowledge.clone(),
            retrieval_usable: config.repository_retrieval_usable.clone(),
        })
    })
}
