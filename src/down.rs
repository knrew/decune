use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};

use crate::{
    config::ConfigLayer,
    docker::{
        client::DockerClient,
        container::{ContainerInspect, remove_container, stop_container},
        image::{remove_image, workspace_image_tags},
        resource::{
            DockerResources, compose_project_name_from_labels, managed_workspace_id_from_container,
            managed_workspace_id_from_labels, workspace_path_from_labels,
        },
        volume::{VolumeRemoval, workspace_volumes},
    },
    host::{
        credentials::{
            clear_idle_github_cli_session, ensure_no_active_github_session, lock_workspace,
            remove_github_cli_token_file,
        },
        daemon::{cleanup_host_daemon_socket, ensure_host_daemon_idle},
        forward::{forward_status_dir, remove_forward_status_dir},
    },
    runtime::compose_cli::{
        ComposeDownOptions, ComposeLifecyclePlan, ComposeStopOptions, DockerComposeCli,
    },
    state::{
        WorkspaceState, load_retained_volumes, load_state_file, remove_state_runtime_dirs,
        write_retained_volumes,
    },
    ui,
    up::{ForwardingResolution, build_preliminary_up_plan_with_forwarding_resolution},
    workspace::{
        Workspace, WorkspaceId, decune_state_root, is_valid_workspace_id,
        runtime_dir_for_workspace_id, safe_workspace_slug_for_name, state_dir_for_workspace_id,
    },
};

const DEFAULT_STOP_TIMEOUT_SECONDS: i32 = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceTarget {
    Path(PathBuf),
    Id(WorkspaceId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownOptions {
    pub(crate) target: WorkspaceTarget,
    pub(crate) timeout_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveOptions {
    pub(crate) target: RemoveTarget,
    pub(crate) images: bool,
    pub(crate) no_confirm: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveTarget {
    Workspace(WorkspaceTarget),
    AllWorkspaces,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ManagedContainer {
    id: String,
    name: String,
    volumes: Vec<String>,
}

impl ManagedContainer {
    fn from_inspect(container: &ContainerInspect) -> Option<Self> {
        Some(Self {
            id: container.id.clone()?,
            name: container_name(container)?,
            volumes: mounted_volumes(container).map(str::to_owned).collect(),
        })
    }
}

fn mounted_volumes(container: &ContainerInspect) -> impl Iterator<Item = &str> {
    container
        .mounts
        .iter()
        .flatten()
        .filter(|mount| mount.typ.as_deref() == Some("volume"))
        .filter_map(|mount| mount.name.as_deref())
        .filter(|name| !name.is_empty())
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct WorkspaceRemovalPlan {
    workspace_id: String,
    workspace_path: Option<String>,
    state_dir: PathBuf,
    runtime_dir: PathBuf,
    containers: Vec<ManagedContainer>,
    compose_projects: Vec<String>,
    volumes: Vec<String>,
    images: Vec<String>,
    has_state: bool,
    has_runtime: bool,
    has_forward_status: bool,
}

pub async fn run_down(options: DownOptions) -> Result<()> {
    let timeout_seconds = stop_timeout_seconds(options.timeout_seconds)?;
    let client = DockerClient::connect_from_env();
    let (stopped_compose_project, containers, _auth, _workspace_lock) = match options.target {
        WorkspaceTarget::Path(path) => {
            let workspace = Workspace::resolve(&path)?;
            let workspace_lock = lock_workspace(workspace.root()).await?;
            let auth = cleanup_runtime_access(&client, workspace.paths().runtime_dir()).await?;
            let stopped =
                stop_workspace_compose_projects(&workspace, &client, timeout_seconds).await?;
            (
                stopped,
                list_managed_containers(&client, workspace.id()).await?,
                auth,
                Some(workspace_lock),
            )
        }
        WorkspaceTarget::Id(id) => {
            let plan = discover_workspace_plan(&client, &id, LifecycleCommand::Down).await?;
            let workspace_lock = lock_lifecycle_workspace(plan.workspace_path.as_deref()).await?;
            let auth = cleanup_runtime_access(&client, &plan.runtime_dir).await?;
            let stopped = stop_compose_project_containers(
                &client,
                &plan.compose_projects,
                Some(timeout_seconds),
            )
            .await?;
            (stopped, plan.containers, auth, workspace_lock)
        }
    };

    if containers.is_empty() && !stopped_compose_project {
        ui::done("No dev container found for this workspace");
        return Ok(());
    }

    for container in containers {
        stop_container(&client, &container.id, timeout_seconds).await?;
        ui::done(&format!("Stopped dev container: {}", container.name));
    }

    Ok(())
}

async fn lock_lifecycle_workspace(path: Option<&str>) -> Result<Option<fs::File>> {
    let Some(path) = path.map(Path::new).filter(|path| path.is_dir()) else {
        return Ok(None);
    };
    lock_workspace(path).await.map(Some)
}

async fn cleanup_runtime_access(
    client: &DockerClient,
    runtime_dir: &Path,
) -> Result<Option<fs::File>> {
    let lease = ensure_no_active_github_session(runtime_dir)?;
    if let Some(lease) = &lease {
        clear_idle_github_cli_session(client, runtime_dir, lease).await?;
    }
    crate::host::credentials::remove_runtime_tokens(runtime_dir)?;
    if lease.is_some() {
        crate::host::credentials::cleanup_github_cli_token_file(runtime_dir)?;
    } else {
        remove_github_cli_token_file(runtime_dir)?;
    }
    cleanup_host_daemon_socket(runtime_dir).await;
    Ok(lease)
}

async fn stop_workspace_compose_projects(
    workspace: &Workspace,
    client: &DockerClient,
    timeout_seconds: i32,
) -> Result<bool> {
    let mut compose_project_names = compose_fallback_project_names(workspace, client).await?;
    let mut stopped_compose_project = false;
    match compose_lifecycle_plan(workspace, LifecycleCommand::Down, client).await {
        Ok(Some(plan)) => {
            push_unique(
                &mut compose_project_names,
                plan.project.project_name.clone(),
            );
            DockerComposeCli::default()
                .stop(
                    &plan.project,
                    ComposeStopOptions {
                        timeout_seconds: Some(timeout_seconds),
                    },
                    &plan.services,
                )
                .await?;
            ui::done(&format!(
                "Stopped Docker Compose project: {}",
                plan.project.project_name
            ));
            stopped_compose_project = true;
        }
        Ok(None) => {}
        Err(error) => {
            ui::warn(&format!(
                "Falling back to Docker labels because Docker Compose lifecycle planning failed: {error:#}"
            ));
        }
    }

    stopped_compose_project |=
        stop_compose_project_containers(client, &compose_project_names, Some(timeout_seconds))
            .await?;
    Ok(stopped_compose_project)
}

pub async fn run_remove(options: RemoveOptions) -> Result<()> {
    match options.target {
        RemoveTarget::Workspace(WorkspaceTarget::Path(workspace)) => {
            run_remove_workspace(workspace, options.images, options.no_confirm).await
        }
        RemoveTarget::Workspace(WorkspaceTarget::Id(id)) => {
            run_remove_by_labels(Some(id), options.images, options.no_confirm).await
        }
        RemoveTarget::AllWorkspaces => {
            run_remove_by_labels(None, options.images, options.no_confirm).await
        }
    }
}

struct PathRemovalPlan {
    projects: Vec<String>,
    lifecycle: Option<ComposeLifecyclePlan>,
    volumes: ComposeVolumes,
    managed: Vec<String>,
    containers: Vec<ContainerInspect>,
}

async fn plan_path_removal(
    client: &DockerClient,
    compose: &DockerComposeCli,
    workspace: &Workspace,
    images: bool,
) -> Result<PathRemovalPlan> {
    let mut projects = compose_fallback_project_names(workspace, client).await?;
    let mut volumes = ComposeVolumes::default();
    let plan = compose_lifecycle_plan(workspace, LifecycleCommand::Remove { images }, client)
        .await
        .unwrap_or_else(|error| {
            ui::warn(&format!(
                "Falling back to Docker labels because Docker Compose lifecycle planning failed: {error:#}"
            ));
            volumes.config_failed = !projects.is_empty();
            None
        });
    let managed = workspace_volumes(client, workspace.id()).await?;
    if let Some(plan) = &plan {
        push_unique(&mut projects, plan.project.project_name.clone());
        volumes.record_config(compose, plan).await?;
    }
    let containers = volumes.collect_projects(client, &projects).await?;
    Ok(PathRemovalPlan {
        projects,
        lifecycle: plan,
        volumes,
        managed,
        containers,
    })
}

async fn run_remove_workspace(workspace: PathBuf, images: bool, no_confirm: bool) -> Result<()> {
    check_remove_terminal(no_confirm, io::stdin().is_terminal())?;
    let workspace = Workspace::resolve(&workspace)?;
    let client = DockerClient::connect_from_env();
    let compose = DockerComposeCli::default();
    let _workspace_lock = lock_workspace(workspace.root()).await?;
    let runtime_dir = workspace.paths().runtime_dir();
    ensure_host_daemon_idle(runtime_dir).await?;
    let removal = plan_path_removal(&client, &compose, &workspace, images);
    let (
        _auth,
        PathRemovalPlan {
            projects,
            lifecycle: plan,
            mut volumes,
            mut managed,
            mut containers,
        },
    ) = if no_confirm {
        (
            cleanup_runtime_access(&client, runtime_dir).await?,
            removal.await?,
        )
    } else {
        let mut plan = removal.await?;
        plan.volumes
            .confirm_path_removal(
                &client,
                &compose,
                plan.lifecycle.as_ref(),
                workspace.id(),
                &plan.managed,
            )
            .await?;
        (cleanup_runtime_access(&client, runtime_dir).await?, plan)
    };
    volumes
        .protect_single_workspace(&client, workspace.id(), &managed)
        .await?;

    let mut results = VolumeResults::default();
    let mut fallback_projects = projects.clone();
    let mut remove_generated_images = images;
    if let Some(plan) = plan {
        remove_generated_images |= plan.cleanup.workspace.remove_generated_images;
        results.record_mounts(containers.iter().flat_map(mounted_volumes));
        let remove_volumes = plan.cleanup.compose.remove_volumes && !volumes.config_failed;
        remove_compose_project(&compose, plan, remove_volumes, &mut fallback_projects).await;
        // Even a failed down can have removed some containers and volumes.
        containers = volumes
            .collect_projects(&client, &fallback_projects)
            .await?;
        let remaining = workspace_volumes(&client, workspace.id()).await?;
        volumes
            .protect_single_workspace(&client, workspace.id(), &remaining)
            .await?;
        managed.retain(|name| {
            let still_managed = remaining.contains(name);
            if !still_managed && !volumes.protected.contains_key(name) {
                results
                    .by_name
                    .insert(name.clone(), VolumeStatus::CheckOwnership);
            }
            still_managed
        });
    }

    remove_compose_containers(&client, &containers, &mut results).await?;
    let standalone = list_managed_containers(&client, workspace.id()).await?;
    remove_managed_containers(&client, &standalone, &mut results).await?;
    let retry_projects = volumes
        .collect_survivors(&client, &projects, &mut results)
        .await?;
    remove_compose_networks(&client, &fallback_projects).await?;
    results
        .remove_managed(&client, workspace.id(), volumes.removable(&managed))
        .await?;

    finish_path_removal(
        &client,
        &workspace,
        remove_generated_images,
        !retry_projects.is_empty(),
    )
    .await?;
    results.report(&client, Some(workspace.id())).await?;
    ui::done("Removed dev container resources");
    Ok(())
}

async fn finish_path_removal(
    client: &DockerClient,
    workspace: &Workspace,
    remove_generated_images: bool,
    keep_state: bool,
) -> Result<()> {
    if remove_generated_images {
        let image_repository = DockerResources::image_repository_for_workspace(workspace);
        for image in workspace_image_tags(client, &image_repository).await? {
            remove_image(client, &image, true).await?;
            ui::done(&format!("Removed Docker image: {image}"));
        }
    }

    let paths = workspace.paths();
    remove_state_runtime_dirs(
        (!keep_state).then_some(paths.state_dir()),
        paths.runtime_dir(),
    )?;
    remove_forward_status_dir(forward_status_dir(paths.runtime_dir()))
}

async fn remove_compose_project(
    compose: &DockerComposeCli,
    plan: ComposeLifecyclePlan,
    remove_volumes: bool,
    fallback_projects: &mut Vec<String>,
) {
    let options = ComposeDownOptions {
        volumes: remove_volumes,
        remove_orphans: true,
    };
    match compose.down(&plan.project, options).await {
        Ok(()) => {
            ui::done(&format!(
                "Removed Docker Compose project: {}",
                plan.project.project_name
            ));
            retain_compose_label_cleanup_projects(fallback_projects, &[plan.project.project_name]);
        }
        Err(error) => ui::warn(&format!(
            "Falling back to Docker labels because Docker Compose project removal failed: {error:#}"
        )),
    }
}

async fn discover_workspace_plan(
    client: &DockerClient,
    id: &WorkspaceId,
    command: LifecycleCommand,
) -> Result<WorkspaceRemovalPlan> {
    let workspace_id = id.as_str();
    let mut plan = empty_removal_plan(workspace_id);
    plan.state_dir = state_dir_for_workspace_id(workspace_id)?;
    plan.runtime_dir = runtime_dir_for_workspace_id(workspace_id);
    let include_images = matches!(command, LifecycleCommand::Remove { images: true });
    if let Some(state) = load_removal_state(&plan.state_dir, workspace_id) {
        plan.add_state(state, include_images);
    }

    let containers = client
        .cli()
        .list_workspace_container_inspects(workspace_id)
        .await
        .with_context(|| {
            format!("Failed to list Docker containers for workspace: {workspace_id}")
        })?;
    for container in containers {
        if let Some((id, labels)) = managed_workspace_id_from_container(&container)
            && id == workspace_id
        {
            plan.add_container(&container, labels);
        }
    }

    if matches!(command, LifecycleCommand::Remove { .. }) || !plan.has_workspace_evidence() {
        plan.volumes = workspace_volumes(client, workspace_id).await?;
    }
    if !plan.has_workspace_evidence() {
        bail!("No decune-managed workspace environment found for workspace id {workspace_id}");
    }
    if include_images {
        append_workspace_images(client, &mut plan).await?;
    }
    Ok(plan)
}

async fn discover_all_workspace_removal_plans(
    client: &DockerClient,
    include_images: bool,
) -> Result<Vec<WorkspaceRemovalPlan>> {
    let containers = client
        .cli()
        .list_all_managed_container_inspects()
        .await
        .context("Failed to list decune-managed Docker containers")?;
    let volumes = client
        .cli()
        .list_all_managed_volume_inspects()
        .await
        .context("Failed to list decune-managed Docker volumes")?;
    let states = load_all_workspace_states()?;
    let mut entries: BTreeMap<String, WorkspaceRemovalPlan> = BTreeMap::new();

    for state_entry in states {
        let plan = entries
            .entry(state_entry.workspace_id.clone())
            .or_insert_with(|| empty_removal_plan(&state_entry.workspace_id));
        plan.add_state(state_entry.state, include_images);
    }

    for container in containers {
        let Some((workspace_id, labels)) = managed_workspace_id_from_container(&container) else {
            continue;
        };
        let plan = entries
            .entry(workspace_id.clone())
            .or_insert_with(|| empty_removal_plan(&workspace_id));
        plan.add_container(&container, labels);
    }

    for volume in volumes {
        if volume.is_anonymous() {
            continue;
        }
        let Some(labels) = volume.labels.as_ref() else {
            continue;
        };
        let Some(workspace_id) = managed_workspace_id_from_labels(labels) else {
            continue;
        };
        let Some(name) = volume.name.clone().filter(|name| !name.trim().is_empty()) else {
            continue;
        };
        let plan = entries
            .entry(workspace_id.clone())
            .or_insert_with(|| empty_removal_plan(&workspace_id));
        push_unique(&mut plan.volumes, name);
    }

    for plan in entries.values_mut() {
        plan.state_dir = state_dir_for_workspace_id(&plan.workspace_id)?;
        plan.runtime_dir = runtime_dir_for_workspace_id(&plan.workspace_id);
        plan.has_state |= plan.state_dir.exists();
        plan.has_runtime = plan.runtime_dir.exists();
        plan.has_forward_status = forward_status_dir(&plan.runtime_dir).exists();
        if include_images {
            append_workspace_images(client, plan).await?;
        }
        plan.containers.sort_by(|a, b| a.name.cmp(&b.name));
        plan.containers.dedup_by(|a, b| a.id == b.id);
        plan.volumes.sort();
        plan.volumes.dedup();
        plan.compose_projects.sort();
        plan.compose_projects.dedup();
        plan.images.sort();
        plan.images.dedup();
    }

    Ok(entries
        .into_values()
        .filter(WorkspaceRemovalPlan::has_targets)
        .collect())
}

async fn run_remove_by_labels(
    id: Option<WorkspaceId>,
    images: bool,
    no_confirm: bool,
) -> Result<()> {
    let client = DockerClient::connect_from_env();
    let plans = if let Some(id) = &id {
        vec![discover_workspace_plan(&client, id, LifecycleCommand::Remove { images }).await?]
    } else {
        discover_all_workspace_removal_plans(&client, images).await?
    };
    if plans.is_empty() {
        ui::done("No decune-managed workspace environments found");
        return Ok(());
    }

    check_remove_terminal(no_confirm, io::stdin().is_terminal())?;
    let mut projects = Vec::new();
    for plan in &plans {
        for project in &plan.compose_projects {
            push_unique(&mut projects, project.clone());
        }
    }
    let mut volumes = ComposeVolumes::default();
    let containers = volumes.collect_projects(&client, &projects).await?;
    for plan in &plans {
        volumes.include_retained(&plan.workspace_id, &plan.volumes)?;
    }
    confirm_workspace_plans(&plans, &volumes, id.as_ref(), images, no_confirm)?;

    for plan in &plans {
        if id.is_none() {
            volumes.protect_managed(&plan.workspace_id, &plan.volumes)?;
        } else {
            volumes
                .protect_single_workspace(&client, &plan.workspace_id, &plan.volumes)
                .await?;
        }
    }
    let mut workspace_locks = Vec::new();
    let mut auth_guards = Vec::new();
    for plan in &plans {
        workspace_locks.push(lock_lifecycle_workspace(plan.workspace_path.as_deref()).await?);
        ensure_host_daemon_idle(&plan.runtime_dir).await?;
        auth_guards.push(cleanup_runtime_access(&client, &plan.runtime_dir).await?);
    }
    let mut results = VolumeResults::default();
    remove_compose_containers(&client, &containers, &mut results).await?;
    for plan in &plans {
        remove_managed_containers(&client, &plan.containers, &mut results).await?;
    }
    let retry_projects = volumes
        .collect_survivors(&client, &projects, &mut results)
        .await?;
    remove_compose_networks(&client, &projects).await?;
    for plan in plans {
        let keep_state = plan
            .compose_projects
            .iter()
            .any(|name| retry_projects.contains(name.as_str()));
        results
            .remove_managed(
                &client,
                &plan.workspace_id,
                volumes.removable(&plan.volumes),
            )
            .await?;
        remove_workspace_plan(&client, plan, keep_state).await?;
    }
    results
        .report(&client, id.as_ref().map(WorkspaceId::as_str))
        .await?;
    if id.is_none() {
        ui::done("Removed all decune-managed workspace environments");
    }
    Ok(())
}

async fn remove_managed_containers(
    client: &DockerClient,
    containers: &[ManagedContainer],
    results: &mut VolumeResults,
) -> Result<()> {
    for container in containers {
        stop_container(client, &container.id, DEFAULT_STOP_TIMEOUT_SECONDS).await?;
        remove_container(client, &container.id, true, true).await?;
        results.record_mounts(container.volumes.iter().map(String::as_str));
        ui::done(&format!("Removed dev container: {}", container.name));
    }
    Ok(())
}

async fn remove_workspace_plan(
    client: &DockerClient,
    plan: WorkspaceRemovalPlan,
    keep_state: bool,
) -> Result<()> {
    for image in plan.images {
        remove_image(client, &image, true).await?;
        ui::done(&format!("Removed Docker image: {image}"));
    }

    let status_dir = forward_status_dir(&plan.runtime_dir);
    remove_state_runtime_dirs((!keep_state).then_some(&plan.state_dir), &plan.runtime_dir)?;
    remove_forward_status_dir(status_dir)?;
    ui::done(&format!(
        "Removed dev container resources for workspace id: {}",
        plan.workspace_id
    ));
    Ok(())
}

const fn remove_requires_confirmation(no_confirm: bool, stdin_is_terminal: bool) -> bool {
    !no_confirm && stdin_is_terminal
}

const fn remove_rejects_non_interactive(no_confirm: bool, stdin_is_terminal: bool) -> bool {
    !no_confirm && !stdin_is_terminal
}

fn check_remove_terminal(no_confirm: bool, stdin_is_terminal: bool) -> Result<()> {
    if remove_rejects_non_interactive(no_confirm, stdin_is_terminal) {
        bail!(
            "Cannot confirm remove in a non-interactive terminal; rerun with --no-confirm to remove resources"
        );
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
struct RemoveConfirmation {
    no_confirm: bool,
    stdin_is_terminal: bool,
    has_targets: bool,
}

fn ensure_remove_confirmed(
    confirmation: RemoveConfirmation,
    confirm: impl FnOnce() -> Result<bool>,
) -> Result<()> {
    if !confirmation.has_targets {
        return Ok(());
    }
    check_remove_terminal(confirmation.no_confirm, confirmation.stdin_is_terminal)?;
    if remove_requires_confirmation(confirmation.no_confirm, confirmation.stdin_is_terminal)
        && !confirm()?
    {
        bail!("Remove cancelled");
    }

    Ok(())
}

fn confirm_remove(no_confirm: bool, target: &str, has_volume_candidates: bool) -> Result<()> {
    ensure_remove_confirmed(
        RemoveConfirmation {
            no_confirm,
            stdin_is_terminal: io::stdin().is_terminal(),
            has_targets: true,
        },
        || prompt_remove(target, has_volume_candidates),
    )
}

fn prompt_remove(target: &str, has_volume_candidates: bool) -> Result<bool> {
    if has_volume_candidates {
        ui::warn(
            "Removing a named volume deletes all its data, including any data written by other workspaces.",
        );
    }
    let mut stderr = io::stderr();
    write!(stderr, "Remove {target}? [y/N] ")
        .context("Failed to write remove confirmation prompt")?;
    stderr
        .flush()
        .context("Failed to flush remove confirmation prompt")?;

    let mut input = String::new();
    io::stdin()
        .read_line(&mut input)
        .context("Failed to read remove confirmation response")?;

    Ok(remove_confirmation_response_is_yes(&input))
}

fn remove_confirmation_response_is_yes(input: &str) -> bool {
    matches!(input.trim(), "y" | "Y" | "yes" | "YES" | "Yes")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StateRemovalEntry {
    workspace_id: String,
    state: WorkspaceState,
}

impl WorkspaceRemovalPlan {
    fn add_state(&mut self, state: WorkspaceState, include_images: bool) {
        if include_images {
            push_state_image_if_decune_generated(self, &state);
        }
        self.has_state = true;
        self.workspace_path.get_or_insert(state.workspace);
        if let Some(project_name) = state
            .compose_project_name
            .filter(|project_name| !project_name.trim().is_empty())
        {
            push_unique(&mut self.compose_projects, project_name);
        }
    }

    fn add_container(&mut self, container: &ContainerInspect, labels: &BTreeMap<String, String>) {
        if let Some(workspace_path) = workspace_path_from_labels(labels) {
            self.workspace_path.get_or_insert(workspace_path);
        }
        if let Some(project_name) = compose_project_name_from_labels(labels) {
            push_unique(&mut self.compose_projects, project_name);
        } else if let Some(container) = ManagedContainer::from_inspect(container) {
            self.containers.push(container);
        }
    }

    const fn has_workspace_evidence(&self) -> bool {
        self.has_state
            || !self.containers.is_empty()
            || !self.compose_projects.is_empty()
            || !self.volumes.is_empty()
    }

    const fn has_targets(&self) -> bool {
        self.has_workspace_evidence()
            || self.has_runtime
            || self.has_forward_status
            || !self.images.is_empty()
    }
}

fn empty_removal_plan(workspace_id: &str) -> WorkspaceRemovalPlan {
    WorkspaceRemovalPlan {
        workspace_id: workspace_id.to_owned(),
        ..WorkspaceRemovalPlan::default()
    }
}

fn load_all_workspace_states() -> Result<Vec<StateRemovalEntry>> {
    let root = decune_state_root()?;
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Failed to read decune state root: {}", root.display()));
        }
    };
    let mut states = Vec::new();

    for entry in entries {
        let entry = entry.with_context(|| {
            format!("Failed to read decune state root entry: {}", root.display())
        })?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(workspace_id) = path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
        else {
            continue;
        };
        if !is_valid_workspace_id(&workspace_id) {
            if path.join("state.toml").is_file() {
                ui::warn(&format!(
                    "Ignoring decune state directory with invalid workspace id: {workspace_id}"
                ));
            }
            continue;
        }
        if let Some(state) = load_removal_state(&path, &workspace_id) {
            states.push(StateRemovalEntry {
                workspace_id,
                state,
            });
        }
    }

    Ok(states)
}

fn load_removal_state(path: &Path, workspace_id: &str) -> Option<WorkspaceState> {
    match load_state_file(path) {
        Ok(state) => state,
        Err(error) => {
            ui::warn(&format!(
                "Ignoring invalid decune state file for workspace id {workspace_id}: {error:#}"
            ));
            None
        }
    }
}

fn container_name(container: &ContainerInspect) -> Option<String> {
    container
        .name
        .as_ref()
        .map(|name| name.trim_start_matches('/').to_owned())
        .filter(|name| !name.is_empty())
        .or_else(|| container.id.clone())
}

fn push_state_image_if_decune_generated(plan: &mut WorkspaceRemovalPlan, state: &WorkspaceState) {
    let Some(repository) =
        image_repository_for_workspace_path(&state.workspace, &plan.workspace_id)
    else {
        return;
    };
    if state.image.starts_with(&format!("{repository}:")) {
        push_unique(&mut plan.images, state.image.clone());
    }
}

async fn append_workspace_images(
    client: &DockerClient,
    plan: &mut WorkspaceRemovalPlan,
) -> Result<()> {
    let Some(workspace_path) = plan.workspace_path.as_deref() else {
        return Ok(());
    };
    let Some(repository) = image_repository_for_workspace_path(workspace_path, &plan.workspace_id)
    else {
        return Ok(());
    };
    for image in workspace_image_tags(client, &repository).await? {
        push_unique(&mut plan.images, image);
    }
    Ok(())
}

fn image_repository_for_workspace_path(workspace_path: &str, workspace_id: &str) -> Option<String> {
    let basename = Path::new(workspace_path)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())?;
    let safe_slug = safe_workspace_slug_for_name(basename);
    Some(DockerResources::image_repository_for_slug_and_id(
        &safe_slug,
        workspace_id,
    ))
}

fn print_volume_candidates(workspace_id: &str, names: &BTreeSet<&str>) {
    let names = if names.is_empty() {
        "none".to_owned()
    } else {
        names.iter().copied().collect::<Vec<_>>().join(", ")
    };
    ui::info(&format!(
        "Workspace {workspace_id} named volumes to remove: {names}"
    ));
}

fn confirm_workspace_plans(
    plans: &[WorkspaceRemovalPlan],
    volumes: &ComposeVolumes,
    id: Option<&WorkspaceId>,
    images: bool,
    no_confirm: bool,
) -> Result<()> {
    if id.is_none() {
        ui::notice(&format!(
            "Removing {} decune-managed workspace environment(s)",
            plans.len()
        ));
    }
    let mut has_volume_candidates = false;
    for plan in plans {
        let candidates = volumes.removable(&plan.volumes);
        if id.is_none() {
            let workspace = plan.workspace_path.as_deref().unwrap_or("<unknown>");
            let images = if images {
                format!(" images={}", plan.images.len())
            } else {
                String::new()
            };
            ui::info(&format!(
                "Workspace {} ({workspace}) containers={} compose_projects={} volumes={}{images}",
                plan.workspace_id,
                plan.containers.len(),
                plan.compose_projects.len(),
                candidates.len(),
            ));
        }
        if !no_confirm {
            has_volume_candidates |= !candidates.is_empty();
            print_volume_candidates(&plan.workspace_id, &candidates);
        }
    }
    let target = id.map_or_else(
        || "all decune-managed workspace environments".to_owned(),
        |id| format!("decune-managed resources for workspace id {}", id.as_str()),
    );
    confirm_remove(no_confirm, &target, has_volume_candidates)
}

fn stop_timeout_seconds(timeout_seconds: u64) -> Result<i32> {
    i32::try_from(timeout_seconds).context("Stop timeout is too large")
}

async fn list_managed_containers(
    client: &DockerClient,
    workspace_id: &str,
) -> Result<Vec<ManagedContainer>> {
    let containers = client
        .cli()
        .list_standalone_workspace_container_inspects(workspace_id)
        .await
        .with_context(|| {
            format!("Failed to list Docker containers for workspace: {workspace_id}")
        })?;

    containers
        .iter()
        .map(|container| {
            ManagedContainer::from_inspect(container)
                .context("Docker container inspect output was missing Id")
        })
        .collect()
}

async fn compose_fallback_project_names(
    workspace: &Workspace,
    client: &DockerClient,
) -> Result<Vec<String>> {
    let mut project_names = BTreeSet::new();
    if let Some(project_name) = load_state_file(workspace.paths().state_dir())
        .ok()
        .flatten()
        .and_then(|state| state.compose_project_name)
        .filter(|project_name| !project_name.trim().is_empty())
    {
        project_names.insert(project_name);
    }

    for project_name in client
        .cli()
        .list_workspace_compose_project_names(workspace.id())
        .await
        .with_context(|| {
            format!(
                "Failed to list Docker Compose projects for workspace: {}",
                workspace.id()
            )
        })?
    {
        project_names.insert(project_name);
    }

    Ok(project_names.into_iter().collect())
}

pub(crate) async fn stop_compose_project_containers(
    client: &DockerClient,
    project_names: &[String],
    timeout_seconds: Option<i32>,
) -> Result<bool> {
    let mut found = false;
    for project_name in project_names {
        let containers = client
            .cli()
            .list_containers_for_compose_project(project_name)
            .await
            .with_context(|| {
                format!("Failed to list Docker Compose containers for project: {project_name}")
            })?;
        found |= !containers.is_empty();
        for container in containers.into_iter().filter(|container| container.running) {
            client
                .cli()
                .stop_container(&container.id, timeout_seconds)
                .await?;
            ui::done(&format!(
                "Stopped Docker Compose container: {}",
                container.name
            ));
        }
    }
    Ok(found)
}

async fn remove_compose_containers(
    client: &DockerClient,
    containers: &[ContainerInspect],
    results: &mut VolumeResults,
) -> Result<()> {
    for container in containers {
        let id = container
            .id
            .as_deref()
            .context("Docker container inspect output was missing Id")?;
        if container.state.as_ref().and_then(|state| state.running) == Some(true) {
            stop_container(client, id, DEFAULT_STOP_TIMEOUT_SECONDS).await?;
        }
        remove_container(client, id, true, true).await?;
        results.record_mounts(mounted_volumes(container));
        let name = container
            .name
            .as_deref()
            .unwrap_or(id)
            .trim_start_matches('/');
        ui::done(&format!("Removed Docker Compose container: {name}"));
    }
    Ok(())
}

async fn remove_compose_networks(client: &DockerClient, project_names: &[String]) -> Result<()> {
    for project_name in project_names {
        for network in client
            .cli()
            .list_compose_project_networks(project_name)
            .await
            .with_context(|| {
                format!("Failed to list Docker Compose networks for project: {project_name}")
            })?
        {
            client
                .cli()
                .remove_network(&network)
                .await
                .with_context(|| format!("Failed to remove Docker network: {network}"))?;
            ui::done(&format!("Removed Docker network: {network}"));
        }
    }

    Ok(())
}

async fn compose_project_containers(
    client: &DockerClient,
    project_name: &str,
) -> Result<Vec<ContainerInspect>> {
    client
        .cli()
        .list_compose_project_container_inspects_by_project(project_name)
        .await
        .with_context(|| {
            format!("Failed to list Docker Compose containers for project: {project_name}")
        })
}

async fn project_volumes(client: &DockerClient, project: &str) -> Result<Vec<String>> {
    client
        .cli()
        .list_compose_project_volumes(project)
        .await
        .with_context(|| format!("Failed to list Docker Compose volumes for project: {project}"))
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum VolumeDeclaration {
    #[default]
    Unknown,
    Configured,
    External,
}

#[derive(Default)]
struct ComposeVolumes {
    protected: BTreeMap<String, VolumeDeclaration>,
    config_failed: bool,
}

impl ComposeVolumes {
    async fn record_config(
        &mut self,
        compose: &DockerComposeCli,
        plan: &ComposeLifecyclePlan,
    ) -> Result<()> {
        match compose.config_output(&plan.project).await {
            Ok(config) => {
                for (key, volume) in config.model.volumes() {
                    let name = volume.name.as_ref().unwrap_or(key);
                    let declaration = if volume.external.is_external() {
                        VolumeDeclaration::External
                    } else {
                        VolumeDeclaration::Configured
                    };
                    let recorded = self.protected.entry(name.clone()).or_insert(declaration);
                    if *recorded != declaration {
                        bail!(
                            "Docker Compose project {} has conflicting external settings for volume {name}. \
                             To keep it, set external: true on every key that refers to it.",
                            plan.project.project_name
                        );
                    }
                }
            }
            Err(error) => {
                ui::warn(&format!(
                    "Could not identify Docker Compose volumes for project {}: {error:#}",
                    plan.project.project_name
                ));
                self.config_failed = true;
            }
        }
        Ok(())
    }

    async fn collect_projects(
        &mut self,
        client: &DockerClient,
        projects: &[String],
    ) -> Result<Vec<ContainerInspect>> {
        let mut containers = Vec::new();
        for project in projects {
            containers.extend(compose_project_containers(client, project).await?);
            for name in project_volumes(client, project).await? {
                self.protected.entry(name).or_default();
            }
        }
        for name in containers.iter().flat_map(mounted_volumes) {
            self.protected.entry(name.to_owned()).or_default();
        }
        Ok(containers)
    }

    async fn protect_single_workspace(
        &mut self,
        client: &DockerClient,
        workspace_id: &str,
        managed: &[String],
    ) -> Result<()> {
        self.protect_managed(workspace_id, managed)?;

        let mut shared_by_owner = BTreeMap::<String, BTreeSet<String>>::new();
        for name in self.protected.keys() {
            if managed.contains(name) {
                continue;
            }
            let Some(volume) = client.cli().inspect_volume_if_present(name).await? else {
                continue;
            };
            if !volume.is_anonymous()
                && let Some(owner) = volume
                    .labels
                    .as_ref()
                    .and_then(managed_workspace_id_from_labels)
                && owner != workspace_id
            {
                shared_by_owner
                    .entry(owner)
                    .or_default()
                    .insert(name.clone());
            }
        }

        for (owner, shared_names) in shared_by_owner {
            let id = owner.parse::<WorkspaceId>().map_err(anyhow::Error::msg)?;
            let mut retained = load_retained_volumes(&id)?;
            if !shared_names.is_subset(&retained) {
                retained.extend(shared_names);
                write_retained_volumes(&id, &retained)?;
            }
        }
        Ok(())
    }

    fn protect_managed(&mut self, workspace_id: &str, managed: &[String]) -> Result<()> {
        let (id, previous) = self.include_retained(workspace_id, managed)?;
        let retained: BTreeSet<_> = managed
            .iter()
            .filter(|name| self.protected.contains_key(*name))
            .cloned()
            .collect();
        if retained != previous {
            write_retained_volumes(&id, &retained)?;
        }
        Ok(())
    }

    fn include_retained(
        &mut self,
        workspace_id: &str,
        managed: &[String],
    ) -> Result<(WorkspaceId, BTreeSet<String>)> {
        let id = workspace_id
            .parse::<WorkspaceId>()
            .map_err(anyhow::Error::msg)?;
        let previous = load_retained_volumes(&id)?;
        for name in managed {
            if self.config_failed || previous.contains(name) {
                self.protected.entry(name.clone()).or_default();
            }
        }
        Ok((id, previous))
    }

    fn removable<'a>(&self, managed: &'a [String]) -> BTreeSet<&'a str> {
        managed
            .iter()
            .filter(|name| !self.protected.contains_key(*name))
            .map(String::as_str)
            .collect()
    }

    async fn path_candidates<'a>(
        &'a self,
        client: &DockerClient,
        managed: &'a [String],
        plan: Option<&ComposeLifecyclePlan>,
    ) -> Result<BTreeSet<&'a str>> {
        let mut names = self.removable(managed);
        let Some(plan) = plan.filter(|plan| plan.cleanup.compose.remove_volumes) else {
            return Ok(names);
        };
        for (name, declaration) in &self.protected {
            if matches!(declaration, VolumeDeclaration::Configured)
                && let Some(volume) = client.cli().inspect_volume_if_present(name).await?
                && !volume.is_anonymous()
                && volume
                    .labels
                    .as_ref()
                    .and_then(compose_project_name_from_labels)
                    .as_ref()
                    == Some(&plan.project.project_name)
            {
                names.insert(name);
            }
        }
        Ok(names)
    }

    async fn confirm_path_removal(
        &mut self,
        client: &DockerClient,
        compose: &DockerComposeCli,
        plan: Option<&ComposeLifecyclePlan>,
        workspace_id: &str,
        managed: &[String],
    ) -> Result<()> {
        self.include_retained(workspace_id, managed)?;
        let confirmed = self.path_candidates(client, managed, plan).await?;
        print_volume_candidates(workspace_id, &confirmed);
        confirm_remove(
            false,
            "decune-managed resources for this workspace",
            !confirmed.is_empty(),
        )?;

        let Some(plan) = plan.filter(|_| !self.config_failed) else {
            return Ok(());
        };
        // Compose reads its files again for down, after the user has reviewed the names.
        let mut current = Self::default();
        current.record_config(compose, plan).await?;
        if current.config_failed
            || current
                .protected
                .iter()
                .any(|(name, declaration)| self.protected.get(name) != Some(declaration))
            || !current
                .path_candidates(client, &[], Some(plan))
                .await?
                .is_subset(&confirmed)
        {
            bail!(
                "Docker Compose volumes changed during confirmation. Rerun remove to review them."
            );
        }
        Ok(())
    }

    async fn collect_survivors<'a>(
        &self,
        client: &DockerClient,
        projects: &'a [String],
        results: &mut VolumeResults,
    ) -> Result<BTreeSet<&'a str>> {
        let mut labeled = BTreeMap::new();
        for project in projects {
            for name in project_volumes(client, project).await? {
                labeled.insert(name, project.as_str());
            }
        }
        let mut retry_projects = BTreeSet::new();
        for (name, declaration) in &self.protected {
            let mounted = results.by_name.remove(name).is_some();
            let Some(volume) = client.cli().inspect_volume_if_present(name).await? else {
                continue;
            };
            if volume.is_anonymous() {
                continue;
            }
            let in_use = !matches!(declaration, VolumeDeclaration::External)
                && client.cli().volume_in_use(name).await?;
            if (in_use || matches!(declaration, VolumeDeclaration::Configured))
                && let Some(project) = labeled.get(name)
            {
                retry_projects.insert(*project);
            }
            let owner = volume
                .labels
                .as_ref()
                .and_then(managed_workspace_id_from_labels);
            if !mounted && owner.is_none() && !labeled.contains_key(name) {
                continue;
            }
            let status = match declaration {
                VolumeDeclaration::External => VolumeStatus::External,
                _ if in_use => VolumeStatus::InUse,
                VolumeDeclaration::Configured if !labeled.contains_key(name) => {
                    VolumeStatus::CheckOwnership
                }
                VolumeDeclaration::Configured => VolumeStatus::Configured,
                VolumeDeclaration::Unknown => VolumeStatus::Unknown(owner),
            };
            results.by_name.insert(name.clone(), status);
        }
        Ok(retry_projects)
    }
}

#[derive(Default)]
struct VolumeResults {
    by_name: BTreeMap<String, VolumeStatus>,
}

enum VolumeStatus {
    CheckOwnership,
    InUse,
    OwnershipChanged(String),
    External,
    Configured,
    Unknown(Option<String>),
}

fn mounted_volume_reason(
    labels: Option<&BTreeMap<String, String>>,
    target: Option<&str>,
) -> String {
    if let Some(owner) = labels.and_then(managed_workspace_id_from_labels) {
        if target.is_some_and(|id| id != owner) {
            return format!("managed by another workspace ({owner})");
        }
        return format!("managed by workspace {owner} but not a removal candidate");
    }
    if labels
        .and_then(|labels| labels.get("decune.managed"))
        .is_some_and(|value| value == "true")
    {
        return "cannot determine the owning workspace".to_owned();
    }
    "not managed by decune".to_owned()
}

impl VolumeResults {
    fn record_mounts<'a>(&mut self, names: impl Iterator<Item = &'a str>) {
        self.by_name
            .extend(names.map(|name| (name.to_owned(), VolumeStatus::CheckOwnership)));
    }

    async fn remove_managed(
        &mut self,
        client: &DockerClient,
        workspace_id: &str,
        names: BTreeSet<&str>,
    ) -> Result<()> {
        let cli = client.cli();
        for name in names {
            self.by_name.remove(name);
            let in_use = cli.volume_in_use(name).await?;
            let Some(volume) = cli.inspect_volume_if_present(name).await? else {
                continue;
            };
            if volume.name.as_deref() != Some(name) {
                bail!("Failed to inspect Docker volume: {name}. Missing or mismatched name");
            }
            if volume.is_anonymous() {
                continue;
            }
            let labels = volume.labels.as_ref();
            if labels.and_then(managed_workspace_id_from_labels).as_deref() != Some(workspace_id) {
                let reason = mounted_volume_reason(labels, Some(workspace_id));
                self.by_name
                    .insert(name.to_owned(), VolumeStatus::OwnershipChanged(reason));
                continue;
            }
            let removal = if in_use {
                VolumeRemoval::InUse
            } else {
                cli.remove_volume(name).await?
            };
            match removal {
                VolumeRemoval::InUse => {
                    self.by_name.insert(name.to_owned(), VolumeStatus::InUse);
                }
                VolumeRemoval::Removed => {
                    ui::done(&format!("Removed Docker volume: {name}"));
                }
            }
        }
        Ok(())
    }

    async fn report(self, client: &DockerClient, target: Option<&str>) -> Result<()> {
        for (name, status) in self.by_name {
            let reason = match status {
                VolumeStatus::CheckOwnership => {
                    let Some(volume) = client.cli().inspect_volume_if_present(&name).await? else {
                        continue;
                    };
                    if volume.is_anonymous() {
                        continue;
                    }
                    mounted_volume_reason(volume.labels.as_ref(), target)
                }
                VolumeStatus::OwnershipChanged(reason) => reason,
                VolumeStatus::External => {
                    "the current Compose configuration declares it external".to_owned()
                }
                VolumeStatus::InUse => "volume is in use".to_owned(),
                VolumeStatus::Configured => {
                    "Docker Compose left this configured volume in place".to_owned()
                }
                VolumeStatus::Unknown(owner) => {
                    let reason =
                        "cannot verify whether it is external in the current Compose configuration";
                    match owner {
                        Some(owner) if target.is_some_and(|id| id != owner) => {
                            format!("{reason} (managed by another workspace {owner})")
                        }
                        _ => reason.to_owned(),
                    }
                }
            };
            ui::warn(&format!("Keeping Docker volume {name}: {reason}"));
        }
        Ok(())
    }
}

fn push_unique(values: &mut Vec<String>, value: String) {
    if !values.iter().any(|existing| existing == &value) {
        values.push(value);
        values.sort();
    }
}

fn retain_compose_label_cleanup_projects(
    project_names: &mut Vec<String>,
    removed_by_compose: &[String],
) {
    project_names.retain(|project_name| {
        !removed_by_compose
            .iter()
            .any(|removed| removed == project_name)
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LifecycleCommand {
    Down,
    Remove { images: bool },
}

async fn compose_lifecycle_plan(
    workspace: &Workspace,
    command: LifecycleCommand,
    client: &DockerClient,
) -> Result<Option<ComposeLifecyclePlan>> {
    let explicit_config_path = compose_lifecycle_config_path(workspace, client).await?;
    if !has_devcontainer_metadata_hint(workspace) && explicit_config_path.is_none() {
        return Ok(None);
    }

    let plan = build_preliminary_up_plan_with_forwarding_resolution(
        workspace,
        explicit_config_path.as_deref(),
        ConfigLayer::default(),
        ForwardingResolution::IgnoreDetached,
        false,
        false,
    )?;
    let Some(compose_project) = &plan.compose_project else {
        return Ok(None);
    };
    let Some(crate::config::resolved::ResolvedDevcontainerSource::Compose(_)) =
        &plan.config.devcontainer.source
    else {
        return Ok(None);
    };
    if plan.workspace_folder.is_empty() {
        anyhow::bail!("workspaceFolder must not be empty");
    }

    let generated_override_path = compose_project.generated_override_path();
    let use_generated_override = matches!(command, LifecycleCommand::Remove { .. })
        && generated_override_path.try_exists().with_context(|| {
            format!(
                "Failed to inspect Docker Compose generated override: {}",
                generated_override_path.display()
            )
        })?;
    let command_plan = if use_generated_override {
        compose_project.command_plan_with_generated_override()
    } else {
        compose_project.command_plan_without_generated_override()
    };
    let lifecycle = match command {
        LifecycleCommand::Down => ComposeLifecyclePlan::down(command_plan),
        LifecycleCommand::Remove { images } => ComposeLifecyclePlan::remove(command_plan, images),
    };

    Ok(Some(lifecycle))
}

async fn compose_lifecycle_config_path(
    workspace: &Workspace,
    client: &DockerClient,
) -> Result<Option<PathBuf>> {
    if let Some(config_file) = load_state_file(workspace.paths().state_dir())
        .ok()
        .flatten()
        .and_then(|state| state.config_file)
        .filter(|config_file| !config_file.trim().is_empty())
    {
        return Ok(Some(config_path_from_label(workspace.root(), &config_file)));
    }

    let containers = client
        .cli()
        .list_workspace_containers(workspace.id())
        .await
        .with_context(|| {
            format!(
                "Failed to list Docker containers for workspace: {}",
                workspace.id()
            )
        })?;
    Ok(containers
        .into_iter()
        .filter_map(|container| container.config_file)
        .find(|config_file| !config_file.trim().is_empty())
        .map(|config_file| config_path_from_label(workspace.root(), &config_file)))
}

fn config_path_from_label(workspace_root: &Path, config_file: &str) -> PathBuf {
    let path = PathBuf::from(config_file);
    if path.is_absolute() {
        path
    } else {
        workspace_root.join(path)
    }
}

fn has_devcontainer_metadata_hint(workspace: &Workspace) -> bool {
    let root = workspace.root();
    root.join(".devcontainer/devcontainer.json").is_file()
        || root.join(".devcontainer.json").is_file()
        || root
            .join(".devcontainer")
            .read_dir()
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .any(|entry| entry.path().join("devcontainer.json").is_file())
}

#[cfg(test)]
mod tests {
    use super::stop_timeout_seconds;
    use crate::{
        docker::client::DockerClient,
        state::{
            LifecycleState, StateContainerSnapshot, WorkspaceModeSnapshot,
            sync_state_with_container,
        },
        workspace::Workspace,
    };
    use anyhow::Result;
    use std::{collections::BTreeMap, fs, path::Path};

    #[test]
    fn remove_confirmation_is_required_only_for_interactive_runs_without_no_confirm() {
        assert!(super::remove_requires_confirmation(false, true));
        assert!(!super::remove_requires_confirmation(true, true));
        assert!(!super::remove_requires_confirmation(false, false));
    }

    #[test]
    fn remove_non_interactive_without_no_confirm_is_rejected_before_cleanup() {
        assert!(super::remove_rejects_non_interactive(false, false));
        assert!(!super::remove_rejects_non_interactive(true, false));
        assert!(!super::remove_rejects_non_interactive(false, true));
    }

    #[test]
    fn remove_prompt_accepts_only_explicit_yes() {
        assert!(super::remove_confirmation_response_is_yes("y\n"));
        assert!(super::remove_confirmation_response_is_yes("yes\n"));
        assert!(super::remove_confirmation_response_is_yes("YES\n"));
        assert!(!super::remove_confirmation_response_is_yes("\n"));
        assert!(!super::remove_confirmation_response_is_yes("no\n"));
    }

    #[test]
    fn remove_confirmation_gate_handles_interactive_accept_and_reject() {
        assert!(
            super::ensure_remove_confirmed(
                super::RemoveConfirmation {
                    no_confirm: false,
                    stdin_is_terminal: true,
                    has_targets: true,
                },
                || Ok(true),
            )
            .is_ok()
        );

        let error = super::ensure_remove_confirmed(
            super::RemoveConfirmation {
                no_confirm: false,
                stdin_is_terminal: true,
                has_targets: true,
            },
            || Ok(false),
        )
        .unwrap_err();
        assert!(error.to_string().contains("Remove cancelled"));
    }

    #[test]
    fn remove_confirmation_gate_rejects_non_interactive_and_skips_prompt_for_no_confirm() {
        let error = super::ensure_remove_confirmed(
            super::RemoveConfirmation {
                no_confirm: false,
                stdin_is_terminal: false,
                has_targets: true,
            },
            || Ok(true),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Cannot confirm remove in a non-interactive terminal")
        );

        let mut prompted = false;
        assert!(
            super::ensure_remove_confirmed(
                super::RemoveConfirmation {
                    no_confirm: true,
                    stdin_is_terminal: false,
                    has_targets: true,
                },
                || -> Result<bool> {
                    prompted = true;
                    Ok(false)
                },
            )
            .is_ok()
        );
        assert!(!prompted);
    }

    #[test]
    fn remove_confirmation_gate_skips_empty_all_workspace_target_without_prompt() {
        let mut prompted = false;

        assert!(
            super::ensure_remove_confirmed(
                super::RemoveConfirmation {
                    no_confirm: false,
                    stdin_is_terminal: false,
                    has_targets: false,
                },
                || -> Result<bool> {
                    prompted = true;
                    Ok(false)
                },
            )
            .is_ok()
        );
        assert!(!prompted);
    }

    #[test]
    fn managed_workspace_id_from_labels_rejects_invalid_workspace_ids() {
        let labels_with_workspace_id = |workspace_id: &str| {
            BTreeMap::from([
                ("decune.managed".to_owned(), "true".to_owned()),
                ("decune.workspace_id".to_owned(), workspace_id.to_owned()),
            ])
        };

        assert_eq!(
            super::managed_workspace_id_from_labels(&labels_with_workspace_id("123456abcdef")),
            Some("123456abcdef".to_owned())
        );

        for workspace_id in [
            "",
            "123456abcde",
            "123456abcdef0",
            "123456ABCDE",
            "123456abcdeg",
            " 123456abcde",
            "123456abcde ",
            "../victim",
            r"..\victim",
            "123456/abcde",
        ] {
            assert_eq!(
                super::managed_workspace_id_from_labels(&labels_with_workspace_id(workspace_id)),
                None,
                "{workspace_id:?}"
            );
        }

        assert_eq!(
            super::managed_workspace_id_from_labels(&BTreeMap::from([
                ("decune.managed".to_owned(), "false".to_owned()),
                ("decune.workspace_id".to_owned(), "123456abcdef".to_owned()),
            ])),
            None
        );
    }

    #[test]
    fn stop_timeout_rejects_values_that_docker_api_cannot_represent() {
        assert_eq!(stop_timeout_seconds(10).unwrap(), 10);
        assert!(stop_timeout_seconds(i32::MAX as u64 + 1).is_err());
    }

    #[test]
    fn compose_label_cleanup_excludes_projects_removed_by_compose_down() {
        let mut project_names = vec![
            "decune-current".to_owned(),
            "decune-stale".to_owned(),
            "decune-other".to_owned(),
        ];
        super::retain_compose_label_cleanup_projects(
            &mut project_names,
            &["decune-current".to_owned(), "decune-other".to_owned()],
        );

        assert_eq!(project_names, vec!["decune-stale".to_owned()]);
    }

    #[test]
    fn compose_lifecycle_uses_state_config_path_without_standard_hint() {
        let temp = tempfile::tempdir().unwrap();
        let workspace_root = temp.path().join("workspace");
        let config_dir = workspace_root.join("custom-devcontainer");
        fs::create_dir_all(&config_dir).unwrap();
        fs::write(
            config_dir.join("devcontainer.json"),
            r#"
            {
              "dockerComposeFile": "compose.yaml",
              "service": "app"
            }
            "#,
        )
        .unwrap();
        fs::write(
            config_dir.join("compose.yaml"),
            "services:\n  app:\n    image: alpine:3.20\n",
        )
        .unwrap();
        let workspace = Workspace::resolve(&workspace_root).unwrap();
        sync_state_with_container(
            workspace.paths().state_dir(),
            workspace.root(),
            StateContainerSnapshot {
                host: None,
                ssh_agent_identity: None,
                container_id: "container-a".to_owned(),
                image: "decune/project:hash-a".to_owned(),
                config_hash: "hash-a".to_owned(),
                config_file: Some(config_dir.join("devcontainer.json").display().to_string()),
                mode: WorkspaceModeSnapshot::Compose,
            },
            LifecycleState::default(),
        )
        .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let plan = runtime
            .block_on(async {
                let client = DockerClient::connect_from_env();
                super::compose_lifecycle_plan(&workspace, super::LifecycleCommand::Down, &client)
                    .await
            })
            .unwrap()
            .unwrap();

        assert_eq!(plan.services, Vec::<String>::new());
        assert_eq!(plan.project.project_directory, config_dir);
        assert!(plan.project.files.iter().any(|file| {
            file.file_name()
                .is_some_and(|name| name == Path::new("compose.yaml"))
        }));
    }

    #[test]
    fn compose_remove_lifecycle_includes_existing_generated_override() {
        let temp = tempfile::tempdir().unwrap();
        let workspace_root = temp.path().join("workspace");
        let config_dir = workspace_root.join(".devcontainer");
        fs::create_dir_all(&config_dir).unwrap();
        fs::write(
            config_dir.join("devcontainer.json"),
            r#"{"dockerComposeFile":"compose.yaml","service":"app"}"#,
        )
        .unwrap();
        fs::write(
            config_dir.join("compose.yaml"),
            "services:\n  app:\n    image: alpine:3.20\n",
        )
        .unwrap();
        let workspace = Workspace::resolve(&workspace_root).unwrap();
        sync_state_with_container(
            workspace.paths().state_dir(),
            workspace.root(),
            StateContainerSnapshot {
                host: None,
                ssh_agent_identity: None,
                container_id: "container-a".to_owned(),
                image: "alpine:3.20".to_owned(),
                config_hash: "hash-a".to_owned(),
                config_file: Some(config_dir.join("devcontainer.json").display().to_string()),
                mode: WorkspaceModeSnapshot::Image,
            },
            LifecycleState::default(),
        )
        .unwrap();
        let generated_override = workspace.paths().state_dir().join("compose.override.yaml");
        fs::write(&generated_override, "services: {}\n").unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let plan = runtime
            .block_on(async {
                super::compose_lifecycle_plan(
                    &workspace,
                    super::LifecycleCommand::Remove { images: false },
                    &DockerClient::connect_from_env(),
                )
                .await
            })
            .unwrap()
            .unwrap();

        assert!(plan.project.files.contains(&generated_override));
    }

    #[test]
    fn compose_lifecycle_prefers_state_config_path_with_standard_hint() {
        let temp = tempfile::tempdir().unwrap();
        let workspace_root = temp.path().join("workspace");
        let standard_dir = workspace_root.join(".devcontainer");
        let custom_dir = workspace_root.join("custom-devcontainer");
        fs::create_dir_all(&standard_dir).unwrap();
        fs::create_dir_all(&custom_dir).unwrap();
        fs::write(
            standard_dir.join("devcontainer.json"),
            r#"
            {
              "dockerComposeFile": "compose.yaml",
              "service": "default"
            }
            "#,
        )
        .unwrap();
        fs::write(
            standard_dir.join("compose.yaml"),
            "services:\n  default:\n    image: alpine:3.20\n",
        )
        .unwrap();
        fs::write(
            custom_dir.join("devcontainer.json"),
            r#"
            {
              "dockerComposeFile": "compose.yaml",
              "service": "app"
            }
            "#,
        )
        .unwrap();
        fs::write(
            custom_dir.join("compose.yaml"),
            "services:\n  app:\n    image: alpine:3.20\n",
        )
        .unwrap();
        let workspace = Workspace::resolve(&workspace_root).unwrap();
        sync_state_with_container(
            workspace.paths().state_dir(),
            workspace.root(),
            StateContainerSnapshot {
                host: None,
                ssh_agent_identity: None,
                container_id: "container-a".to_owned(),
                image: "decune/project:hash-a".to_owned(),
                config_hash: "hash-a".to_owned(),
                config_file: Some(custom_dir.join("devcontainer.json").display().to_string()),
                mode: WorkspaceModeSnapshot::Dockerfile,
            },
            LifecycleState::default(),
        )
        .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let plan = runtime
            .block_on(async {
                let client = DockerClient::connect_from_env();
                super::compose_lifecycle_plan(&workspace, super::LifecycleCommand::Down, &client)
                    .await
            })
            .unwrap()
            .unwrap();

        assert_eq!(plan.project.project_directory, custom_dir);
        assert!(plan.project.files.iter().any(|file| {
            file.parent().is_some_and(|parent| parent == custom_dir)
                && file
                    .file_name()
                    .is_some_and(|name| name == Path::new("compose.yaml"))
        }));
    }
}
