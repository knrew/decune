use std::path::Path;

use anyhow::Result;

use crate::{
    config::ConfigLayer,
    docker::{
        client::DockerClient,
        image::{
            ImageMetadataLayers, LocalImagePresence, PullPolicy, ensure_image,
            image_devcontainer_metadata_layers_if_present_with_forward_ports,
            image_devcontainer_metadata_layers_with_forward_ports, local_image_presence,
        },
    },
    up::{
        build::plan_requires_workspace_layer,
        plan::{
            build_up_plan_with_forwarding_resolution,
            build_up_plan_with_image_metadata_and_forwarding_resolution,
        },
        types::{ForwardingResolution, UpPlan, UpPlanResolution},
        uid_gid::effective_users_depend_on_image_config_user,
    },
    workspace::Workspace,
};

pub(in crate::up) async fn build_existing_container_decision_plan(
    client: &DockerClient,
    workspace: &Workspace,
    explicit_config_path: Option<&Path>,
    cli_layer: ConfigLayer,
    existing_image: &str,
    preliminary_plan: &UpPlan,
    resolution: UpPlanResolution,
) -> Result<UpPlan> {
    if preliminary_plan.build_context.is_some() {
        return build_up_plan_with_forwarding_resolution(
            workspace,
            explicit_config_path,
            cli_layer,
            resolution.forwarding,
            resolution.update_features,
            resolution.skip_global_config,
        );
    }

    let include_forward_ports = resolution.forwarding == ForwardingResolution::Resolve;
    let image_metadata = source_metadata_with_existing_image_fallback(
        client,
        &preliminary_plan.base_image,
        Some(existing_image),
        include_forward_ports,
    )
    .await?;
    if image_metadata.layers.is_empty() {
        return build_up_plan_with_forwarding_resolution(
            workspace,
            explicit_config_path,
            cli_layer,
            resolution.forwarding,
            resolution.update_features,
            resolution.skip_global_config,
        );
    }

    build_up_plan_with_image_metadata_and_forwarding_resolution(
        workspace,
        explicit_config_path,
        cli_layer,
        image_metadata.layers,
        !include_forward_ports && image_metadata.has_forward_ports,
        resolution,
    )
}

pub(in crate::up) async fn prepare_image_based_metadata(
    client: &DockerClient,
    workspace: &Workspace,
    explicit_config_path: Option<&Path>,
    cli_layer: ConfigLayer,
    preliminary_plan: UpPlan,
    pull: bool,
    resolution: UpPlanResolution,
) -> Result<(UpPlan, bool)> {
    if preliminary_plan.build_context.is_some() {
        return Ok((
            build_up_plan_with_forwarding_resolution(
                workspace,
                explicit_config_path,
                cli_layer,
                resolution.forwarding,
                resolution.update_features,
                resolution.skip_global_config,
            )?,
            false,
        ));
    }

    ensure_image(
        client,
        &preliminary_plan.base_image,
        if pull {
            PullPolicy::Always
        } else {
            PullPolicy::Missing
        },
    )
    .await?;
    let include_forward_ports = resolution.forwarding == ForwardingResolution::Resolve;
    let image_metadata = image_devcontainer_metadata_layers_with_forward_ports(
        client,
        &preliminary_plan.base_image,
        include_forward_ports,
    )
    .await?;
    if image_metadata.layers.is_empty() {
        return Ok((
            build_up_plan_with_forwarding_resolution(
                workspace,
                explicit_config_path,
                cli_layer,
                resolution.forwarding,
                resolution.update_features,
                resolution.skip_global_config,
            )?,
            true,
        ));
    }

    let plan = build_up_plan_with_image_metadata_and_forwarding_resolution(
        workspace,
        explicit_config_path,
        cli_layer,
        image_metadata.layers,
        !include_forward_ports && image_metadata.has_forward_ports,
        resolution,
    )?;

    Ok((plan, true))
}

pub(in crate::up) async fn prepare_compose_image_metadata(
    client: &DockerClient,
    workspace: &Workspace,
    explicit_config_path: Option<&Path>,
    cli_layer: ConfigLayer,
    preliminary_plan: UpPlan,
    existing_image: Option<&str>,
    resolution: UpPlanResolution,
) -> Result<UpPlan> {
    let include_forward_ports = resolution.forwarding == ForwardingResolution::Resolve;
    let image_metadata = source_metadata_with_existing_image_fallback(
        client,
        &preliminary_plan.base_image,
        existing_image,
        include_forward_ports,
    )
    .await?;
    if image_metadata.layers.is_empty() {
        return Ok(preliminary_plan);
    }

    let mut plan = build_up_plan_with_image_metadata_and_forwarding_resolution(
        workspace,
        explicit_config_path,
        cli_layer,
        image_metadata.layers,
        !include_forward_ports && image_metadata.has_forward_ports,
        resolution,
    )?;
    plan.base_image = preliminary_plan.base_image;
    Ok(plan)
}

async fn source_metadata_with_existing_image_fallback(
    client: &DockerClient,
    source: &str,
    existing_image: Option<&str>,
    include_forward_ports: bool,
) -> Result<ImageMetadataLayers> {
    if existing_image.is_some()
        && let Some(metadata) = image_devcontainer_metadata_layers_if_present_with_forward_ports(
            client,
            source,
            include_forward_ports,
        )
        .await?
    {
        return Ok(metadata);
    }
    image_devcontainer_metadata_layers_with_forward_ports(
        client,
        existing_image.unwrap_or(source),
        include_forward_ports,
    )
    .await
}

pub(super) async fn dockerfile_image_metadata_for_plan(
    client: &DockerClient,
    plan: &UpPlan,
    image: &str,
    forwarding: ForwardingResolution,
) -> Result<ImageMetadataLayers> {
    if plan.build_context.is_none() {
        return Ok(ImageMetadataLayers {
            layers: Vec::new(),
            has_forward_ports: false,
        });
    }

    image_devcontainer_metadata_layers_with_forward_ports(
        client,
        image,
        forwarding == ForwardingResolution::Resolve,
    )
    .await
}

pub(in crate::up) async fn existing_remote_user_image_for_decision(
    client: &DockerClient,
    plan: &UpPlan,
    existing_image: String,
    refresh: bool,
) -> Result<Option<String>> {
    if plan.build_context.is_some() || effective_users_depend_on_image_config_user(plan) {
        return Ok(Some(existing_image));
    }

    if !refresh && plan_requires_workspace_layer(plan) {
        // UID sync can replace the configured numeric user in the final image.
        let config = &plan.config.devcontainer;
        let user = config
            .remote_user
            .as_deref()
            .or(config.container_user.as_deref());
        if config.update_remote_user_uid
            && user.is_some_and(crate::docker::user::is_numeric_user_identity)
            && local_image_presence(client, &plan.base_image).await? == LocalImagePresence::Present
        {
            return Ok(Some(plan.base_image.clone()));
        }
        return Ok(Some(existing_image));
    }

    if local_image_presence(client, &plan.base_image).await? == LocalImagePresence::Present {
        return Ok(None);
    }

    Ok(Some(existing_image))
}
