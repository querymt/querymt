use super::builtin_command::BuiltinCommandHandler;
use super::command_catalog::CommandCatalog;
use super::endpoint_resolver::EndpointResolver;
use super::error::InstallError;
use super::ids::{ExtensionId, PortId};
use super::member_installer::MemberInstaller;
use super::member_runtimes::MemberRuntimes;
use super::model_selection::ModelSelection;
use super::model_source::ModelSource;
use super::profile_host::ProfileHost;
use super::prompt_expansion::PromptExpansion;
use super::provider_route::ProviderRoute;
use super::schedule_control::ScheduleControl;
use super::session_host::SessionHost;
use super::session_observer::SessionObserver;
use super::session_placement::SessionPlacement;
use super::session_tools::SessionTools;
use querymt_agent_core::slash::builtin::Builtin;
use std::collections::HashMap;
use std::sync::Arc;

/// The ports of a runtime: kernel traits that the kernel, or another
/// extension, asks at run time.
///
/// A single port has at most one provider. A list port has its providers in
/// contribution order. A port nobody provides reads as `None` or an empty
/// slice: that is the state "feature not composed".
/// Kernel contract, design D2 (ports).
#[derive(Default)]
pub struct Ports {
    session_placement: Option<Arc<dyn SessionPlacement>>,
    model_selection: Option<Arc<dyn ModelSelection>>,
    session_tools: Vec<Arc<dyn SessionTools>>,
    model_sources: Vec<Arc<dyn ModelSource>>,
    member_installers: Vec<Arc<dyn MemberInstaller>>,
    member_runtimes: Vec<Arc<dyn MemberRuntimes>>,
    session_hosts: Vec<Arc<dyn SessionHost>>,
    session_observers: Vec<Arc<dyn SessionObserver>>,
    endpoint_resolver: Option<Arc<dyn EndpointResolver>>,
    provider_route: Option<Arc<dyn ProviderRoute>>,
    schedule_control: Option<Arc<dyn ScheduleControl>>,
    prompt_expansion: Option<Arc<dyn PromptExpansion>>,
    command_catalogs: Vec<Arc<dyn CommandCatalog>>,
    profile_host: Option<Arc<dyn ProfileHost>>,
    builtin_commands: Vec<(Builtin, ExtensionId, Arc<dyn BuiltinCommandHandler>)>,
}

impl Ports {
    /// The provider of where a session lives, if there is one.
    #[must_use]
    pub fn session_placement(&self) -> Option<&Arc<dyn SessionPlacement>> {
        self.session_placement.as_ref()
    }

    /// The provider of model selection, if there is one.
    #[must_use]
    pub fn model_selection(&self) -> Option<&Arc<dyn ModelSelection>> {
        self.model_selection.as_ref()
    }

    /// The providers of session tools, in contribution order.
    #[must_use]
    pub fn session_tools(&self) -> &[Arc<dyn SessionTools>] {
        &self.session_tools
    }

    /// The sources of models, in contribution order.
    #[must_use]
    pub fn model_sources(&self) -> &[Arc<dyn ModelSource>] {
        &self.model_sources
    }

    /// The member installers, in contribution order.
    #[must_use]
    pub fn member_installers(&self) -> &[Arc<dyn MemberInstaller>] {
        &self.member_installers
    }

    /// The providers of the member runtimes, in contribution order.
    #[must_use]
    pub(crate) fn member_runtimes(&self) -> &[Arc<dyn MemberRuntimes>] {
        &self.member_runtimes
    }

    /// The session hosts, in contribution order.
    #[must_use]
    pub fn session_hosts(&self) -> &[Arc<dyn SessionHost>] {
        &self.session_hosts
    }

    /// The session observers, in contribution order.
    #[must_use]
    pub(crate) fn session_observers(&self) -> &[Arc<dyn SessionObserver>] {
        &self.session_observers
    }

    /// The provider of where non-local sessions and models are, if there is one.
    #[must_use]
    pub fn endpoint_resolver(&self) -> Option<&Arc<dyn EndpointResolver>> {
        self.endpoint_resolver.as_ref()
    }

    /// The provider of the route to a provider on another node, if there is
    /// one.
    #[must_use]
    pub fn provider_route(&self) -> Option<&Arc<dyn ProviderRoute>> {
        self.provider_route.as_ref()
    }

    /// The provider of schedule changes for non-local requesters, if there
    /// is one.
    #[must_use]
    pub fn schedule_control(&self) -> Option<&Arc<dyn ScheduleControl>> {
        self.schedule_control.as_ref()
    }

    /// The provider of prompt expansion, if there is one.
    #[must_use]
    pub fn prompt_expansion(&self) -> Option<&Arc<dyn PromptExpansion>> {
        self.prompt_expansion.as_ref()
    }

    /// The command catalogs, in contribution order.
    #[must_use]
    pub fn command_catalogs(&self) -> &[Arc<dyn CommandCatalog>] {
        &self.command_catalogs
    }

    /// The provider of what the profiles of a runtime answer, if there is
    /// one.
    #[must_use]
    pub fn profile_host(&self) -> Option<&Arc<dyn ProfileHost>> {
        self.profile_host.as_ref()
    }

    /// The handler of the built-in command `builtin`, if an extension
    /// registered one.
    #[must_use]
    pub fn builtin_command(&self, builtin: Builtin) -> Option<&Arc<dyn BuiltinCommandHandler>> {
        self.builtin_commands
            .iter()
            .find(|(handled, _, _)| *handled == builtin)
            .map(|(_, _, handler)| handler)
    }

    /// The providers of the ports a turn asks, for the config's slot.
    pub(super) fn turn_ports(&self) -> super::turn_ports::TurnPorts {
        super::turn_ports::TurnPorts {
            session_tools: self.session_tools.clone(),
            prompt_expansion: self.prompt_expansion.clone(),
            command_catalogs: self.command_catalogs.clone(),
            model_selection: self.model_selection.clone(),
            session_placement: self.session_placement.clone(),
            tool_state: Arc::default(),
        }
    }

    /// Whether some extension provides `port`.
    #[must_use]
    pub fn provides(&self, port: PortId) -> bool {
        match port {
            PortId::SessionPlacement => self.session_placement.is_some(),
            PortId::ModelSelection => self.model_selection.is_some(),
            PortId::SessionTools => !self.session_tools.is_empty(),
            PortId::ModelSource => !self.model_sources.is_empty(),
            PortId::MemberInstaller => !self.member_installers.is_empty(),
            PortId::MemberRuntimes => !self.member_runtimes.is_empty(),
            PortId::SessionHost => !self.session_hosts.is_empty(),
            PortId::SessionObserver => !self.session_observers.is_empty(),
            PortId::EndpointResolver => self.endpoint_resolver.is_some(),
            PortId::ProviderRoute => self.provider_route.is_some(),
            PortId::ScheduleControl => self.schedule_control.is_some(),
            PortId::PromptExpansion => self.prompt_expansion.is_some(),
            PortId::CommandCatalog => !self.command_catalogs.is_empty(),
            PortId::ProfileHost => self.profile_host.is_some(),
            PortId::BuiltinCommand => !self.builtin_commands.is_empty(),
        }
    }
}

/// Registers the ports of the extension that is installing. Returned by
/// `AgentRuntimeBuilder::ports`.
pub struct PortsMut<'a> {
    pub(super) ports: &'a mut Ports,
    pub(super) single_owners: &'a mut HashMap<PortId, ExtensionId>,
    pub(super) providers: &'a mut HashMap<PortId, Vec<ExtensionId>>,
    pub(super) current: ExtensionId,
}

impl PortsMut<'_> {
    fn claim_single(&mut self, port: PortId) -> Result<(), InstallError> {
        if let Some(first) = self.single_owners.get(&port) {
            return Err(InstallError::DuplicatePort {
                port,
                first: first.clone(),
                second: self.current.clone(),
            });
        }
        self.single_owners.insert(port, self.current.clone());
        self.providers
            .entry(port)
            .or_default()
            .push(self.current.clone());
        Ok(())
    }

    fn append(&mut self, port: PortId) {
        let providers = self.providers.entry(port).or_default();
        if !providers.contains(&self.current) {
            providers.push(self.current.clone());
        }
    }

    /// Provides where a session lives.
    ///
    /// # Errors
    ///
    /// `DuplicatePort`, naming both extensions, when another extension
    /// already provides it.
    pub fn session_placement(
        &mut self,
        provider: Arc<dyn SessionPlacement>,
    ) -> Result<(), InstallError> {
        self.claim_single(PortId::SessionPlacement)?;
        self.ports.session_placement = Some(provider);
        Ok(())
    }

    /// Provides where non-local sessions and models are.
    ///
    /// # Errors
    ///
    /// `DuplicatePort`, naming both extensions, when another extension
    /// already provides it.
    pub fn endpoint_resolver(
        &mut self,
        provider: Arc<dyn EndpointResolver>,
    ) -> Result<(), InstallError> {
        self.claim_single(PortId::EndpointResolver)?;
        self.ports.endpoint_resolver = Some(provider);
        Ok(())
    }

    /// Provides the route to a provider on another node.
    ///
    /// # Errors
    ///
    /// `DuplicatePort`, naming both extensions, when another extension
    /// already provides it.
    pub fn provider_route(&mut self, provider: Arc<dyn ProviderRoute>) -> Result<(), InstallError> {
        self.claim_single(PortId::ProviderRoute)?;
        self.ports.provider_route = Some(provider);
        Ok(())
    }

    /// Provides schedule changes for non-local requesters.
    ///
    /// # Errors
    ///
    /// `DuplicatePort`, naming both extensions, when another extension
    /// already provides it.
    pub fn schedule_control(
        &mut self,
        provider: Arc<dyn ScheduleControl>,
    ) -> Result<(), InstallError> {
        self.claim_single(PortId::ScheduleControl)?;
        self.ports.schedule_control = Some(provider);
        Ok(())
    }

    /// Provides prompt expansion.
    ///
    /// # Errors
    ///
    /// `DuplicatePort`, naming both extensions, when another extension
    /// already provides it.
    pub fn prompt_expansion(
        &mut self,
        provider: Arc<dyn PromptExpansion>,
    ) -> Result<(), InstallError> {
        self.claim_single(PortId::PromptExpansion)?;
        self.ports.prompt_expansion = Some(provider);
        Ok(())
    }

    /// Provides what the profiles of a runtime answer.
    ///
    /// # Errors
    ///
    /// `DuplicatePort`, naming both extensions, when another extension
    /// already provides it.
    pub(crate) fn profile_host(
        &mut self,
        provider: Arc<dyn ProfileHost>,
    ) -> Result<(), InstallError> {
        self.claim_single(PortId::ProfileHost)?;
        self.ports.profile_host = Some(provider);
        Ok(())
    }

    /// Provides the handler of the built-in command `builtin`.
    ///
    /// # Errors
    ///
    /// `DuplicateBuiltinCommand`, naming both extensions, when another
    /// extension already handles it; `KernelBuiltinCommand` for `Compact`,
    /// which the kernel runs.
    pub fn builtin_command(
        &mut self,
        builtin: Builtin,
        handler: Arc<dyn BuiltinCommandHandler>,
    ) -> Result<(), InstallError> {
        if builtin == Builtin::Compact {
            return Err(InstallError::KernelBuiltinCommand {
                builtin: builtin.name(),
                extension: self.current.clone(),
            });
        }
        if let Some((_, first, _)) = self
            .ports
            .builtin_commands
            .iter()
            .find(|(handled, _, _)| *handled == builtin)
        {
            return Err(InstallError::DuplicateBuiltinCommand {
                builtin: builtin.name(),
                first: first.clone(),
                second: self.current.clone(),
            });
        }
        self.append(PortId::BuiltinCommand);
        self.ports
            .builtin_commands
            .push((builtin, self.current.clone(), handler));
        Ok(())
    }

    /// Appends a command catalog.
    pub fn command_catalog(&mut self, provider: Arc<dyn CommandCatalog>) {
        self.append(PortId::CommandCatalog);
        self.ports.command_catalogs.push(provider);
    }

    /// Provides model selection.
    ///
    /// # Errors
    ///
    /// `DuplicatePort`, naming both extensions, when another extension
    /// already provides it.
    pub fn model_selection(
        &mut self,
        provider: Arc<dyn ModelSelection>,
    ) -> Result<(), InstallError> {
        self.claim_single(PortId::ModelSelection)?;
        self.ports.model_selection = Some(provider);
        Ok(())
    }

    /// Appends a provider of session tools.
    pub fn session_tools(&mut self, provider: Arc<dyn SessionTools>) {
        self.append(PortId::SessionTools);
        self.ports.session_tools.push(provider);
    }

    /// Appends a source of models.
    pub fn model_source(&mut self, provider: Arc<dyn ModelSource>) {
        self.append(PortId::ModelSource);
        self.ports.model_sources.push(provider);
    }

    /// Appends a member installer.
    pub fn member_installer(&mut self, provider: Arc<dyn MemberInstaller>) {
        self.append(PortId::MemberInstaller);
        self.ports.member_installers.push(provider);
    }

    /// Appends a provider of the member runtimes.
    pub fn member_runtimes(&mut self, provider: Arc<dyn MemberRuntimes>) {
        self.append(PortId::MemberRuntimes);
        self.ports.member_runtimes.push(provider);
    }

    /// Appends a session host.
    pub fn session_host(&mut self, provider: Arc<dyn SessionHost>) {
        self.append(PortId::SessionHost);
        self.ports.session_hosts.push(provider);
    }

    /// Appends a session observer.
    pub fn session_observer(&mut self, provider: Arc<dyn SessionObserver>) {
        self.append(PortId::SessionObserver);
        self.ports.session_observers.push(provider);
    }
}
