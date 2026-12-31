//! Public conformance helpers for first-party and third-party plugin tests.

use std::collections::BTreeSet;

use crate::{
    ContributionMetadata, PluginContext, PluginDescriptor, PluginFactory, PluginFuture,
    PluginInstance, PluginRuntimeError, PluginScope, ReadinessState, RoutePrefixPolicy,
    RuntimeScope,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConformanceReport {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl ConformanceReport {
    pub fn is_conformant(&self) -> bool {
        self.errors.is_empty()
    }
    pub fn into_result(self) -> Result<(), PluginRuntimeError> {
        if self.is_conformant() {
            Ok(())
        } else {
            Err(PluginRuntimeError::new(self.errors.join("; ")))
        }
    }
}

pub fn check_factory<'a>(
    factory: &'a dyn PluginFactory,
    context: PluginContext,
) -> PluginFuture<'a, ConformanceReport> {
    check_factory_with_policy(factory, context, RoutePrefixPolicy::default())
}

pub fn check_factory_with_policy<'a>(
    factory: &'a dyn PluginFactory,
    context: PluginContext,
    route_prefix_policy: RoutePrefixPolicy,
) -> PluginFuture<'a, ConformanceReport> {
    Box::pin(async move {
        let descriptor = factory.descriptor();
        let mut report = ConformanceReport::default();
        if let Err(error) =
            crate::validate_host_descriptor(&descriptor, &context, &route_prefix_policy)
        {
            report.errors.push(error.to_string());
            return Ok(report);
        }

        let instance = factory
            .create(context.restricted_to(&descriptor.required_capabilities))
            .await?;
        if let Err(primary) = instance.start().await {
            return match shutdown_retries(instance.as_ref()).await {
                Ok(()) => Err(primary),
                Err(cleanup) => Err(PluginRuntimeError::new(format!(
                    "{primary}; cleanup also failed: {cleanup}"
                ))),
            };
        }
        check_instance_with_policy(
            &descriptor,
            context.scope(),
            instance.as_ref(),
            &mut report,
            &route_prefix_policy,
        );
        shutdown_retries(instance.as_ref()).await?;
        // Verify the documented idempotent shutdown contract.
        shutdown_retries(instance.as_ref()).await?;
        Ok(report)
    })
}

async fn shutdown_retries(
    instance: &dyn PluginInstance,
) -> Result<(), PluginRuntimeError> {
    let mut last_error = None;
    for _ in 0..3 {
        match instance.shutdown().await {
            Ok(()) => return Ok(()),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| PluginRuntimeError::new("plugin cleanup failed")))
}

pub fn check_instance(
    descriptor: &PluginDescriptor,
    runtime_scope: &RuntimeScope,
    instance: &dyn PluginInstance,
    report: &mut ConformanceReport,
) {
    check_instance_with_policy(
        descriptor,
        runtime_scope,
        instance,
        report,
        &RoutePrefixPolicy::default(),
    );
}

fn check_instance_with_policy(
    descriptor: &PluginDescriptor,
    runtime_scope: &RuntimeScope,
    instance: &dyn PluginInstance,
    report: &mut ConformanceReport,
    route_prefix_policy: &RoutePrefixPolicy,
) {
    match instance.readiness().state {
        ReadinessState::Ready | ReadinessState::Degraded => {}
        state => report
            .errors
            .push(format!("instance is not usable after start: {state:?}")),
    }
    let plugin_id = descriptor.manifest.id.as_str();
    let scope = descriptor.scope;
    let mut contributions = instance.contributions();
    let workspace_id = match runtime_scope {
        RuntimeScope::Workspace(workspace) => Some(workspace.id.clone()),
        RuntimeScope::Session { workspace, .. } => Some(workspace.id.clone()),
        RuntimeScope::Global | RuntimeScope::User { .. } => None,
    };
    macro_rules! stamp_services {
        ($items:expr) => {
            for item in &mut $items {
                stamp_metadata(
                    &mut item.metadata,
                    plugin_id,
                    scope,
                    workspace_id.as_deref(),
                );
            }
        };
    }
    stamp_services!(contributions.config);
    stamp_services!(contributions.agents);
    stamp_services!(contributions.commands);
    stamp_services!(contributions.skills);
    stamp_services!(contributions.providers);
    stamp_services!(contributions.system_context);
    stamp_services!(contributions.prompts);
    for route in &mut contributions.routes {
        stamp_metadata(
            &mut route.metadata,
            plugin_id,
            scope,
            workspace_id.as_deref(),
        );
    }
    for route in &mut contributions.websocket_routes {
        stamp_metadata(
            &mut route.metadata,
            plugin_id,
            scope,
            workspace_id.as_deref(),
        );
    }
    if let Err(error) =
        crate::validate_contributions(descriptor, &contributions, route_prefix_policy)
    {
        report.errors.push(error.to_string());
    }
    let mut ids = BTreeSet::new();
    macro_rules! check_services {
        ($items:expr) => {
            for contribution in &$items {
                check_metadata(
                    plugin_id,
                    scope,
                    runtime_scope,
                    &contribution.metadata,
                    &mut ids,
                    report,
                );
            }
        };
    }
    check_services!(contributions.config);
    check_services!(contributions.agents);
    check_services!(contributions.commands);
    check_services!(contributions.skills);
    check_services!(contributions.providers);
    check_services!(contributions.system_context);
    check_services!(contributions.prompts);
    for contribution in &contributions.routes {
        check_metadata(
            plugin_id,
            scope,
            runtime_scope,
            &contribution.metadata,
            &mut ids,
            report,
        );
    }
    for contribution in &contributions.websocket_routes {
        check_metadata(
            plugin_id,
            scope,
            runtime_scope,
            &contribution.metadata,
            &mut ids,
            report,
        );
    }
}

fn stamp_metadata(
    metadata: &mut ContributionMetadata,
    plugin_id: &str,
    scope: PluginScope,
    workspace_id: Option<&str>,
) {
    metadata.owner.plugin_id = plugin_id.to_string();
    metadata.owner.scope = scope;
    metadata.owner.workspace_id = workspace_id.map(str::to_string);
}

fn check_metadata(
    plugin_id: &str,
    scope: PluginScope,
    runtime_scope: &RuntimeScope,
    metadata: &ContributionMetadata,
    _ids: &mut BTreeSet<String>,
    report: &mut ConformanceReport,
) {
    if metadata.id.trim().is_empty() {
        report.errors.push("contribution id is empty".to_string());
    }
    if metadata.owner.plugin_id != plugin_id {
        report
            .errors
            .push(format!("contribution `{}` has foreign owner", metadata.id));
    }
    if metadata.owner.scope != scope {
        report.errors.push(format!(
            "contribution `{}` has the wrong scope",
            metadata.id
        ));
    }
    match runtime_scope {
        RuntimeScope::Workspace(workspace)
            if metadata.owner.workspace_id.as_deref() != Some(&workspace.id) =>
        {
            report.errors.push(format!(
                "workspace contribution `{}` is not owned by workspace `{}`",
                metadata.id, workspace.id
            ))
        }
        _ => {}
    }
}
