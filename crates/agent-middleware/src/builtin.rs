//! The built-in middleware as the table the assembly reads (task 8.8, design
//! D5): the named factories of the `[[middleware]]` entries and the three
//! default drivers. This file is the package's: it builds the table once and
//! gives the members the same value through their installer. The kernel
//! names none of these types; it receives the table as a value
//! ([`MiddlewareRegistry`]).

use std::sync::Arc;

use crate::agent::agent_config_builder::AgentConfigBuilder;
use crate::config::{MemberBuildSpec, MiddlewareEntry, RuntimeExecutionPolicy, RuntimeScope};
use crate::extension::{
    AgentRuntimeBuilder, Extension, ExtensionFactory, ExtensionId, InstallError, MemberBuilder,
    MemberInstaller,
};
use crate::middleware::{
    ContextConfig, ContextMiddleware, LimitsConfig, LimitsMiddleware, MiddlewareRegistry,
    OutputLimitRecoveryMiddleware, ParallelEditGuard, ParallelEditMode, build_from_entries,
};

/// The table of the built-in middleware: the seven named factories, the
/// step limit of `max_steps`, and the defaults in the order they are added (context when compaction is
/// automatic, output-limit recovery, then the parallel edit guard, which goes
/// last so its note is the final message of a request).
#[must_use]
pub fn middleware_table() -> MiddlewareRegistry {
    let mut table = MiddlewareRegistry::empty();
    table.register(Arc::new(super::dedup_check::DedupCheckFactory));
    table.register(Arc::new(
        super::parallel_edit_guard::ParallelEditGuardFactory,
    ));
    table.register(Arc::new(super::limits::LimitsFactory));
    table.register(Arc::new(super::context::ContextFactory));
    table.register(Arc::new(super::modes::AgentModeFactory));
    table.register(Arc::new(super::modes::PlanModeCompatFactory));
    table.register(Arc::new(super::output_limit::OutputLimitRecoveryFactory));

    // The step limit of `max_steps`, first in the chain (task 8.8).
    table.register_step_limit(|steps| {
        Arc::new(LimitsMiddleware::new(
            LimitsConfig::default().max_steps(steps),
        ))
    });

    table.register_default(
        "context",
        "ContextMiddleware",
        |config| config.execution_policy.compaction.auto,
        |_| {
            log::info!("Auto-enabling ContextMiddleware for compaction");
            Arc::new(ContextMiddleware::new(
                ContextConfig::default().auto_compact(true),
            ))
        },
    );
    table.register_default(
        "output_limit_recovery",
        "OutputLimitRecoveryMiddleware",
        |_| true,
        |_| Arc::new(OutputLimitRecoveryMiddleware::default()),
    );
    table.register_default(
        "parallel_edit_guard",
        "ParallelEditGuard",
        |_| true,
        |config| {
            Arc::new(ParallelEditGuard::new(
                config.tool_registry.clone(),
                ParallelEditMode::Warn,
            ))
        },
    );
    table
}

/// The member's middleware: its configured entries and the shared defaults,
/// through the assembly path of `AgentBuilder::build`, with the table the
/// root was built with.
struct MiddlewareMember {
    table: Arc<MiddlewareRegistry>,
}

impl MemberInstaller for MiddlewareMember {
    fn install_member(
        &self,
        member: &MemberBuildSpec,
        builder: &mut MemberBuilder,
    ) -> Result<(), InstallError> {
        if member.scope != RuntimeScope::Inherit {
            return Ok(());
        }
        apply_middleware_from_config(&self.table, builder.config_mut(), &member.middleware).map_err(
            |error| InstallError::Failed {
                extension: ExtensionId::new("middleware"),
                source: error.into(),
            },
        )
    }
}

/// What the middleware give a member (design D3, task 7.8): the installer
/// that assembles its drivers. The composition root lists it in every root; a
/// runtime that derives no members never runs it.
struct MemberMiddleware {
    table: Arc<MiddlewareRegistry>,
}

impl Extension for MemberMiddleware {
    fn id(&self) -> ExtensionId {
        ExtensionId::new("member middleware")
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        b.ports().member_installer(Arc::new(MiddlewareMember {
            table: self.table.clone(),
        }));
        Ok(())
    }
}

/// The installer of the members' middleware, assembling from `table`.
#[must_use]
pub fn member_installer(table: Arc<MiddlewareRegistry>) -> Arc<dyn MemberInstaller> {
    Arc::new(MiddlewareMember { table })
}

/// The factory of the extension that registers the members' middleware
/// installer with the table the root's drivers were assembled from.
pub fn member_factory(table: Arc<MiddlewareRegistry>) -> ExtensionFactory {
    Box::new(move |_| Arc::new(MemberMiddleware { table }))
}

/// Applies middleware from config entries (plus the table's defaults) to a
/// builder.
///
/// Uses the same assembly path as `AgentBuilder::build`, so an invalid entry
/// fails identically for single agents, planners and delegates.
///
/// # Errors
///
/// Fails when an entry has an unknown type or invalid configuration.
fn apply_middleware_from_config(
    table: &MiddlewareRegistry,
    builder: &mut AgentConfigBuilder,
    entries: &[MiddlewareEntry],
) -> anyhow::Result<()> {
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
    for driver in build_from_entries(entries, &existing, &factory_config, table)? {
        builder.push_middleware(driver);
    }
    Ok(())
}
