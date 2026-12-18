use std::{collections::BTreeMap, path::Path, sync::Arc};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Deserializer};

use crate::{
    config::types::{MountType, PortProtocol},
    docker::{
        container::{ContainerCreateSpec, ContainerInspect},
        image::{DockerImageInspect, DockerImageSummary, image_reference_has_tag_or_digest},
        mounts::DockerMountSpec,
        ports::DockerPublishPort,
        resource::{
            COMPOSE_PROJECT_LABEL, COMPOSE_SERVICE_LABEL, compose_project_name_from_labels,
        },
        volume::VolumeRemoval,
    },
    runtime::command::{
        RuntimeCommand, RuntimeCommandRunner, RuntimeOutput, RuntimeStdio, TokioRuntimeCommand,
        ensure_success,
    },
    up::{UpContainerSummary, UpMountSummary},
};

#[derive(Clone)]
pub(crate) struct DockerCli {
    runner: Arc<dyn RuntimeCommandRunner>,
}

impl Default for DockerCli {
    fn default() -> Self {
        Self::new(Arc::new(TokioRuntimeCommand))
    }
}

impl DockerCli {
    pub(crate) fn new(runner: Arc<dyn RuntimeCommandRunner>) -> Self {
        Self { runner }
    }
    pub(crate) async fn build(&self, input: DockerBuildCliInput<'_>) -> Result<RuntimeOutput> {
        let target = input.image_tag;
        let command = docker_build_command(&input);
        let output = self
            .runner
            .run_capture_with_stdin(command.clone(), input.context_tar.to_vec())
            .await?;
        ensure_success("build Docker image", target, &command, &output)?;
        Ok(output)
    }

    pub(crate) async fn pull(&self, image: &str) -> Result<RuntimeOutput> {
        let command = docker_cmd(["pull", image]);
        let output = self.runner.run_capture(command.clone()).await?;
        ensure_success("pull Docker image", image, &command, &output)?;
        Ok(output)
    }

    pub(crate) async fn tag(&self, source: &str, target: &str) -> Result<()> {
        self.run_ok(
            "tag Docker image",
            target,
            docker_cmd(["tag", source, target]),
        )
        .await
    }

    pub(crate) async fn remove_image(&self, image: &str, force: bool) -> Result<()> {
        let mut command = docker_cmd(["image", "rm", "--no-prune"]);
        if force {
            command = command.arg("--force");
        }
        command = command.arg(image);
        self.run_ok_or_not_found("remove Docker image", image, command)
            .await
    }

    pub(crate) async fn inspect_image(&self, image: &str) -> Result<DockerImageInspect> {
        let value = self
            .run_json_command(
                "inspect Docker image",
                image,
                docker_cmd(["image", "inspect", image]),
            )
            .await?;
        let mut images: Vec<DockerImageInspect> = serde_json::from_value(value)
            .with_context(|| format!("Failed to parse Docker image inspect output: {image}"))?;
        images
            .pop()
            .with_context(|| format!("Docker image inspect returned no images: {image}"))
    }

    pub(crate) async fn inspect_image_if_present(
        &self,
        image: &str,
    ) -> Result<Option<DockerImageInspect>> {
        self.inspect_resource_if_present(
            "inspect Docker image",
            image,
            docker_cmd(["image", "inspect", image]),
            "image",
            false,
        )
        .await
    }

    pub(crate) async fn list_images(&self, reference: &str) -> Result<Vec<DockerImageSummary>> {
        let value = self
            .run_json_lines_command(
                "list Docker images",
                reference,
                docker_cmd(["image", "ls", "--all", "--format", "json", reference]),
            )
            .await?;
        Ok(value)
    }

    pub(crate) async fn create_container(&self, spec: &ContainerCreateSpec) -> Result<String> {
        let command = docker_create_command(spec)?;
        let output = self.runner.run_capture(command.clone()).await?;
        ensure_success("create Docker container", &spec.name, &command, &output)?;
        let id = output.stdout_string()?.trim().to_owned();
        Ok(id)
    }

    pub(crate) async fn start_container(&self, container: &str) -> Result<()> {
        let command = docker_cmd(["start", container]);
        let output = self.runner.run_capture(command.clone()).await?;
        if output.exit_code == 0 || output.stderr_string_lossy().contains("already started") {
            Ok(())
        } else {
            ensure_success("start Docker container", container, &command, &output)
        }
    }

    pub(crate) async fn stop_container(
        &self,
        container: &str,
        timeout_seconds: Option<i32>,
    ) -> Result<()> {
        let mut command = docker_cmd(["stop"]);
        if let Some(seconds) = timeout_seconds {
            command = command.arg("--time").arg(seconds.to_string());
        }
        let command = command.arg(container);
        let output = self.runner.run_capture(command.clone()).await?;
        if output.exit_code == 0 || is_not_found_or_not_running(&output) {
            Ok(())
        } else {
            ensure_success("stop Docker container", container, &command, &output)
        }
    }

    pub(crate) async fn remove_container(
        &self,
        container: &str,
        force: bool,
        remove_volumes: bool,
    ) -> Result<()> {
        let mut command = docker_cmd(["rm"]);
        if force {
            command = command.arg("--force");
        }
        if remove_volumes {
            command = command.arg("--volumes");
        }
        command = command.arg(container);
        self.run_ok_or_not_found("remove Docker container", container, command)
            .await
    }

    pub(crate) async fn wait_container(&self, container: &str) -> Result<i64> {
        let command = docker_cmd(["wait", container]);
        let output = self.runner.run_capture(command.clone()).await?;
        ensure_success("wait for Docker container", container, &command, &output)?;
        let text = output.stdout_string()?;
        text.trim().parse::<i64>().with_context(|| {
            format!("Failed to parse Docker container wait exit code: {container}")
        })
    }

    pub(crate) async fn inspect_container(&self, container: &str) -> Result<ContainerInspect> {
        let value = self
            .run_json_command(
                "inspect Docker container",
                container,
                docker_cmd(["container", "inspect", container]),
            )
            .await?;
        let mut containers: Vec<ContainerInspect> =
            serde_json::from_value(value).with_context(|| {
                format!("Failed to parse Docker container inspect output: {container}")
            })?;
        containers.pop().with_context(|| {
            format!("Docker container inspect returned no containers: {container}")
        })
    }

    pub(crate) async fn inspect_container_if_present(
        &self,
        container: &str,
    ) -> Result<Option<ContainerInspect>> {
        self.inspect_resource_if_present(
            "inspect Docker container",
            container,
            docker_cmd(["container", "inspect", "--", container]),
            "container",
            false,
        )
        .await
    }

    pub(crate) async fn list_workspace_containers(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<UpContainerSummary>> {
        self.list_workspace_containers_with_filters(workspace_id, &[])
            .await
    }

    pub(crate) async fn list_workspace_container_inspects(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<ContainerInspect>> {
        self.list_workspace_container_inspects_with_filters(workspace_id, &[])
            .await
    }

    pub(crate) async fn list_all_managed_container_inspects(
        &self,
    ) -> Result<Vec<ContainerInspect>> {
        self.list_container_inspects_with_filters(
            "decune-managed containers",
            &["label=decune.managed=true".to_owned()],
        )
        .await
    }

    pub(crate) async fn list_running_container_inspects(&self) -> Result<Vec<ContainerInspect>> {
        self.list_container_inspects_with_filters_and_scope("running Docker containers", &[], false)
            .await
    }

    pub(crate) async fn list_standalone_workspace_container_inspects(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<ContainerInspect>> {
        let containers = self
            .list_workspace_container_inspects_with_filters(workspace_id, &[])
            .await?;
        Ok(containers
            .into_iter()
            .filter(|container| {
                container
                    .config
                    .as_ref()
                    .and_then(|config| config.labels.as_ref())
                    .is_none_or(|labels| !labels.contains_key(COMPOSE_PROJECT_LABEL))
            })
            .collect())
    }

    pub(crate) async fn list_compose_service_containers(
        &self,
        workspace_id: &str,
        project_name: &str,
        service: &str,
    ) -> Result<Vec<UpContainerSummary>> {
        self.list_workspace_containers_with_filters(
            workspace_id,
            &[
                format!("label={COMPOSE_PROJECT_LABEL}={project_name}"),
                format!("label={COMPOSE_SERVICE_LABEL}={service}"),
            ],
        )
        .await
    }

    pub(crate) async fn list_compose_service_containers_by_project(
        &self,
        project_name: &str,
        service: &str,
    ) -> Result<Vec<UpContainerSummary>> {
        self.list_container_inspects_with_filters(
            project_name,
            &[
                format!("label={COMPOSE_PROJECT_LABEL}={project_name}"),
                format!("label={COMPOSE_SERVICE_LABEL}={service}"),
            ],
        )
        .await?
        .into_iter()
        .map(up_container_summary_from_inspect)
        .collect()
    }

    pub(crate) async fn list_compose_project_container_inspects_by_project(
        &self,
        project_name: &str,
    ) -> Result<Vec<ContainerInspect>> {
        self.list_container_inspects_with_filters(
            project_name,
            &[format!("label={COMPOSE_PROJECT_LABEL}={project_name}")],
        )
        .await
    }

    pub(crate) async fn list_compose_project_containers(
        &self,
        workspace_id: &str,
        project_name: &str,
    ) -> Result<Vec<UpContainerSummary>> {
        self.list_workspace_containers_with_filters(
            workspace_id,
            &[format!("label={COMPOSE_PROJECT_LABEL}={project_name}")],
        )
        .await
    }

    pub(crate) async fn list_workspace_compose_project_names(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<String>> {
        let containers = self
            .list_workspace_container_inspects_with_filters(workspace_id, &[])
            .await?;
        let mut project_names = containers
            .iter()
            .filter_map(|container| {
                container
                    .config
                    .as_ref()
                    .and_then(|config| config.labels.as_ref())
                    .and_then(compose_project_name_from_labels)
            })
            .collect::<Vec<_>>();
        project_names.sort();
        project_names.dedup();
        Ok(project_names)
    }

    pub(crate) async fn list_containers_for_compose_project(
        &self,
        project_name: &str,
    ) -> Result<Vec<UpContainerSummary>> {
        let containers = self
            .list_compose_project_container_inspects_by_project(project_name)
            .await?;
        containers
            .into_iter()
            .map(up_container_summary_from_inspect)
            .collect()
    }

    async fn list_workspace_containers_with_filters(
        &self,
        workspace_id: &str,
        extra_filters: &[String],
    ) -> Result<Vec<UpContainerSummary>> {
        self.list_workspace_container_inspects_with_filters(workspace_id, extra_filters)
            .await?
            .into_iter()
            .map(up_container_summary_from_inspect)
            .collect()
    }

    async fn list_workspace_container_inspects_with_filters(
        &self,
        workspace_id: &str,
        extra_filters: &[String],
    ) -> Result<Vec<ContainerInspect>> {
        let mut filters = vec![
            "label=decune.managed=true".to_owned(),
            format!("label=decune.workspace_id={workspace_id}"),
        ];
        filters.extend(extra_filters.iter().cloned());

        self.list_container_inspects_with_filters(workspace_id, &filters)
            .await
    }

    async fn list_container_inspects_with_filters(
        &self,
        target: &str,
        filters: &[String],
    ) -> Result<Vec<ContainerInspect>> {
        self.list_container_inspects_with_filters_and_scope(target, filters, true)
            .await
    }

    async fn list_container_inspects_with_filters_and_scope(
        &self,
        target: &str,
        filters: &[String],
        include_stopped: bool,
    ) -> Result<Vec<ContainerInspect>> {
        let mut command = docker_cmd(["ps"]);
        if include_stopped {
            command = command.arg("--all");
        }
        for filter in filters {
            command = command.arg("--filter").arg(filter);
        }
        command = command.arg("--format").arg("{{.ID}}");
        self.list_and_inspect_resources(
            "list Docker containers",
            target,
            command,
            "inspect Docker containers",
            "container",
            |ids| docker_cmd(["container", "inspect"]).args(ids.iter().map(String::as_str)),
        )
        .await
    }

    pub(crate) async fn list_compose_project_volumes(
        &self,
        project_name: &str,
    ) -> Result<Vec<String>> {
        let command = docker_cmd([
            "volume",
            "ls",
            "--filter",
            &format!("label={COMPOSE_PROJECT_LABEL}={project_name}"),
            "--format",
            "{{.Name}}",
        ]);
        let output = self.runner.run_capture(command.clone()).await?;
        ensure_success(
            "list Docker Compose volumes",
            project_name,
            &command,
            &output,
        )?;
        Ok(lines_from_output(&output.stdout_string()?))
    }

    pub(crate) async fn list_compose_project_networks(
        &self,
        project_name: &str,
    ) -> Result<Vec<String>> {
        let command = docker_cmd([
            "network",
            "ls",
            "--filter",
            &format!("label={COMPOSE_PROJECT_LABEL}={project_name}"),
            "--format",
            "{{.Name}}",
        ]);
        let output = self.runner.run_capture(command.clone()).await?;
        ensure_success(
            "list Docker Compose networks",
            project_name,
            &command,
            &output,
        )?;
        Ok(lines_from_output(&output.stdout_string()?))
    }

    pub(crate) async fn list_network_inspects(&self) -> Result<Vec<DockerNetworkInspect>> {
        let command = docker_cmd(["network", "ls", "--format", "{{.ID}}"]);
        self.list_and_inspect_resources(
            "list Docker networks",
            "Docker networks",
            command,
            "inspect Docker networks",
            "network",
            |ids| {
                docker_cmd(["network", "inspect"])
                    .args(ids.iter().map(String::as_str))
                    .arg("--format")
                    .arg("{{json .}}")
            },
        )
        .await
    }

    pub(crate) async fn remove_network(&self, network: &str) -> Result<()> {
        self.run_ok_or_not_found(
            "remove Docker network",
            network,
            docker_cmd(["network", "rm", network]),
        )
        .await
    }

    pub(crate) async fn exec_capture(
        &self,
        container: &str,
        spec: &crate::docker::exec::ExecCommandSpec,
    ) -> Result<crate::docker::exec::ExecOutput> {
        let command = docker_exec_command(container, spec, DockerExecMode::capture())?;
        let output = self.runner.run_capture(command).await?;
        Ok(crate::docker::exec::ExecOutput {
            stdout: output.stdout,
            stderr: output.stderr,
            exit_code: i64::from(output.exit_code),
        })
    }

    pub(crate) async fn exec_detached(
        &self,
        container: &str,
        spec: &crate::docker::exec::ExecCommandSpec,
    ) -> Result<()> {
        let command = docker_exec_command(container, spec, DockerExecMode::detached())?;
        let output = self.runner.run_capture(command.clone()).await?;
        ensure_success("start detached Docker exec", container, &command, &output)
    }

    pub(crate) async fn exec_attached_status(
        &self,
        container: &str,
        spec: &crate::docker::exec::ExecCommandSpec,
    ) -> Result<i64> {
        let command = docker_exec_command(container, spec, DockerExecMode::attached(spec.tty))?;
        let status = self
            .runner
            .run_status(command, RuntimeStdio::Inherit)
            .await?;
        Ok(i64::from(status))
    }

    pub(crate) async fn list_volumes(&self, workspace_id: &str) -> Result<Vec<String>> {
        let command = docker_cmd([
            "volume",
            "ls",
            "--filter",
            "label=decune.managed=true",
            "--filter",
            &format!("label=decune.workspace_id={workspace_id}"),
            "--format",
            "{{.Name}}",
        ]);
        let output = self.runner.run_capture(command.clone()).await?;
        ensure_success("list Docker volumes", workspace_id, &command, &output)?;
        Ok(output
            .stdout_string()?
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect())
    }

    pub(crate) async fn list_all_managed_volume_inspects(
        &self,
    ) -> Result<Vec<DockerVolumeInspect>> {
        let command = docker_cmd([
            "volume",
            "ls",
            "--filter",
            "label=decune.managed=true",
            "--format",
            "{{.Name}}",
        ]);
        self.list_and_inspect_resources(
            "list decune-managed Docker volumes",
            "decune-managed volumes",
            command,
            "inspect Docker volumes",
            "volume",
            |names| docker_cmd(["volume", "inspect"]).args(names.iter().map(String::as_str)),
        )
        .await
    }

    pub(crate) async fn inspect_volumes(
        &self,
        names: &[String],
    ) -> Result<Vec<DockerVolumeInspect>> {
        self.inspect_resources(
            "inspect Docker volumes",
            "workspace volumes",
            "volume",
            names,
            docker_cmd(["volume", "inspect", "--"]).args(names.iter().map(String::as_str)),
        )
        .await
    }

    pub(crate) async fn inspect_volume_if_present(
        &self,
        volume: &str,
    ) -> Result<Option<DockerVolumeInspect>> {
        self.inspect_resource_if_present(
            "inspect Docker volume",
            volume,
            docker_cmd(["volume", "inspect", "--", volume]),
            "volume",
            false,
        )
        .await
    }

    pub(crate) async fn inspect_config_if_present(
        &self,
        config: &str,
    ) -> Result<Option<DockerSwarmResourceInspect>> {
        self.inspect_resource_if_present(
            "inspect Docker config",
            config,
            docker_cmd(["config", "inspect", "--", config]),
            "config",
            true,
        )
        .await
    }

    pub(crate) async fn inspect_secret_if_present(
        &self,
        secret: &str,
    ) -> Result<Option<DockerSwarmResourceInspect>> {
        self.inspect_resource_if_present(
            "inspect Docker secret",
            secret,
            docker_cmd(["secret", "inspect", "--", secret]),
            "secret",
            true,
        )
        .await
    }

    pub(crate) async fn volume_in_use(&self, volume: &str) -> Result<bool> {
        let command = docker_cmd([
            "ps",
            "--all",
            "--filter",
            &format!("volume={volume}"),
            "--quiet",
        ]);
        let output = self
            .runner
            .run_capture(command.clone())
            .await
            .with_context(|| format!("Failed to list containers using Docker volume: {volume}"))?;
        ensure_success(
            "list containers using Docker volume",
            volume,
            &command,
            &output,
        )?;
        Ok(!output.stdout_string()?.trim().is_empty())
    }

    pub(crate) async fn remove_volume(&self, volume: &str) -> Result<VolumeRemoval> {
        let command = docker_cmd(["volume", "rm", "--force", volume]);
        let output = self
            .runner
            .run_capture(command.clone())
            .await
            .with_context(|| format!("Failed to remove Docker volume: {volume}"))?;
        if output.exit_code != 0 {
            if is_volume_in_use_error(&output.stderr_string_lossy(), volume) {
                return Ok(VolumeRemoval::InUse);
            }
            if !is_no_such_docker_resource_only(&output, "volume", &[volume.to_owned()]) {
                ensure_success("remove Docker volume", volume, &command, &output)?;
            }
        }
        Ok(VolumeRemoval::Removed)
    }

    async fn run_ok(&self, action: &str, target: &str, command: RuntimeCommand) -> Result<()> {
        let output = self.runner.run_capture(command.clone()).await?;
        ensure_success(action, target, &command, &output)
    }

    async fn run_ok_or_not_found(
        &self,
        action: &str,
        target: &str,
        command: RuntimeCommand,
    ) -> Result<()> {
        let output = self.runner.run_capture(command.clone()).await?;
        if output.exit_code == 0 || is_not_found(&output) {
            Ok(())
        } else {
            ensure_success(action, target, &command, &output)
        }
    }

    async fn list_and_inspect_resources<T>(
        &self,
        list_action: &str,
        target: &str,
        list_command: RuntimeCommand,
        inspect_action: &str,
        resource_kind: &str,
        build_inspect_command: impl FnOnce(&[String]) -> RuntimeCommand,
    ) -> Result<Vec<T>>
    where
        T: for<'de> Deserialize<'de>,
    {
        let output = self.runner.run_capture(list_command.clone()).await?;
        ensure_success(list_action, target, &list_command, &output)?;
        let resource_refs = lines_from_output(&output.stdout_string()?);
        self.inspect_resources(
            inspect_action,
            target,
            resource_kind,
            &resource_refs,
            build_inspect_command(&resource_refs),
        )
        .await
    }

    async fn inspect_resources<T: for<'de> Deserialize<'de>>(
        &self,
        inspect_action: &str,
        target: &str,
        resource_kind: &str,
        resource_refs: &[String],
        inspect_command: RuntimeCommand,
    ) -> Result<Vec<T>> {
        if resource_refs.is_empty() {
            return Ok(Vec::new());
        }

        let output = self.runner.run_capture(inspect_command.clone()).await?;
        if output.exit_code != 0
            && !is_no_such_docker_resource_only(&output, resource_kind, resource_refs)
        {
            ensure_success(inspect_action, target, &inspect_command, &output)?;
        }
        parse_json_sequence_output(inspect_action, target, &inspect_command, &output)
    }

    async fn inspect_resource_if_present<T>(
        &self,
        action: &str,
        target: &str,
        command: RuntimeCommand,
        resource_kind: &str,
        allow_swarm_unavailable: bool,
    ) -> Result<Option<T>>
    where
        T: for<'de> Deserialize<'de>,
    {
        let output = self.runner.run_capture(command.clone()).await?;
        if output.exit_code != 0 {
            let resource_refs = [target.to_owned()];
            if is_no_such_docker_resource_only(&output, resource_kind, &resource_refs) {
                return Ok(None);
            }
            if allow_swarm_unavailable && is_swarm_resource_unavailable(&output) {
                return Ok(None);
            }
            ensure_success(action, target, &command, &output)?;
        }

        let mut resources = parse_json_sequence_output(action, target, &command, &output)?;
        let Some(resource) = resources.pop() else {
            bail!("Docker {resource_kind} inspect returned no resources: {target}");
        };
        Ok(Some(resource))
    }

    async fn run_json_command<T: for<'de> Deserialize<'de>>(
        &self,
        action: &str,
        target: &str,
        command: RuntimeCommand,
    ) -> Result<T> {
        let output = self.runner.run_capture(command.clone()).await?;
        ensure_success(action, target, &command, &output)?;
        serde_json::from_slice(&output.stdout).with_context(|| {
            format!(
                "Failed to parse JSON output for {action}: {target}. stderr: {}",
                command.redact_output(&output.stderr_string_lossy())
            )
        })
    }

    async fn run_json_lines_command<T: for<'de> Deserialize<'de>>(
        &self,
        action: &str,
        target: &str,
        command: RuntimeCommand,
    ) -> Result<Vec<T>> {
        let output = self.runner.run_capture(command.clone()).await?;
        ensure_success(action, target, &command, &output)?;
        let stdout = output.stdout_string()?;
        stdout
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                serde_json::from_str::<T>(line)
                    .with_context(|| format!("Failed to parse JSON line for {action}: {target}"))
            })
            .collect()
    }
}

pub(crate) struct DockerBuildCliInput<'a> {
    pub(crate) image_tag: &'a str,
    pub(crate) dockerfile: &'a Path,
    pub(crate) context_tar: &'a [u8],
    pub(crate) labels: &'a BTreeMap<String, String>,
    pub(crate) build_args: &'a BTreeMap<String, String>,
    pub(crate) build_arg_redactions: &'a [String],
    pub(crate) options: &'a [String],
    pub(crate) target: Option<&'a str>,
    pub(crate) cache_from: &'a [String],
    pub(crate) no_cache: bool,
    pub(crate) pull: bool,
}

pub(crate) fn docker_build_command(input: &DockerBuildCliInput<'_>) -> RuntimeCommand {
    let dockerfile = input.dockerfile.to_string_lossy().into_owned();
    let mut command = docker_cmd(["build", "--tag", input.image_tag, "--file"]).arg(dockerfile);
    command = command.arg("--rm").arg("--force-rm");
    if input.no_cache {
        command = command.arg("--no-cache");
    }
    if input.pull {
        command = command.arg("--pull");
    }
    for option in input.options {
        command = command.arg(option);
    }
    for (key, value) in input.labels {
        command = command.arg("--label").arg(format!("{key}={value}"));
    }
    for (key, value) in input.build_args {
        command = command
            .env(key.clone(), value.clone())
            .arg("--build-arg")
            .arg(key.as_str());
    }
    if let Some(target) = input.target {
        command = command.arg("--target").arg(target);
    }
    for cache in input.cache_from {
        command = command.arg("--cache-from").arg(cache);
    }
    command
        .arg("-")
        .redact_values(input.build_arg_redactions.iter().cloned())
}

fn docker_create_command(spec: &ContainerCreateSpec) -> Result<RuntimeCommand> {
    let mut command = docker_cmd(["create", "--name", &spec.name]);
    for (key, value) in &spec.labels {
        command = command.arg("--label").arg(format!("{key}={value}"));
    }
    command = add_env_file(command, &spec.env).with_context(|| {
        format!(
            "Failed to set environment for Docker container {}",
            spec.name
        )
    })?;
    if let Some(working_dir) = &spec.working_dir {
        command = command.arg("--workdir").arg(working_dir);
    }
    if let Some(user) = &spec.user {
        command = command.arg("--user").arg(user);
    }
    let mut entrypoint_args = Vec::new();
    if let Some((entrypoint, args)) = spec
        .entrypoint
        .as_ref()
        .and_then(|entrypoint| entrypoint.split_first())
    {
        command = command.arg("--entrypoint").arg(entrypoint);
        entrypoint_args.extend(args.iter().cloned());
    }
    command = add_host_config_args(command, spec);
    for mount in &spec.mounts {
        command = command.arg("--mount").arg(mount.to_cli_mount());
    }
    for publish in &spec.publish_ports {
        command = command.arg("--publish").arg(publish.to_cli_publish());
    }
    command = command.arg(&spec.image);
    command = command.args(entrypoint_args);
    if let Some(command_args) = &spec.command {
        command = command.args(command_args);
    }
    Ok(command)
}

fn add_host_config_args(mut command: RuntimeCommand, spec: &ContainerCreateSpec) -> RuntimeCommand {
    if spec.host_config.init {
        command = command.arg("--init");
    }
    if spec.host_config.privileged {
        command = command.arg("--privileged");
    }
    for cap in &spec.host_config.cap_add {
        command = command.arg("--cap-add").arg(cap);
    }
    for opt in &spec.host_config.security_opt {
        command = command.arg("--security-opt").arg(opt);
    }
    for host in &spec.host_config.extra_hosts {
        command = command.arg("--add-host").arg(host);
    }
    for dns in &spec.host_config.dns {
        command = command.arg("--dns").arg(dns);
    }
    for dns_search in &spec.host_config.dns_search {
        command = command.arg("--dns-search").arg(dns_search);
    }
    for arg in &spec.host_config.run_args {
        command = command.arg(&arg.option).arg(&arg.value);
    }
    command
}

#[derive(Debug, Clone, Copy)]
struct DockerExecMode {
    interactive: bool,
    tty: bool,
    detached: bool,
}

impl DockerExecMode {
    const fn capture() -> Self {
        Self {
            interactive: false,
            tty: false,
            detached: false,
        }
    }

    const fn detached() -> Self {
        Self {
            interactive: false,
            tty: false,
            detached: true,
        }
    }

    const fn attached(tty: bool) -> Self {
        Self {
            interactive: true,
            tty,
            detached: false,
        }
    }
}

fn docker_exec_command(
    container: &str,
    spec: &crate::docker::exec::ExecCommandSpec,
    mode: DockerExecMode,
) -> Result<RuntimeCommand> {
    let mut command = docker_cmd(["exec"]);
    if mode.interactive {
        command = command.arg("--interactive");
    }
    if mode.tty {
        command = command.arg("--tty");
    }
    if mode.detached {
        command = command.arg("--detach");
    }
    if let Some(user) = &spec.user {
        command = command.arg("--user").arg(user);
    }
    if let Some(working_dir) = &spec.working_dir {
        command = command.arg("--workdir").arg(working_dir);
    }
    command = add_env_file(command, &spec.env).with_context(|| {
        format!("Failed to set exec environment for Docker container {container}")
    })?;
    command = command.redact_values(spec.redactions.clone());
    Ok(command.arg(container).args(&spec.command))
}

fn add_env_file(command: RuntimeCommand, env: &BTreeMap<String, String>) -> Result<RuntimeCommand> {
    if env.is_empty() {
        return Ok(command);
    }

    // Docker strips a BOM on the first line and one CR before each LF. Start with a
    // blank line and use CRLF so even a leading BOM or a trailing CR survives.
    let mut contents = String::from("\r\n");
    for (key, value) in env {
        if key.is_empty()
            || key.starts_with('#')
            || key.contains(['=', '\0'])
            || key.contains(char::is_whitespace)
        {
            bail!("Invalid environment variable name for Docker --env-file");
        }
        if value.contains(['\n', '\0']) {
            bail!("Docker --env-file cannot pass {key} because its value contains LF or NUL");
        }
        contents.push_str(key);
        contents.push('=');
        contents.push_str(value);
        contents.push_str("\r\n");
    }
    Ok(command.arg("--env-file").file_arg(contents))
}

fn docker_cmd<const N: usize>(args: [&str; N]) -> RuntimeCommand {
    RuntimeCommand::new("docker").args(args)
}

fn is_not_found(output: &RuntimeOutput) -> bool {
    let stderr = output.stderr_string_lossy().to_ascii_lowercase();
    stderr.contains("no such") || stderr.contains("not found")
}

fn is_volume_in_use_error(stderr: &str, volume: &str) -> bool {
    let conflict = format!("Error response from daemon: remove {volume}: volume is in use");
    match stderr.trim().strip_prefix(&conflict) {
        Some("") => true,
        Some(ids) => ids.starts_with(" - [") && ids.ends_with(']') && !ids.contains('\n'),
        None => false,
    }
}

fn familiar_image_reference(image: &str) -> &str {
    let name = image
        .strip_prefix("docker.io/")
        .or_else(|| image.strip_prefix("index.docker.io/"))
        .unwrap_or(image);
    name.strip_prefix("library/")
        .filter(|repo| !repo.contains('/'))
        .unwrap_or(name)
}

fn is_no_such_docker_resource_only(
    output: &RuntimeOutput,
    resource_kind: &str,
    resource_refs: &[String],
) -> bool {
    let stderr = output.stderr_string_lossy();
    if let ("image", [image]) = (resource_kind, resource_refs)
        && let Some((prefix, reported)) = stderr.trim().split_once("No such image: ")
        && matches!(prefix, "" | "Error: " | "Error response from daemon: ")
    {
        let requested = familiar_image_reference(image);
        let reported = familiar_image_reference(reported);
        return reported == requested
            || (!image_reference_has_tag_or_digest(requested)
                && reported.strip_suffix(":latest") == Some(requested));
    }

    let stderr = stderr.to_ascii_lowercase();
    let resource_refs = resource_refs
        .iter()
        .map(|resource_ref| resource_ref.to_ascii_lowercase())
        .collect::<Vec<_>>();
    let mut saw_resource_not_found = false;
    for line in stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let line = line
            .strip_prefix("error response from daemon:")
            .or_else(|| line.strip_prefix("error:"))
            .map_or(line, str::trim);
        let resource_not_found = resource_refs.iter().any(|resource_ref| {
            line == format!("no such {resource_kind}: {resource_ref}")
                || line == format!("no such object: {resource_ref}")
                || line == format!("{resource_kind} {resource_ref} not found")
                || line == format!("{resource_kind} {resource_ref}: not found")
                || line == format!("get {resource_ref}: no such {resource_kind}")
        });
        if !resource_not_found {
            return false;
        }
        saw_resource_not_found = true;
    }
    saw_resource_not_found
}

fn is_swarm_resource_unavailable(output: &RuntimeOutput) -> bool {
    let stderr = output.stderr_string_lossy().to_ascii_lowercase();
    stderr.contains("not a swarm manager")
        || stderr.contains("swarm mode is not enabled")
        || stderr.contains("not part of a swarm")
}

fn is_not_found_or_not_running(output: &RuntimeOutput) -> bool {
    let stderr = output.stderr_string_lossy().to_ascii_lowercase();
    is_not_found(output) || stderr.contains("is not running")
}

fn lines_from_output(output: &str) -> Vec<String> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

fn parse_json_sequence_output<T: for<'de> Deserialize<'de>>(
    action: &str,
    target: &str,
    command: &RuntimeCommand,
    output: &RuntimeOutput,
) -> Result<Vec<T>> {
    if output.stdout.is_empty() {
        return Ok(Vec::new());
    }
    if let Ok(values) = serde_json::from_slice::<Vec<T>>(&output.stdout) {
        return Ok(values);
    }
    if let Ok(value) = serde_json::from_slice::<T>(&output.stdout) {
        return Ok(vec![value]);
    }

    let stdout = output.stdout_string()?;
    stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str::<T>(line).with_context(|| {
                format!(
                    "Failed to parse JSON output for {action}: {target}. stderr: {}",
                    command.redact_output(&output.stderr_string_lossy())
                )
            })
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct DockerVolumeInspect {
    pub(crate) name: Option<String>,
    pub(crate) labels: Option<BTreeMap<String, String>>,
}

impl DockerVolumeInspect {
    pub(crate) fn is_anonymous(&self) -> bool {
        self.labels
            .as_ref()
            .is_some_and(|labels| labels.contains_key("com.docker.volume.anonymous"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct DockerNetworkInspect {
    pub(crate) name: Option<String>,
    pub(crate) scope: Option<String>,
    pub(crate) labels: Option<BTreeMap<String, String>>,
    #[serde(default, deserialize_with = "deserialize_null_as_empty_map")]
    pub(crate) containers: BTreeMap<String, serde_json::Value>,
    #[serde(rename = "IPAM")]
    pub(crate) ipam: Option<DockerNetworkIpam>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct DockerNetworkIpam {
    pub(crate) driver: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_as_empty_vec")]
    pub(crate) config: Vec<DockerNetworkIpamConfig>,
}

fn deserialize_null_as_empty_vec<'de, D, T>(
    deserializer: D,
) -> std::result::Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

fn deserialize_null_as_empty_map<'de, D, K, V>(
    deserializer: D,
) -> std::result::Result<BTreeMap<K, V>, D::Error>
where
    D: Deserializer<'de>,
    K: Deserialize<'de> + Ord,
    V: Deserialize<'de>,
{
    Ok(Option::<BTreeMap<K, V>>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct DockerNetworkIpamConfig {
    pub(crate) subnet: Option<String>,
    pub(crate) gateway: Option<String>,
    #[serde(rename = "IPRange")]
    pub(crate) ip_range: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_as_empty_map")]
    pub(crate) auxiliary_addresses: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct DockerSwarmResourceInspect {
    pub(crate) id: Option<String>,
    pub(crate) spec: Option<DockerSwarmResourceSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct DockerSwarmResourceSpec {
    pub(crate) name: Option<String>,
    pub(crate) labels: Option<BTreeMap<String, String>>,
}

fn up_container_summary_from_inspect(container: ContainerInspect) -> Result<UpContainerSummary> {
    let id = container
        .id
        .context("Docker container inspect output was missing Id")?;
    let name = container.name.map_or_else(
        || id.clone(),
        |name| name.trim_start_matches('/').to_owned(),
    );
    let labels = container
        .config
        .as_ref()
        .and_then(|config| config.labels.as_ref());
    let config_hash = labels
        .and_then(|labels| labels.get("decune.config_hash"))
        .cloned();
    let config_file = labels
        .and_then(|labels| labels.get("devcontainer.config_file"))
        .cloned();
    let mounts = container.mounts.map(|mounts| {
        mounts
            .into_iter()
            .filter_map(up_mount_summary_from_inspect)
            .collect()
    });
    let running = container
        .state
        .as_ref()
        .and_then(|state| state.running)
        .unwrap_or(false);

    Ok(UpContainerSummary {
        id,
        name,
        image_id: container.image,
        config_hash,
        config_file,
        mounts,
        running,
    })
}

pub(crate) fn up_mount_summary_from_inspect(
    mount: crate::docker::container::ContainerMount,
) -> Option<UpMountSummary> {
    let mount_type = mount_type_from_summary(mount.typ.as_deref())?;
    Some(UpMountSummary {
        source: mount.source,
        target: mount.destination?,
        mount_type,
        read_only: !mount.rw.unwrap_or(true),
    })
}

fn mount_type_from_summary(value: Option<&str>) -> Option<MountType> {
    match value {
        Some("bind") => Some(MountType::Bind),
        Some("volume") => Some(MountType::Volume),
        Some("tmpfs") => Some(MountType::Tmpfs),
        _ => None,
    }
}

pub(crate) trait DockerMountCliExt {
    fn to_cli_mount(&self) -> String;
}

impl DockerMountCliExt for DockerMountSpec {
    fn to_cli_mount(&self) -> String {
        let mut fields = vec![
            mount_field("type", mount_type_value(self.mount_type)),
            mount_field("target", &self.target),
        ];
        if let Some(source) = &self.source {
            fields.push(mount_field("source", source));
        }
        if self.read_only {
            fields.push("readonly".to_owned());
        }
        if let Some(consistency) = &self.consistency {
            fields.push(mount_field("consistency", consistency));
        }
        if let Some(bind_options) = &self.bind_options
            && let Some(propagation) = bind_options.propagation
        {
            fields.push(mount_field("bind-propagation", propagation.as_str()));
        }
        if let Some(volume_options) = &self.volume_options {
            if volume_options.no_copy == Some(true) {
                fields.push("volume-nocopy".to_owned());
            }
            if let Some(subpath) = &volume_options.subpath {
                fields.push(mount_field("volume-subpath", subpath));
            }
            if let Some(labels) = &volume_options.labels {
                for (key, value) in labels {
                    fields.push(mount_field("volume-label", &format!("{key}={value}")));
                }
            }
            if let Some(driver_config) = &volume_options.driver_config {
                if let Some(name) = &driver_config.name {
                    fields.push(mount_field("volume-driver", name));
                }
                if let Some(options) = &driver_config.options {
                    for (key, value) in options {
                        fields.push(mount_field("volume-opt", &format!("{key}={value}")));
                    }
                }
            }
        }
        fields.join(",")
    }
}

fn mount_field(key: &str, value: &str) -> String {
    quote_mount_csv_field(&format!("{key}={value}"))
}

fn quote_mount_csv_field(field: &str) -> String {
    if !field.contains([',', '"', '\n', '\r']) {
        return field.to_owned();
    }

    let mut quoted = String::with_capacity(field.len() + 2);
    quoted.push('"');
    for character in field.chars() {
        if character == '"' {
            quoted.push('"');
        }
        quoted.push(character);
    }
    quoted.push('"');
    quoted
}

const fn mount_type_value(mount_type: MountType) -> &'static str {
    match mount_type {
        MountType::Bind => "bind",
        MountType::Volume => "volume",
        MountType::Tmpfs => "tmpfs",
    }
}

pub(crate) trait DockerPublishCliExt {
    fn to_cli_publish(&self) -> String;
}

impl DockerPublishCliExt for DockerPublishPort {
    fn to_cli_publish(&self) -> String {
        let protocol = match self.protocol {
            PortProtocol::Tcp => "tcp",
            PortProtocol::Udp => "udp",
        };
        let mut value = match (&self.host_ip, self.host) {
            (None, None) => self.container.to_string(),
            (None, Some(host)) => format!("{host}:{}", self.container),
            (Some(host_ip), None) => {
                format!("{}::{}", docker_publish_host_ip(host_ip), self.container)
            }
            (Some(host_ip), Some(host)) => {
                format!(
                    "{}:{host}:{}",
                    docker_publish_host_ip(host_ip),
                    self.container
                )
            }
        };
        value.push('/');
        value.push_str(protocol);
        value
    }
}

fn docker_publish_host_ip(host_ip: &str) -> String {
    if host_ip.contains(':') && !(host_ip.starts_with('[') && host_ip.ends_with(']')) {
        format!("[{host_ip}]")
    } else {
        host_ip.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, path::Path, sync::Arc};

    use crate::{
        config::types::{MountType, PortProtocol},
        docker::{
            container::{ContainerCreateSpec, ContainerHostConfig, DockerRunArg},
            exec::ExecCommandSpec,
            mounts::{DockerMountSpec, MountBindOptions, MountVolumeOptions},
            ports::DockerPublishPort,
        },
        runtime::{
            command::{FakeRuntimeCommand, RuntimeOutput},
            docker_cli::{
                DockerBuildCliInput, DockerCli, DockerExecMode, DockerMountCliExt,
                DockerPublishCliExt, docker_build_command, docker_create_command,
                docker_exec_command,
            },
        },
    };

    #[test]
    fn compose_project_name_is_extracted_only_from_non_empty_label() {
        let labels = BTreeMap::from([(
            "com.docker.compose.project".to_owned(),
            "decune-project-abc123".to_owned(),
        )]);
        assert_eq!(
            super::compose_project_name_from_labels(&labels),
            Some("decune-project-abc123".to_owned())
        );

        let empty = BTreeMap::from([("com.docker.compose.project".to_owned(), String::new())]);
        assert_eq!(super::compose_project_name_from_labels(&empty), None);
        assert_eq!(
            super::compose_project_name_from_labels(&BTreeMap::new()),
            None
        );
    }

    #[test]
    fn list_network_inspects_uses_ids_and_accepts_missing_network_partial_output() {
        let runner = FakeRuntimeCommand::new(vec![
            Ok(runtime_output(
                br#"{"Name":"other_net","Driver":"bridge","Scope":"local","Labels":{"com.docker.compose.project":"other"},"IPAM":{"Driver":"default","Config":[{"Subnet":"172.28.0.0/16","Gateway":"172.28.0.1","IPRange":"172.28.128.0/17","AuxiliaryAddresses":{"reserved":"172.28.0.10"}}]}}
{"Name":"host","Driver":"host","Scope":"local","Labels":{},"IPAM":{"Driver":"default","Config":null}}
"#,
                b"Error: No such network: removed\n",
                1,
            )),
            Ok(output(b"id-one\nid-two\nremoved\n")),
        ]);
        let client = DockerCli::new(Arc::new(runner.clone()));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let networks = runtime.block_on(client.list_network_inspects()).unwrap();

        assert_eq!(networks.len(), 2);
        assert_eq!(networks[0].name.as_deref(), Some("other_net"));
        assert_eq!(networks[0].scope.as_deref(), Some("local"));
        assert_eq!(
            networks[0]
                .ipam
                .as_ref()
                .and_then(|ipam| ipam.driver.as_deref()),
            Some("default")
        );
        assert_eq!(
            networks[0]
                .ipam
                .as_ref()
                .and_then(|ipam| ipam.config.first())
                .and_then(|config| config.subnet.as_deref()),
            Some("172.28.0.0/16")
        );
        let ipam_config = networks[0]
            .ipam
            .as_ref()
            .and_then(|ipam| ipam.config.first())
            .unwrap();
        assert_eq!(ipam_config.ip_range.as_deref(), Some("172.28.128.0/17"));
        assert_eq!(
            ipam_config
                .auxiliary_addresses
                .get("reserved")
                .map(String::as_str),
            Some("172.28.0.10")
        );
        assert!(
            networks[1]
                .ipam
                .as_ref()
                .is_some_and(|ipam| ipam.config.is_empty())
        );
        let commands = runner.commands();
        assert_eq!(
            commands[0].args_vec(),
            ["network", "ls", "--format", "{{.ID}}"]
        );
        assert_eq!(
            commands[1].args_vec(),
            [
                "network",
                "inspect",
                "id-one",
                "id-two",
                "removed",
                "--format",
                "{{json .}}"
            ]
        );
    }

    #[test]
    fn list_network_inspects_rejects_unrelated_not_found_error() {
        let runner = FakeRuntimeCommand::new(vec![
            Ok(runtime_output(
                br#"{"Name":"other_net","Scope":"local","IPAM":{"Driver":"default","Config":[]}}"#,
                b"Error response from daemon: network plugin not found\n",
                1,
            )),
            Ok(output(b"id-one\n")),
        ]);
        let client = DockerCli::new(Arc::new(runner));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let error = runtime
            .block_on(client.list_network_inspects())
            .unwrap_err();

        assert!(error.to_string().contains("network plugin not found"));
    }

    #[test]
    fn stop_preserves_container_grace_period_unless_a_timeout_is_requested() {
        let runner = FakeRuntimeCommand::new(vec![Ok(output(b"")), Ok(output(b""))]);
        let client = DockerCli::new(Arc::new(runner.clone()));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            client.stop_container("service", None).await.unwrap();
            client.stop_container("app", Some(12)).await.unwrap();
        });
        let commands = runner.commands();
        assert_eq!(commands[0].args_vec(), ["stop", "service"]);
        assert_eq!(commands[1].args_vec(), ["stop", "--time", "12", "app"]);
    }

    #[test]
    fn list_container_inspects_uses_ps_ids_and_inspect_label_maps() {
        let runner = FakeRuntimeCommand::new(vec![
            Ok(output(
                br#"[{
                    "Id":"app-id",
                    "Name":"/fixed-app",
                    "Config":{"Labels":{"com.docker.compose.project":"other-project","custom":"a,b"}}
                }]"#,
            )),
            Ok(output(b"app-id\n")),
        ]);
        let client = DockerCli::new(Arc::new(runner.clone()));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let containers = runtime
            .block_on(client.list_container_inspects_with_filters("Docker containers", &[]))
            .unwrap();

        assert_eq!(containers.len(), 1);
        assert_eq!(
            containers[0]
                .config
                .as_ref()
                .and_then(|config| config.labels.as_ref())
                .and_then(|labels| labels.get("custom"))
                .map(String::as_str),
            Some("a,b")
        );
        let commands = runner.commands();
        assert_eq!(commands.len(), 2);
        assert_eq!(
            commands[0].args_vec(),
            ["ps", "--all", "--format", "{{.ID}}"]
        );
        assert_eq!(commands[1].args_vec(), ["container", "inspect", "app-id"]);
    }

    #[test]
    fn list_container_inspects_accepts_missing_container_partial_output() {
        let runner = FakeRuntimeCommand::new(vec![
            Ok(runtime_output(
                br#"[{"Id":"kept-id","Name":"/kept"}]"#,
                b"Error: No such container: removed-id\n",
                1,
            )),
            Ok(output(b"kept-id\nremoved-id\n")),
        ]);
        let client = DockerCli::new(Arc::new(runner));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let containers = runtime
            .block_on(client.list_container_inspects_with_filters("Docker containers", &[]))
            .unwrap();

        assert_eq!(containers.len(), 1);
        assert_eq!(containers[0].name.as_deref(), Some("/kept"));
    }

    #[test]
    fn list_running_container_inspects_omits_all_scope_and_accepts_disappearing_container() {
        let runner = FakeRuntimeCommand::new(vec![
            Ok(runtime_output(
                br#"[{"Id":"kept-id","Name":"/kept"}]"#,
                b"Error: No such container: removed-id\n",
                1,
            )),
            Ok(output(b"kept-id\nremoved-id\n")),
        ]);
        let client = DockerCli::new(Arc::new(runner.clone()));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let containers = runtime
            .block_on(client.list_running_container_inspects())
            .unwrap();

        assert_eq!(containers.len(), 1);
        let commands = runner.commands();
        assert_eq!(commands[0].args_vec(), ["ps", "--format", "{{.ID}}"]);
        assert_eq!(
            commands[1].args_vec(),
            ["container", "inspect", "kept-id", "removed-id"]
        );
    }

    #[test]
    fn list_container_inspects_rejects_non_not_found_partial_error() {
        let runner = FakeRuntimeCommand::new(vec![
            Ok(runtime_output(
                br#"[{"Id":"kept-id","Name":"/kept"}]"#,
                b"Error response from daemon: permission denied\n",
                1,
            )),
            Ok(output(b"kept-id\n")),
        ]);
        let client = DockerCli::new(Arc::new(runner));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let error = runtime
            .block_on(client.list_container_inspects_with_filters("Docker containers", &[]))
            .unwrap_err();

        assert!(error.to_string().contains("permission denied"));
    }

    #[test]
    fn list_all_managed_volume_inspects_uses_list_and_inspect_helper() {
        let runner = FakeRuntimeCommand::new(vec![
            Ok(output(
                br#"[{"Name":"cache","Labels":{"com.docker.compose.project":"other"}}]"#,
            )),
            Ok(output(b"cache\n")),
        ]);
        let client = DockerCli::new(Arc::new(runner.clone()));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let volumes = runtime
            .block_on(client.list_all_managed_volume_inspects())
            .unwrap();

        assert_eq!(volumes.len(), 1);
        assert_eq!(volumes[0].name.as_deref(), Some("cache"));
        assert_eq!(
            runner.commands()[0].args_vec(),
            [
                "volume",
                "ls",
                "--filter",
                "label=decune.managed=true",
                "--format",
                "{{.Name}}"
            ]
        );
    }

    #[test]
    fn list_all_managed_volume_inspects_accepts_missing_volume_partial_output() {
        let runner = FakeRuntimeCommand::new(vec![
            Ok(runtime_output(
                br#"[{"Name":"cache","Labels":{"com.docker.compose.project":"other"}}]"#,
                b"Error: No such volume: removed\n",
                1,
            )),
            Ok(output(b"cache\nremoved\n")),
        ]);
        let client = DockerCli::new(Arc::new(runner));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let volumes = runtime
            .block_on(client.list_all_managed_volume_inspects())
            .unwrap();

        assert_eq!(volumes.len(), 1);
        assert_eq!(volumes[0].name.as_deref(), Some("cache"));
    }

    #[test]
    fn list_all_managed_volume_inspects_rejects_non_not_found_partial_error() {
        let runner = FakeRuntimeCommand::new(vec![
            Ok(runtime_output(
                br#"[{"Name":"cache"}]"#,
                b"Error response from daemon: volume store unavailable\n",
                1,
            )),
            Ok(output(b"cache\n")),
        ]);
        let client = DockerCli::new(Arc::new(runner));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let error = runtime
            .block_on(client.list_all_managed_volume_inspects())
            .unwrap_err();

        assert!(error.to_string().contains("volume store unavailable"));
    }

    #[rstest::rstest]
    #[case("ubuntu", "ubuntu:latest")]
    #[case("docker.io/library/ubuntu:24.04", "ubuntu:24.04")]
    #[case("docker.io/team/base", "team/base:latest")]
    #[case("localhost:5000/base", "localhost:5000/base:latest")]
    #[case("sha256:abcd", "sha256:abcd")]
    fn inspect_image_if_present_accepts_normalized_missing_image(
        #[case] image: &str,
        #[case] reported: &str,
    ) {
        let stderr = format!("Error response from daemon: No such image: {reported}\n");
        let runner = FakeRuntimeCommand::new(vec![Ok(runtime_output(b"", stderr.as_bytes(), 1))]);
        let client = DockerCli::new(Arc::new(runner));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();

        let inspect = runtime
            .block_on(client.inspect_image_if_present(image))
            .unwrap();
        assert!(inspect.is_none());
    }

    #[rstest::rstest]
    #[case("sha256:abcd", "snapshot not found")]
    #[case("ubuntu", "No such image: other:latest")]
    #[case("ubuntu:24.04", "No such image: ubuntu:latest")]
    #[case("ubuntu:24.04", "No such image: ubuntu:24.04:latest")]
    #[case("docker.io/team/base:RC", "No such image: team/base:rc")]
    #[case("registry.example/ubuntu", "No such image: ubuntu:latest")]
    #[case("ubuntu", "No such image: ubuntu:latest\npermission denied")]
    fn inspect_image_if_present_propagates_unrelated_not_found_errors(
        #[case] image: &str,
        #[case] message: &str,
    ) {
        let stderr = format!("Error response from daemon: {message}\n");
        let runner = FakeRuntimeCommand::new(vec![Ok(runtime_output(b"", stderr.as_bytes(), 1))]);
        let client = DockerCli::new(Arc::new(runner));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let error = runtime
            .block_on(client.inspect_image_if_present(image))
            .unwrap_err();

        assert!(error.to_string().contains(message));
    }

    #[test]
    fn inspect_volume_if_present_returns_none_for_missing_volume() {
        let runner = FakeRuntimeCommand::new(vec![Ok(runtime_output(
            b"",
            b"Error: No such volume: fixed-cache\n",
            1,
        ))]);
        let client = DockerCli::new(Arc::new(runner));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let volume = runtime
            .block_on(client.inspect_volume_if_present("fixed-cache"))
            .unwrap();

        assert!(volume.is_none());
    }

    #[test]
    fn inspect_volume_if_present_returns_volume() {
        let runner = FakeRuntimeCommand::new(vec![Ok(output(
            br#"[{"Name":"fixed-cache","Labels":{"com.docker.compose.project":"other"}}]"#,
        ))]);
        let client = DockerCli::new(Arc::new(runner.clone()));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let volume = runtime
            .block_on(client.inspect_volume_if_present("fixed-cache"))
            .unwrap()
            .unwrap();

        assert_eq!(volume.name.as_deref(), Some("fixed-cache"));
        assert_eq!(
            runner.commands()[0].args_vec(),
            ["volume", "inspect", "--", "fixed-cache"]
        );
    }

    #[test]
    fn inspect_volume_if_present_rejects_unrelated_not_found_error() {
        let runner = FakeRuntimeCommand::new(vec![Ok(runtime_output(
            b"",
            b"Error response from daemon: volume driver not found\n",
            1,
        ))]);
        let client = DockerCli::new(Arc::new(runner));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let error = runtime
            .block_on(client.inspect_volume_if_present("fixed-cache"))
            .unwrap_err();

        assert!(error.to_string().contains("volume driver not found"));
    }

    #[test]
    fn docker_resource_not_found_requires_requested_resource_only() {
        let requested = vec!["removed".to_owned()];
        let missing = runtime_output(
            b"",
            b"Error response from daemon: network removed not found\n",
            1,
        );
        assert!(super::is_no_such_docker_resource_only(
            &missing, "network", &requested
        ));

        let missing_object = runtime_output(b"", b"Error: No such object: removed\n", 1);
        assert!(super::is_no_such_docker_resource_only(
            &missing_object,
            "network",
            &requested
        ));

        let missing_volume = runtime_output(
            b"",
            b"Error response from daemon: get removed: no such volume\n",
            1,
        );
        assert!(super::is_no_such_docker_resource_only(
            &missing_volume,
            "volume",
            &requested
        ));

        for stderr in [
            b"Error response from daemon: network plugin not found\n".as_slice(),
            b"Error: No such network: other\n".as_slice(),
            b"Error: No such network: removed\npermission denied\n".as_slice(),
        ] {
            let output = runtime_output(b"", stderr, 1);
            assert!(!super::is_no_such_docker_resource_only(
                &output, "network", &requested
            ));
        }
    }

    #[test]
    fn optional_resource_inspects_separate_option_like_names_from_flags() {
        let runner = FakeRuntimeCommand::new(vec![
            Ok(runtime_output(b"", b"Error: no such secret: --fixed\n", 1)),
            Ok(runtime_output(b"", b"Error: no such config: --fixed\n", 1)),
            Ok(runtime_output(b"", b"Error: No such volume: --fixed\n", 1)),
            Ok(runtime_output(
                b"",
                b"Error: No such container: --fixed\n",
                1,
            )),
        ]);
        let client = DockerCli::new(Arc::new(runner.clone()));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        assert!(
            runtime
                .block_on(client.inspect_container_if_present("--fixed"))
                .unwrap()
                .is_none()
        );
        assert!(
            runtime
                .block_on(client.inspect_volume_if_present("--fixed"))
                .unwrap()
                .is_none()
        );
        assert!(
            runtime
                .block_on(client.inspect_config_if_present("--fixed"))
                .unwrap()
                .is_none()
        );
        assert!(
            runtime
                .block_on(client.inspect_secret_if_present("--fixed"))
                .unwrap()
                .is_none()
        );

        let commands = runner.commands();
        assert_eq!(
            commands[0].args_vec(),
            ["container", "inspect", "--", "--fixed"]
        );
        assert_eq!(
            commands[1].args_vec(),
            ["volume", "inspect", "--", "--fixed"]
        );
        assert_eq!(
            commands[2].args_vec(),
            ["config", "inspect", "--", "--fixed"]
        );
        assert_eq!(
            commands[3].args_vec(),
            ["secret", "inspect", "--", "--fixed"]
        );
    }

    #[test]
    fn inspect_config_if_present_returns_none_when_swarm_is_unavailable() {
        let runner = FakeRuntimeCommand::new(vec![Ok(runtime_output(
            b"",
            b"This node is not a swarm manager\n",
            1,
        ))]);
        let client = DockerCli::new(Arc::new(runner));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let config = runtime
            .block_on(client.inspect_config_if_present("fixed-config"))
            .unwrap();

        assert!(config.is_none());
    }

    #[test]
    fn inspect_config_if_present_rejects_non_swarm_unavailable_errors() {
        let runner = FakeRuntimeCommand::new(vec![Ok(runtime_output(
            b"",
            b"custom swarm proxy failed\n",
            1,
        ))]);
        let client = DockerCli::new(Arc::new(runner));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let error = runtime
            .block_on(client.inspect_config_if_present("fixed-config"))
            .unwrap_err();

        assert!(error.to_string().contains("custom swarm proxy failed"));
    }

    #[test]
    fn docker_build_command_uses_argv_for_dockerfile_plan() {
        let command = docker_build_command(&DockerBuildCliInput {
            image_tag: "decune/test:hash",
            dockerfile: Path::new("/work/Dockerfile"),
            context_tar: b"",
            labels: &BTreeMap::from([("decune.managed".to_owned(), "true".to_owned())]),
            build_args: &BTreeMap::from([("VARIANT".to_owned(), "bookworm".to_owned())]),
            build_arg_redactions: &[],
            options: &[
                "--platform=linux/amd64".to_owned(),
                "--ssh=default".to_owned(),
            ],
            target: Some("dev"),
            cache_from: &["type=registry,ref=example/cache:latest".to_owned()],
            no_cache: true,
            pull: true,
        });

        assert_eq!(command.program(), "docker");
        assert!(command.current_dir_path().is_none());
        assert!(command.args_vec().contains(&"build".to_owned()));
        assert!(command.args_vec().contains(&"--build-arg".to_owned()));
        assert!(
            command
                .args_vec()
                .contains(&"--platform=linux/amd64".to_owned())
        );
        assert!(!command.sanitized_display().contains("sh -c"));
    }

    #[test]
    fn docker_build_command_keeps_build_arg_values_out_of_argv() {
        let command = docker_build_command(&DockerBuildCliInput {
            image_tag: "decune/test:hash",
            dockerfile: Path::new("/work/Dockerfile"),
            context_tar: b"",
            labels: &BTreeMap::new(),
            build_args: &BTreeMap::from([("TOKEN".to_owned(), "test-secret".to_owned())]),
            build_arg_redactions: &["test-secret".to_owned()],
            options: &[],
            target: None,
            cache_from: &[],
            no_cache: false,
            pull: false,
        });

        assert!(
            !command
                .args_vec()
                .iter()
                .any(|arg| arg.contains("test-secret"))
        );
        assert!(!command.sanitized_display().contains("test-secret"));
        assert!(
            command
                .args_vec()
                .windows(2)
                .any(|args| { args[0] == "--build-arg" && args[1] == "TOKEN" })
        );
        assert_eq!(
            command.env_value("TOKEN").map(String::as_str),
            Some("test-secret")
        );
    }

    #[test]
    fn docker_build_command_uses_stdin_context_arg_for_tar_context() {
        let command = docker_build_command(&DockerBuildCliInput {
            image_tag: "decune/test:hash",
            dockerfile: Path::new("docker/Dockerfile"),
            context_tar: b"tar-bytes",
            labels: &BTreeMap::new(),
            build_args: &BTreeMap::new(),
            build_arg_redactions: &[],
            options: &["--network".to_owned(), "host".to_owned()],
            target: None,
            cache_from: &[],
            no_cache: false,
            pull: false,
        });

        assert_eq!(arg_after(&command, "--file"), Some("docker/Dockerfile"));
        let network_index = command
            .args_vec()
            .iter()
            .position(|arg| arg == "--network")
            .unwrap();
        let context_index = command.args_vec().len() - 1;
        assert!(network_index < context_index);
        assert_eq!(command.args_vec().last().map(String::as_str), Some("-"));
    }

    #[test]
    fn docker_build_sends_tar_context_to_stdin() {
        let runner = FakeRuntimeCommand::new(vec![Ok(output(b"built\n"))]);
        let client = DockerCli::new(Arc::new(runner.clone()));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        runtime
            .block_on(client.build(DockerBuildCliInput {
                image_tag: "decune/test:hash",
                dockerfile: Path::new("Dockerfile"),
                context_tar: b"tar-bytes",
                labels: &BTreeMap::new(),
                build_args: &BTreeMap::new(),
                build_arg_redactions: &[],
                options: &[],
                target: None,
                cache_from: &[],
                no_cache: false,
                pull: false,
            }))
            .unwrap();

        assert_eq!(runner.stdin(), vec![Some(b"tar-bytes".to_vec())]);
    }

    #[test]
    fn docker_create_command_maps_container_plan_to_argv() {
        let spec = ContainerCreateSpec {
            image: "alpine:3.20".to_owned(),
            name: "decune-test".to_owned(),
            entrypoint: Some(vec!["/bin/sh".to_owned()]),
            command: Some(vec!["-c".to_owned(), "sleep 1".to_owned()]),
            labels: BTreeMap::from([("decune.managed".to_owned(), "true".to_owned())]),
            env: BTreeMap::from([("WORKSPACE".to_owned(), "/workspaces/project".to_owned())]),
            working_dir: Some("/workspaces/project".to_owned()),
            user: Some("vscode".to_owned()),
            mounts: vec![DockerMountSpec {
                source: Some("/host/project".to_owned()),
                target: "/workspaces/project".to_owned(),
                mount_type: MountType::Bind,
                read_only: true,
                consistency: None,
                bind_options: None,
                volume_options: None,
            }],
            publish_ports: vec![DockerPublishPort {
                container: 8080,
                host: Some(18080),
                host_ip: Some("127.0.0.1".to_owned()),
                protocol: PortProtocol::Tcp,
            }],
            host_config: ContainerHostConfig {
                init: true,
                privileged: false,
                cap_add: vec!["SYS_PTRACE".to_owned()],
                security_opt: Vec::new(),
                extra_hosts: Vec::new(),
                dns: Vec::new(),
                dns_search: Vec::new(),
                run_args: vec![
                    DockerRunArg {
                        option: "--network".to_owned(),
                        value: "host".to_owned(),
                    },
                    DockerRunArg {
                        option: "--device".to_owned(),
                        value: "/dev/fuse".to_owned(),
                    },
                ],
            },
        };

        let command = docker_create_command(&spec).unwrap();

        assert_eq!(command.program(), "docker");
        assert_eq!(command.args_vec()[0], "create");
        assert!(command.args_vec().contains(&"--mount".to_owned()));
        assert!(command.args_vec().contains(&"--publish".to_owned()));
        assert_eq!(arg_after(&command, "--entrypoint"), Some("/bin/sh"));
        assert_eq!(
            arg_after(&command, "--publish"),
            Some("127.0.0.1:18080:8080/tcp")
        );
        assert_eq!(arg_after(&command, "--network"), Some("host"));
        assert_eq!(arg_after(&command, "--device"), Some("/dev/fuse"));
        assert!(!command.sanitized_display().contains("sh -c docker"));
    }

    #[test]
    fn docker_create_command_keeps_container_env_out_of_argv_and_host_env() {
        let spec = ContainerCreateSpec {
            image: "alpine:3.20".to_owned(),
            name: "decune-test".to_owned(),
            entrypoint: None,
            command: None,
            labels: BTreeMap::new(),
            env: BTreeMap::from([
                ("API_TOKEN".to_owned(), "test-secret".to_owned()),
                ("HOME".to_owned(), "/container".to_owned()),
                ("DOCKER_CONTEXT".to_owned(), "container-only".to_owned()),
            ]),
            working_dir: None,
            user: None,
            mounts: Vec::new(),
            publish_ports: Vec::new(),
            host_config: ContainerHostConfig::default(),
        };

        let command = docker_create_command(&spec).unwrap();

        assert!(
            !command
                .args_vec()
                .iter()
                .any(|arg| arg.contains("test-secret"))
        );
        assert!(!command.sanitized_display().contains("test-secret"));
        assert!(command.envs().is_empty());
        assert!(arg_after(&command, "--env-file").is_some());
        assert!(!command.args_vec().iter().any(|arg| arg == "--env"));
    }

    #[test]
    fn docker_create_command_maps_multi_element_entrypoint_to_cli_shape() {
        let spec = ContainerCreateSpec {
            image: "alpine:3.20".to_owned(),
            name: "decune-test".to_owned(),
            entrypoint: Some(vec!["/bin/sh".to_owned(), "-c".to_owned()]),
            command: Some(vec!["echo ok".to_owned()]),
            labels: BTreeMap::new(),
            env: BTreeMap::new(),
            working_dir: None,
            user: None,
            mounts: Vec::new(),
            publish_ports: Vec::new(),
            host_config: ContainerHostConfig::default(),
        };

        let command = docker_create_command(&spec).unwrap();

        assert_eq!(arg_after(&command, "--entrypoint"), Some("/bin/sh"));
        assert_eq!(
            command.args_vec(),
            [
                "create",
                "--name",
                "decune-test",
                "--entrypoint",
                "/bin/sh",
                "alpine:3.20",
                "-c",
                "echo ok"
            ]
        );
    }

    #[test]
    fn docker_exec_command_keeps_interactive_and_tty_independent() {
        let spec = crate::docker::exec::ExecCommandSpec {
            command: vec!["/bin/sh".to_owned()],
            user: Some("vscode".to_owned()),
            working_dir: Some("/workspace".to_owned()),
            env: BTreeMap::from([("TERM".to_owned(), "xterm".to_owned())]),
            redactions: Vec::new(),
            tty: true,
        };

        let non_tty_attached =
            docker_exec_command("container", &spec, DockerExecMode::attached(false)).unwrap();
        assert!(
            non_tty_attached
                .args_vec()
                .contains(&"--interactive".to_owned())
        );
        assert!(!non_tty_attached.args_vec().contains(&"--tty".to_owned()));

        let tty_attached =
            docker_exec_command("container", &spec, DockerExecMode::attached(true)).unwrap();
        assert!(
            tty_attached
                .args_vec()
                .contains(&"--interactive".to_owned())
        );
        assert!(tty_attached.args_vec().contains(&"--tty".to_owned()));

        let captured = docker_exec_command("container", &spec, DockerExecMode::capture()).unwrap();
        assert!(!captured.args_vec().contains(&"--interactive".to_owned()));
        assert!(!captured.args_vec().contains(&"--tty".to_owned()));
    }

    #[test]
    fn docker_exec_command_keeps_container_env_out_of_argv_and_host_env() {
        let spec = crate::docker::exec::ExecCommandSpec {
            command: vec!["/run/decune/decune-forward-agent".to_owned()],
            user: Some("0".to_owned()),
            working_dir: None,
            env: BTreeMap::from([
                (
                    "DECUNE_FORWARD_AGENT_ALLOWED_PORTS".to_owned(),
                    "4321".to_owned(),
                ),
                (
                    "DECUNE_FORWARD_AGENT_SECRET".to_owned(),
                    "test-secret".to_owned(),
                ),
                ("PATH".to_owned(), "/container/bin".to_owned()),
            ]),
            redactions: vec!["test-secret".to_owned()],
            tty: false,
        };

        let command = docker_exec_command("container", &spec, DockerExecMode::detached()).unwrap();

        assert!(
            !command
                .args_vec()
                .iter()
                .any(|arg| arg.contains("test-secret"))
        );
        assert!(!command.sanitized_display().contains("test-secret"));
        assert!(command.envs().is_empty());
        assert!(arg_after(&command, "--env-file").is_some());
        assert!(!command.args_vec().iter().any(|arg| arg == "--env"));
        assert_eq!(command.redact_output("test-secret"), "[REDACTED]");
    }

    #[test]
    fn docker_env_file_rejects_invalid_records_before_running_without_echoing_values() {
        let runner = FakeRuntimeCommand::default();
        let client = DockerCli::new(Arc::new(runner.clone()));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        for (key, value) in [
            ("", "secret"),
            ("#COMMENT", "secret"),
            (" LEADING", "secret"),
            ("IN\tKEY", "secret"),
            ("BAD=KEY", "secret"),
            ("BAD\nKEY", "secret"),
            ("BAD\0KEY", "secret"),
            ("TOKEN", "secret\nEXTRA=injected"),
            ("TOKEN", "secret\0"),
        ] {
            let spec = ExecCommandSpec {
                command: vec!["true".to_owned()],
                user: None,
                working_dir: None,
                env: BTreeMap::from([(key.to_owned(), value.to_owned())]),
                redactions: Vec::new(),
                tty: false,
            };
            let error = runtime
                .block_on(client.exec_attached_status("container", &spec))
                .unwrap_err();
            let message = format!("{error:#}");
            assert!(message.contains("--env-file"));
            assert!(!message.contains("secret"));
            assert!(!message.contains("injected"));
        }
        assert_eq!(runner.commands(), []);
    }

    #[test]
    fn exec_detached_returns_success_without_inspecting_container() {
        let runner = FakeRuntimeCommand::new(vec![Ok(output(b""))]);
        let client = DockerCli::new(Arc::new(runner.clone()));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let spec = ExecCommandSpec {
            command: vec!["/run/decune/decune-forward-agent".to_owned()],
            user: Some("0".to_owned()),
            working_dir: None,
            env: BTreeMap::new(),
            redactions: Vec::new(),
            tty: false,
        };

        let result: anyhow::Result<()> = runtime.block_on(client.exec_detached("container", &spec));

        result.unwrap();
        let commands = runner.commands();
        assert_eq!(commands.len(), 1);
        assert_eq!(
            commands[0].args_vec(),
            [
                "exec",
                "--detach",
                "--user",
                "0",
                "container",
                "/run/decune/decune-forward-agent"
            ]
        );
    }

    #[test]
    fn docker_publish_format_handles_host_and_host_ip_combinations() {
        assert_eq!(
            DockerPublishPort {
                container: 8080,
                host: None,
                host_ip: None,
                protocol: PortProtocol::Tcp,
            }
            .to_cli_publish(),
            "8080/tcp"
        );
        assert_eq!(
            DockerPublishPort {
                container: 8080,
                host: Some(18080),
                host_ip: None,
                protocol: PortProtocol::Tcp,
            }
            .to_cli_publish(),
            "18080:8080/tcp"
        );
        assert_eq!(
            DockerPublishPort {
                container: 8080,
                host: None,
                host_ip: Some("127.0.0.1".to_owned()),
                protocol: PortProtocol::Tcp,
            }
            .to_cli_publish(),
            "127.0.0.1::8080/tcp"
        );
        assert_eq!(
            DockerPublishPort {
                container: 8080,
                host: Some(18080),
                host_ip: Some("::1".to_owned()),
                protocol: PortProtocol::Udp,
            }
            .to_cli_publish(),
            "[::1]:18080:8080/udp"
        );
        assert_eq!(
            DockerPublishPort {
                container: 3000,
                host: Some(8080),
                host_ip: Some("::1".to_owned()),
                protocol: PortProtocol::Tcp,
            }
            .to_cli_publish(),
            "[::1]:8080:3000/tcp"
        );
    }

    #[test]
    fn docker_create_command_does_not_emit_unsupported_bind_create_field() {
        let spec = ContainerCreateSpec {
            image: "alpine:3.20".to_owned(),
            name: "decune-test".to_owned(),
            entrypoint: None,
            command: None,
            labels: BTreeMap::new(),
            env: BTreeMap::new(),
            working_dir: None,
            user: None,
            mounts: vec![DockerMountSpec {
                source: Some("/host/generated/cache".to_owned()),
                target: "/cache".to_owned(),
                mount_type: MountType::Bind,
                read_only: false,
                consistency: None,
                bind_options: Some(MountBindOptions {
                    create_mountpoint: Some(true),
                    ..MountBindOptions::default()
                }),
                volume_options: None,
            }],
            publish_ports: Vec::new(),
            host_config: ContainerHostConfig::default(),
        };

        let command = docker_create_command(&spec).unwrap();

        let mount = command
            .args_vec()
            .windows(2)
            .find_map(|args| (args[0] == "--mount").then_some(args[1].as_str()))
            .expect("expected --mount argument");
        assert!(!mount.contains("bind-create"));
    }

    #[test]
    fn docker_mount_cli_format_quotes_csv_fields() {
        let mount = DockerMountSpec {
            source: Some(r#"/host/work,one/"quoted""#.to_owned()),
            target: "/workspaces/project".to_owned(),
            mount_type: MountType::Bind,
            read_only: true,
            consistency: Some("cached".to_owned()),
            bind_options: None,
            volume_options: None,
        };

        assert_eq!(
            mount.to_cli_mount(),
            r#"type=bind,target=/workspaces/project,"source=/host/work,one/""quoted""",readonly,consistency=cached"#
        );
    }

    #[test]
    fn docker_mount_cli_format_quotes_volume_option_fields() {
        let mount = DockerMountSpec {
            source: Some("project-cache".to_owned()),
            target: "/cache".to_owned(),
            mount_type: MountType::Volume,
            read_only: false,
            consistency: None,
            bind_options: None,
            volume_options: Some(MountVolumeOptions {
                subpath: Some("deps,with,commas".to_owned()),
                ..MountVolumeOptions::default()
            }),
        };

        assert_eq!(
            mount.to_cli_mount(),
            r#"type=volume,target=/cache,source=project-cache,"volume-subpath=deps,with,commas""#
        );
    }

    fn arg_after<'a>(
        command: &'a crate::runtime::command::RuntimeCommand,
        flag: &str,
    ) -> Option<&'a str> {
        command
            .args_vec()
            .windows(2)
            .find_map(|args| (args[0] == flag).then_some(args[1].as_str()))
    }

    #[test]
    fn list_workspace_containers_preserves_inspected_mounts_for_reuse() {
        let runner = FakeRuntimeCommand::new(vec![
            Ok(output(
                br#"[{
                    "Id": "container-id",
                    "Name": "/decune-project",
                    "Image": "sha256:image",
                    "Config": {
                        "Labels": {
                            "decune.config_hash": "hash123"
                        }
                    },
                    "State": {
                        "Running": true,
                        "ExitCode": 0,
                        "Pid": 1234
                    },
                    "Mounts": [{
                        "Type": "bind",
                        "Source": "/tmp/ssh-agent.sock",
                        "Destination": "/run/decune/ssh-agent.sock",
                        "RW": true
                    }]
                }]"#,
            )),
            Ok(output(b"container-id\n")),
        ]);
        let client = DockerCli::new(Arc::new(runner.clone()));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let containers = runtime
            .block_on(client.list_workspace_containers("workspace123"))
            .unwrap();

        assert_eq!(containers.len(), 1);
        let container = &containers[0];
        assert_eq!(container.id, "container-id");
        assert_eq!(container.name, "decune-project");
        assert_eq!(container.config_hash.as_deref(), Some("hash123"));
        assert!(container.running);
        assert_eq!(container.mounts.as_ref().unwrap().len(), 1);
        let mount = &container.mounts.as_ref().unwrap()[0];
        assert_eq!(mount.source.as_deref(), Some("/tmp/ssh-agent.sock"));
        assert_eq!(mount.target, "/run/decune/ssh-agent.sock");
        assert_eq!(mount.mount_type, MountType::Bind);
        assert!(!mount.read_only);

        let commands = runner.commands();
        assert_eq!(commands[0].args_vec()[0], "ps");
        assert_eq!(
            commands[1].args_vec(),
            ["container", "inspect", "container-id"]
        );
    }

    #[test]
    fn list_compose_service_containers_by_project_uses_compose_labels_only() {
        let runner = FakeRuntimeCommand::new(vec![
            Ok(output(
                br#"[{
                    "Id": "db-id",
                    "Name": "/project-db-1",
                    "Image": "sha256:image",
                    "Config": {
                        "Labels": {
                            "com.docker.compose.project": "project",
                            "com.docker.compose.service": "db"
                        }
                    },
                    "State": {
                        "Running": true,
                        "ExitCode": 0,
                        "Pid": 1234
                    },
                    "Mounts": []
                }]"#,
            )),
            Ok(output(b"db-id\n")),
        ]);
        let client = DockerCli::new(Arc::new(runner.clone()));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let containers = runtime
            .block_on(client.list_compose_service_containers_by_project("project", "db"))
            .unwrap();

        assert_eq!(containers.len(), 1);
        assert_eq!(containers[0].id, "db-id");
        let commands = runner.commands();
        let ps_args = commands[0].args_vec();
        assert!(ps_args.contains(&"label=com.docker.compose.project=project".to_owned()));
        assert!(ps_args.contains(&"label=com.docker.compose.service=db".to_owned()));
        assert!(
            !ps_args
                .iter()
                .any(|arg| arg.contains("decune.managed") || arg.contains("decune.workspace_id"))
        );
    }

    #[test]
    fn list_compose_project_container_inspects_by_project_uses_compose_project_label_only() {
        let runner = FakeRuntimeCommand::new(vec![
            Ok(output(
                br#"[{
                    "Id": "app-id",
                    "Name": "/project-app-1",
                    "Config": {
                        "Labels": {
                            "com.docker.compose.project": "project",
                            "com.docker.compose.service": "app"
                        }
                    },
                    "State": { "Running": true }
                }]"#,
            )),
            Ok(output(b"app-id\n")),
        ]);
        let client = DockerCli::new(Arc::new(runner.clone()));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let containers = runtime
            .block_on(client.list_compose_project_container_inspects_by_project("project"))
            .unwrap();

        assert_eq!(containers.len(), 1);
        assert_eq!(containers[0].id.as_deref(), Some("app-id"));
        let commands = runner.commands();
        let ps_args = commands[0].args_vec();
        assert!(ps_args.contains(&"label=com.docker.compose.project=project".to_owned()));
        assert!(
            !ps_args
                .iter()
                .any(|arg| arg.contains("decune.managed") || arg.contains("decune.workspace_id"))
        );
    }

    fn output(stdout: &[u8]) -> RuntimeOutput {
        runtime_output(stdout, b"", 0)
    }

    fn runtime_output(stdout: &[u8], stderr: &[u8], exit_code: i32) -> RuntimeOutput {
        RuntimeOutput {
            stdout: stdout.to_vec(),
            stderr: stderr.to_vec(),
            exit_code,
        }
    }
}
