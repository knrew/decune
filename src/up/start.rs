use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read as _, Write as _},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use futures_util::{
    FutureExt,
    future::{Either, select},
};

use crate::{
    devcontainer::lifecycle::{LifecycleRunPath, run_host_initialize_lifecycle},
    docker::{
        build::{
            FEATURE_ENTRYPOINT_SENTINEL, FEATURE_ENTRYPOINT_TOKEN, FEATURE_ENTRYPOINT_WRAPPER,
        },
        client::DockerClient,
        container::devcontainer_keepalive_command,
        exec::{ExecCommandSpec, exec_capture_output},
        image::{image_container_tool_platform, image_startup_command},
        user::{
            RemoteUserSource, UidGidSyncPlan, docker_user_lookup_key, is_numeric_user_identity,
            resolve_effective_users, uid_gid_sync_runtime_user,
        },
    },
    host::{
        container_tools::ContainerToolPlatform, credentials::DECUNE_RUNTIME_TARGET,
        forward::ServiceForwardRuntime,
    },
    runtime::{
        compose_cli::{
            ComposeConfigService, ComposeOverrideContainerReferences,
            ComposeOverrideNetworkIpamConfig, ComposeOverridePatch, ComposeOverrideServicePatch,
            ComposeProjectPlan, write_compose_override,
        },
        compose_isolation::{
            ComposeIsolationEndpointPlan, ComposeIsolationNameRewritePlan,
            ComposeIsolationResourceKind, ComposeIsolationSubnetPlan,
        },
        compose_ports::{
            ComposePortProtocol, ComposePublishedPortEndpoint, ComposePublishedPortHostIp,
            ComposePublishedPortOverride, ComposePublishedPortPlan,
        },
    },
    state, ui,
    up::{
        build::{plan_requires_final_image_layer, plan_requires_workspace_layer},
        existing::{self, decide_existing_container},
        metadata::{
            FinalizeUpPlanMountsOptions, build_existing_container_decision_plan,
            existing_remote_user_image_for_decision, finalize_up_plan_mounts,
            prepare_image_based_metadata, report_deferred_config_messages,
        },
        plan::build_preliminary_up_plan_with_forwarding_resolution,
        types::{
            ExistingContainerDecision, ForwardingResolution, UpContainerSummary, UpOptions,
            UpOutcome, UpPlan, UpPlanResolution,
        },
    },
    workspace::Workspace,
};

const REBUILD_STOP_TIMEOUT_SECONDS: i32 = 10;
const KEEPALIVE_STARTUP_CHECK_DELAY: Duration = Duration::from_millis(200);
const ORIGINAL_COMMAND_STARTUP_MONITOR_WINDOW: Duration = Duration::from_secs(2);
const FEATURE_ENTRYPOINT_SENTINEL_POLL_INTERVAL: Duration = Duration::from_millis(50);
const FEATURE_ENTRYPOINT_TOKEN_BYTES: usize = 32;
const FEATURE_ENTRYPOINT_TOKEN_MODE: u32 = 0o600;
const FEATURE_ENTRYPOINT_TOKEN_COMPAT_MODE: u32 = 0o644;
// The wrapper may run as an image-defined non-root user before decune can rely on
// matching host/container ownership. Keep the sentinel broadly writable for now;
// readiness is bound to a per-run token so a stale or guessed startup id alone is
// not sufficient.
const FEATURE_ENTRYPOINT_SENTINEL_MODE: u32 = 0o666;
const FEATURE_ENTRYPOINT_RUNTIME_DIR_MODE: u32 = 0o711;

mod compose;
mod compose_override;
mod container;
mod credentials;
mod feature_entrypoint;
mod listing;
mod recorded;
mod reuse;
mod state_sync;
#[cfg(test)]
mod test_support;

#[cfg(test)]
pub(in crate::up) use compose_override::generated_compose_override_content;
pub(in crate::up) use container::wait_for_container_exit_code;
pub(in crate::up) use container::{ImagePreparation, create_and_start_container};
pub(in crate::up) use listing::list_workspace_containers;
pub(in crate::up) use state_sync::StartedUpContainer;

use compose::{start_compose_project, validate_compose_canonical_model};
use compose_override::warn_on_compose_published_port_relocations;
use compose_override::{
    ComposeGeneratedOverrideRuntime, attach_compose_interpolation_env_to_plan,
    compose_port_protocol_name, write_generated_compose_override,
};
use container::{
    container_exited_during_startup_error, ensure_container_running_after_start,
    ensure_container_running_now, prepare_image_for_create, start_container_and_verify_running,
    startup_verification_for_plan,
};
use credentials::{
    CredentialRuntime, add_credential_runtime_mounts, validate_existing_credentials,
};
use feature_entrypoint::{
    ensure_feature_entrypoints_completed, prepare_feature_entrypoint_sentinel_runtime,
};
use listing::{
    list_compose_forwarding_service_containers, list_compose_primary_containers,
    list_compose_project_containers, list_existing_compose_project_published_ports,
    list_external_running_container_published_ports,
};
use recorded::recorded_startup;
use reuse::{
    ExistingContainerReusePolicy, compose_service_forward_requires_recreate,
    recreate_existing_containers, should_reuse_existing_container,
    start_stopped_existing_container,
};
use state_sync::{
    ComposeStateSyncInput, reusable_lifecycle_state, started_up_container,
    started_up_container_with_state, state_compose_project_name, state_container_snapshot,
    sync_started_compose_state, write_reused_started_state,
};

pub(in crate::up) enum Startup {
    Current(Box<StartedUpContainer>),
    Recorded(Box<recorded::RecordedUp>),
}

impl Startup {
    fn current(started: StartedUpContainer) -> Self {
        Self::Current(Box::new(started))
    }
}

pub(in crate::up) async fn ensure_container_started(
    workspace: Workspace,
    options: UpOptions,
    forwarding_resolution: ForwardingResolution,
) -> Result<Startup> {
    let preliminary_plan = build_preliminary_up_plan_with_forwarding_resolution(
        &workspace,
        options.config_path.as_deref(),
        options.cli_layer.clone(),
        forwarding_resolution,
        options.build.update_features,
        options.config.skip_global_config,
    )?;
    if options.reuse.rebuild {
        credentials::ensure_runtime_idle(&workspace).await?;
    }
    run_host_initialize_lifecycle(&preliminary_plan.config, workspace.root())?;
    if preliminary_plan.compose_project.is_some() {
        return Box::pin(ensure_compose_project_started(
            workspace,
            preliminary_plan,
            options,
            forwarding_resolution,
        ))
        .await;
    }
    Box::pin(ensure_image_container_started(
        workspace,
        preliminary_plan,
        options,
        forwarding_resolution,
    ))
    .await
}

async fn ensure_compose_project_started(
    workspace: Workspace,
    preliminary_plan: UpPlan,
    options: UpOptions,
    forwarding_resolution: ForwardingResolution,
) -> Result<Startup> {
    validate_compose_canonical_model(&preliminary_plan).await?;
    Box::pin(start_compose_project(
        workspace,
        preliminary_plan,
        options,
        forwarding_resolution,
    ))
    .await
}

async fn try_start_existing_image_container(
    client: &DockerClient,
    workspace: &Workspace,
    preliminary_plan: &UpPlan,
    options: &UpOptions,
    forwarding_resolution: ForwardingResolution,
    plan_resolution: UpPlanResolution,
    containers: &[UpContainerSummary],
) -> Result<Option<Startup>> {
    let Some(primary) = containers.first() else {
        return Ok(None);
    };
    if options.reuse.rebuild {
        return Ok(None);
    }

    validate_existing_credentials(workspace, primary, preliminary_plan.config.host)?;
    if !primary.running {
        credentials::ensure_runtime_idle(workspace).await?;
    }
    let existing_image = existing::image_for_reuse(client, workspace, primary).await?;
    let reference = existing_image
        .as_ref()
        .map(|image| image.reference.as_str());
    let existing_plan = build_existing_container_decision_plan(
        client,
        workspace,
        options.config_path.as_deref(),
        options.cli_layer.clone(),
        reference,
        preliminary_plan,
        plan_resolution,
    )
    .await?;
    let refresh = options.build.pull || options.build.no_cache;
    // A Feature can create the new user, so compare names before probing the old image.
    if !refresh
        && plan_requires_workspace_layer(&existing_plan)
        && let Some(user) = configured_remote_user_name(&existing_plan)?
        && let Some(saved) = existing::recorded_user(workspace, primary)?
        && docker_user_lookup_key(&user) != docker_user_lookup_key(&saved.name)
    {
        return recorded_startup(client, workspace, &existing_plan, options, containers).await;
    }
    let lookup_image = match reference {
        Some(image) => {
            existing_remote_user_image_for_decision(client, &existing_plan, image, refresh).await?
        }
        // The source can still establish a config change before the container's platform is needed.
        None => Some(preliminary_plan.base_image.as_str()),
    };
    let finalized = Box::pin(finalize_up_plan_mounts(
        client,
        workspace,
        existing_plan,
        lookup_image,
        refresh.then_some((options.build.pull, options.build.no_cache)),
        FinalizeUpPlanMountsOptions {
            forwarding: forwarding_resolution,
            existing_container: Some(primary),
            existing_image_user: existing_image
                .as_ref()
                .and_then(|image| image.user.as_ref()),
            update_features: options.build.update_features,
            ..Default::default()
        },
    ))
    .await?;
    let existing_plan = finalized.plan;
    if existing::config_changed(primary, &existing_plan.resources.config_hash) {
        return recorded_startup(client, workspace, &existing_plan, options, containers).await;
    }
    let existing_image = existing_image
        .with_context(|| format!("Missing Docker image for existing container {}", primary.id))?;
    let platform = existing_image.inspect.container_tool_platform()?;
    reuse_image_container(client, workspace, existing_plan, containers, platform).await
}

fn configured_remote_user_name(plan: &UpPlan) -> Result<Option<String>> {
    let input = super::uid_gid::effective_user_input_from_plan(plan);
    let remote = resolve_effective_users(input)?.remote_user;
    Ok(
        (remote.source == RemoteUserSource::Explicit && !is_numeric_user_identity(&remote.user))
            .then_some(remote.user),
    )
}

async fn reuse_image_container(
    client: &DockerClient,
    workspace: &Workspace,
    existing_plan: UpPlan,
    containers: &[UpContainerSummary],
    platform: ContainerToolPlatform,
) -> Result<Option<Startup>> {
    let (existing_plan, credentials) =
        add_credential_runtime_mounts(existing_plan, workspace.paths().runtime_dir(), platform)?;

    match decide_existing_container(
        containers,
        &existing_plan.resources.config_hash,
        &credentials.required_mounts,
        false,
    )? {
        ExistingContainerDecision::ReuseRunning { id, name } => {
            report_deferred_config_messages(&existing_plan.config);
            let outcome = UpOutcome {
                container_id: id,
                container_name: name,
                reused: true,
            };
            started_up_container(
                client.clone(),
                workspace.clone(),
                existing_plan,
                outcome,
                LifecycleRunPath::Running,
                credentials,
            )
            .map(Startup::current)
            .map(Some)
        }
        ExistingContainerDecision::StartStopped { id, name } => {
            report_deferred_config_messages(&existing_plan.config);
            credentials::prepare_credentials_before_start(
                client,
                workspace,
                existing_plan.config.host,
            )
            .await?;
            let (outcome, state) =
                start_stopped_existing_container(client, workspace, &existing_plan, id, name)
                    .await?;
            let started = started_up_container_with_state(
                client.clone(),
                workspace.clone(),
                existing_plan,
                outcome,
                LifecycleRunPath::Started,
                credentials,
                state,
            );
            Ok(Some(Startup::current(started)))
        }
        ExistingContainerDecision::Create | ExistingContainerDecision::Recreate { .. } => Ok(None),
    }
}

async fn ensure_image_container_started(
    workspace: Workspace,
    preliminary_plan: UpPlan,
    options: UpOptions,
    forwarding_resolution: ForwardingResolution,
) -> Result<Startup> {
    let plan_resolution = UpPlanResolution::new(
        forwarding_resolution,
        options.build.update_features,
        options.config.skip_global_config,
    );

    let client = DockerClient::connect_from_env();
    let containers = list_workspace_containers(&client, workspace.id()).await?;
    if containers.is_empty() {
        if !options.reuse.rebuild {
            credentials::ensure_runtime_idle(&workspace).await?;
        }
        state::reconcile_state_without_container(workspace.paths().state_dir())?;
    }

    if let Some(started) = Box::pin(try_start_existing_image_container(
        &client,
        &workspace,
        &preliminary_plan,
        &options,
        forwarding_resolution,
        plan_resolution,
        &containers,
    ))
    .await?
    {
        return Ok(started);
    }

    let finalized = Box::pin(finalize_image_start_plan(
        &client,
        &workspace,
        preliminary_plan,
        &options,
        forwarding_resolution,
        plan_resolution,
    ))
    .await?;
    Box::pin(start_decided_image_container(
        client,
        workspace,
        &options,
        &containers,
        finalized,
    ))
    .await
    .map(Startup::current)
}

struct FinalizedImageStart {
    plan: UpPlan,
    credentials: CredentialRuntime,
    image_prepared: bool,
}

async fn finalize_image_start_plan(
    client: &DockerClient,
    workspace: &Workspace,
    preliminary_plan: UpPlan,
    options: &UpOptions,
    forwarding_resolution: ForwardingResolution,
    plan_resolution: UpPlanResolution,
) -> Result<FinalizedImageStart> {
    let (plan, image_prepared) = prepare_image_based_metadata(
        client,
        workspace,
        options.config_path.as_deref(),
        options.cli_layer.clone(),
        preliminary_plan,
        options.build.pull,
        plan_resolution,
    )
    .await?;
    let finalized = Box::pin(finalize_up_plan_mounts(
        client,
        workspace,
        plan,
        None,
        Some((options.build.pull, options.build.no_cache)),
        FinalizeUpPlanMountsOptions {
            forwarding: forwarding_resolution,
            update_features: options.build.update_features,
            ..Default::default()
        },
    ))
    .await?;
    let plan = finalized.plan;
    let mount_image_prepared = finalized.image_prepared;
    let image_prepared =
        mount_image_prepared || (image_prepared && !plan_requires_final_image_layer(&plan));
    if !image_prepared {
        prepare_image_for_create(
            client,
            &plan,
            ImagePreparation {
                pull: options.build.pull,
                no_cache: options.build.no_cache,
                image_prepared,
            },
        )
        .await?;
    }
    let image_prepared = true;
    let platform = image_container_tool_platform(client, &plan.image).await?;
    let (mut plan, credentials) =
        add_credential_runtime_mounts(plan, workspace.paths().runtime_dir(), platform)?;
    attach_compose_interpolation_env_to_plan(&mut plan);
    report_deferred_config_messages(&plan.config);

    Ok(FinalizedImageStart {
        plan,
        credentials,
        image_prepared,
    })
}

async fn start_decided_image_container(
    client: DockerClient,
    workspace: Workspace,
    options: &UpOptions,
    containers: &[UpContainerSummary],
    finalized: FinalizedImageStart,
) -> Result<StartedUpContainer> {
    let FinalizedImageStart {
        plan,
        credentials,
        image_prepared,
    } = finalized;
    match decide_existing_container(
        containers,
        &plan.resources.config_hash,
        &credentials.required_mounts,
        options.reuse.rebuild,
    )? {
        ExistingContainerDecision::Create => {
            credentials::prepare_credentials_before_start(&client, &workspace, plan.config.host)
                .await?;
            let outcome = create_and_start_container(
                &client,
                &workspace,
                &plan,
                ImagePreparation {
                    pull: options.build.pull,
                    no_cache: options.build.no_cache,
                    image_prepared,
                },
            )
            .await?;
            started_up_container(
                client,
                workspace,
                plan,
                outcome,
                LifecycleRunPath::New,
                credentials,
            )
        }
        ExistingContainerDecision::Recreate { containers } => {
            credentials::prepare_credentials_before_start(&client, &workspace, plan.config.host)
                .await?;
            recreate_existing_containers(&client, &containers).await?;
            let outcome = create_and_start_container(
                &client,
                &workspace,
                &plan,
                ImagePreparation {
                    pull: options.build.pull,
                    no_cache: options.build.no_cache,
                    image_prepared,
                },
            )
            .await?;
            started_up_container(
                client,
                workspace,
                plan,
                outcome,
                LifecycleRunPath::New,
                credentials,
            )
        }
        ExistingContainerDecision::ReuseRunning { id, name } => {
            let outcome = UpOutcome {
                container_id: id,
                container_name: name,
                reused: true,
            };
            started_up_container(
                client,
                workspace,
                plan,
                outcome,
                LifecycleRunPath::Running,
                credentials,
            )
        }
        ExistingContainerDecision::StartStopped { id, name } => {
            credentials::prepare_credentials_before_start(&client, &workspace, plan.config.host)
                .await?;
            let (outcome, state) =
                start_stopped_existing_container(&client, &workspace, &plan, id, name).await?;
            Ok(started_up_container_with_state(
                client,
                workspace,
                plan,
                outcome,
                LifecycleRunPath::Started,
                credentials,
                state,
            ))
        }
    }
}
