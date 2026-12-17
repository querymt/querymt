use super::env::ExtensionFactory;
use super::error::InstallError;
use crate::agent::AgentRuntime;
use crate::agent::agent_config_builder::AgentConfigBuilder;
use crate::config::MemberBuildSpec;
use std::sync::Arc;

/// What a derived member runtime gets from an extension (design D3). A list
/// port: the parent's installers run in list order on the member's builder,
/// each writing its own part.
///
/// `member` is the specification the member is built from. An installer
/// reads what it needs of it (its scope, tools, skills, middleware entries)
/// and writes its part through the [`MemberBuilder`].
///
/// **After its provider stopped**, an installer still installs, as before.
/// It holds no resource of its own that a stop releases.
pub trait MemberInstaller: Send + Sync {
    /// Installs this extension's part of a member on `builder`.
    ///
    /// # Errors
    ///
    /// The error that makes the member's builder fail to build.
    fn install_member(
        &self,
        member: &MemberBuildSpec,
        builder: &mut MemberBuilder,
    ) -> Result<(), InstallError>;
}

/// A step done to a member once it is built.
type AfterBuild = Box<dyn FnOnce(&Arc<AgentRuntime>) + Send>;

/// What a [`MemberBuilder`] collected.
pub(crate) struct MemberParts {
    pub(crate) config: AgentConfigBuilder,
    pub(crate) extensions: Vec<ExtensionFactory>,
    pub(crate) after_build: Vec<AfterBuild>,
}

/// What the installers of a member write to: the member's configuration, the
/// extensions it is composed with and what is done to the built runtime.
///
/// Until the runtime is built with `AgentRuntimeBuilder` (task 7.9) the
/// member's configuration is an `AgentConfigBuilder`; the fields that
/// extensions own move out of it with their extensions.
pub struct MemberBuilder {
    config: Option<AgentConfigBuilder>,
    extensions: Vec<ExtensionFactory>,
    after_build: Vec<AfterBuild>,
}

impl MemberBuilder {
    pub(crate) fn new(config: AgentConfigBuilder) -> Self {
        Self {
            config: Some(config),
            extensions: Vec::new(),
            after_build: Vec::new(),
        }
    }

    test_support_pub! {
    /// Changes the member's configuration.
    fn configure(&mut self, change: impl FnOnce(AgentConfigBuilder) -> AgentConfigBuilder) {
        let config = self.config.take().expect("the builder holds its config");
        self.config = Some(change(config));
    }
    }

    /// Reads and changes the member's configuration in place.
    pub fn config_mut(&mut self) -> &mut AgentConfigBuilder {
        self.config.as_mut().expect("the builder holds its config")
    }

    /// Composes the member with one more extension, after the ones listed
    /// before it.
    pub fn extension(&mut self, factory: ExtensionFactory) {
        self.extensions.push(factory);
    }

    /// Runs `step` on the member once it is built.
    pub fn after_build(&mut self, step: impl FnOnce(&Arc<AgentRuntime>) + Send + 'static) {
        self.after_build.push(Box::new(step));
    }

    pub(crate) fn finish(self) -> MemberParts {
        MemberParts {
            config: self.config.expect("the builder holds its config"),
            extensions: self.extensions,
            after_build: self.after_build,
        }
    }
}
