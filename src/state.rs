use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{
    config::resolved::{HostPermissions, ResolvedUserEnvProbe},
    workspace::{WorkspaceId, decune_state_root},
};

const STATE_VERSION: u32 = 1;
pub(crate) fn state_file_path(state_dir: impl AsRef<Path>) -> PathBuf {
    state_dir.as_ref().join("state.toml")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkspaceState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) host: Option<HostPermissions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) ssh_agent_identity: Option<String>,
    pub(crate) version: u32,
    pub(crate) workspace: String,
    #[serde(default)]
    pub(crate) mode: WorkspaceModeSnapshot,
    pub(crate) container_id: String,
    pub(crate) image: String,
    pub(crate) config_hash: String,
    #[serde(default)]
    pub(crate) config_file: Option<String>,
    #[serde(default)]
    pub(crate) compose_project_name: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) external_volumes: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) published_ports: Vec<PublishedPortRuntimeState>,
    #[serde(default, skip_serializing_if = "CloneIsolationRuntimeState::is_empty")]
    pub(crate) clone_isolation: CloneIsolationRuntimeState,
    pub(crate) created_at: String,
    pub(crate) last_started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_used_at: Option<String>,
    #[serde(default)]
    pub(crate) lifecycle: LifecycleState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) exec_context: Option<ExecContextState>,
}

/// The execution context of the shell of the last `up`, which `decune exec` reuses without
/// reading `devcontainer.json` or the decune config.
///
/// It holds no secret-sensitive value: remoteEnv stays an unexpanded template, and
/// secret-sensitive `containerEnv` entries keep only their key names, so that `exec` can
/// expand and track them again against the running container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExecContextState {
    /// Full Docker ID of the primary container that the shell and lifecycle commands used.
    pub(crate) container_id: String,
    /// Effective remote user in its runtime form, after UID/GID sync.
    pub(crate) remote_user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) remote_user_home: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) remote_user_shell: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) shell_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) shutdown_action: Option<crate::config::resolved::ResolvedShutdownAction>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) config_changed: bool,
    pub(crate) workspace_folder: String,
    pub(crate) user_env_probe: UserEnvProbeSnapshot,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) sensitive_container_env_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) remote_env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum UserEnvProbeSnapshot {
    None,
    LoginShell,
    InteractiveShell,
    LoginInteractiveShell,
}

impl From<ResolvedUserEnvProbe> for UserEnvProbeSnapshot {
    fn from(probe: ResolvedUserEnvProbe) -> Self {
        match probe {
            ResolvedUserEnvProbe::None => Self::None,
            ResolvedUserEnvProbe::LoginShell => Self::LoginShell,
            ResolvedUserEnvProbe::InteractiveShell => Self::InteractiveShell,
            ResolvedUserEnvProbe::LoginInteractiveShell => Self::LoginInteractiveShell,
        }
    }
}

impl From<UserEnvProbeSnapshot> for ResolvedUserEnvProbe {
    fn from(probe: UserEnvProbeSnapshot) -> Self {
        match probe {
            UserEnvProbeSnapshot::None => Self::None,
            UserEnvProbeSnapshot::LoginShell => Self::LoginShell,
            UserEnvProbeSnapshot::InteractiveShell => Self::InteractiveShell,
            UserEnvProbeSnapshot::LoginInteractiveShell => Self::LoginInteractiveShell,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum WorkspaceModeSnapshot {
    Image,
    Dockerfile,
    Compose,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PublishedPortRuntimeState {
    pub(crate) source: PublishedPortSource,
    #[serde(rename = "type")]
    pub(crate) kind: PublishedPortRuntimeType,
    pub(crate) service: String,
    pub(crate) port_entry_index: usize,
    pub(crate) target: PublishedPortTarget,
    pub(crate) requested: PublishedPortEndpointState,
    pub(crate) planned: PublishedPortEndpointState,
    #[serde(default)]
    pub(crate) actual_bindings: Vec<PublishedPortActualBinding>,
    pub(crate) relocated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CloneIsolationRuntimeState {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) networks: Vec<CloneIsolationNetworkRuntimeState>,
}

impl CloneIsolationRuntimeState {
    pub(crate) const fn is_empty(&self) -> bool {
        self.networks.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CloneIsolationNetworkRuntimeState {
    pub(crate) network: String,
    pub(crate) requested_subnet: String,
    pub(crate) planned_subnet: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) planned_gateway: Option<String>,
    pub(crate) relocated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct ComposeRuntimeState {
    pub(crate) external_volumes: BTreeSet<String>,
    pub(crate) published_ports: Vec<PublishedPortRuntimeState>,
    pub(crate) clone_isolation: CloneIsolationRuntimeState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PublishedPortSource {
    Compose,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PublishedPortRuntimeType {
    Published,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PublishedPortTarget {
    pub(crate) port: u16,
    pub(crate) protocol: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PublishedPortEndpointState {
    #[serde(rename = "host_ip_kind")]
    pub(crate) ip_kind: PublishedPortHostIpKind,
    #[serde(
        default,
        rename = "host_ip_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) ip_value: Option<String>,
    pub(crate) host_port: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PublishedPortHostIpKind {
    Omitted,
    Explicit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PublishedPortActualBinding {
    pub(crate) host_ip: String,
    pub(crate) host_port: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LifecycleState {
    #[serde(flatten)]
    pub(crate) on_create: OnCreateLifecycleState,
    #[serde(flatten)]
    pub(crate) update_content: UpdateContentLifecycleState,
    #[serde(flatten)]
    pub(crate) post_create: PostCreateLifecycleState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OnCreateLifecycleState {
    #[serde(default, rename = "on_create_completed")]
    pub(crate) completed: bool,
    #[serde(default, rename = "after_on_create_completed")]
    pub(crate) after_completed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateContentLifecycleState {
    #[serde(default, rename = "update_content_completed")]
    pub(crate) completed: bool,
    #[serde(default, rename = "after_update_content_completed")]
    pub(crate) after_completed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PostCreateLifecycleState {
    #[serde(default, rename = "post_create_completed")]
    pub(crate) completed: bool,
    #[serde(default, rename = "after_post_create_completed")]
    pub(crate) after_completed: bool,
}

impl LifecycleState {
    #[cfg(test)]
    pub(crate) const fn all_completed() -> Self {
        Self {
            on_create: OnCreateLifecycleState {
                completed: true,
                after_completed: true,
            },
            update_content: UpdateContentLifecycleState {
                completed: true,
                after_completed: true,
            },
            post_create: PostCreateLifecycleState {
                completed: true,
                after_completed: true,
            },
        }
    }

    pub(crate) const fn is_command_completed(self, completion: LifecycleCompletion) -> bool {
        match completion {
            LifecycleCompletion::OnCreate => self.on_create.completed,
            LifecycleCompletion::UpdateContent => self.update_content.completed,
            LifecycleCompletion::PostCreate => self.post_create.completed,
        }
    }

    pub(crate) const fn is_after_hook_completed(self, completion: LifecycleCompletion) -> bool {
        match completion {
            LifecycleCompletion::OnCreate => self.on_create.after_completed,
            LifecycleCompletion::UpdateContent => self.update_content.after_completed,
            LifecycleCompletion::PostCreate => self.post_create.after_completed,
        }
    }

    pub(crate) const fn is_completed(self, completion: LifecycleCompletion) -> bool {
        self.is_command_completed(completion) && self.is_after_hook_completed(completion)
    }

    pub(crate) const fn mark_command_completed(&mut self, completion: LifecycleCompletion) {
        match completion {
            LifecycleCompletion::OnCreate => self.on_create.completed = true,
            LifecycleCompletion::UpdateContent => self.update_content.completed = true,
            LifecycleCompletion::PostCreate => self.post_create.completed = true,
        }
    }

    pub(crate) const fn mark_after_hook_completed(&mut self, completion: LifecycleCompletion) {
        match completion {
            LifecycleCompletion::OnCreate => self.on_create.after_completed = true,
            LifecycleCompletion::UpdateContent => self.update_content.after_completed = true,
            LifecycleCompletion::PostCreate => self.post_create.after_completed = true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LifecycleCompletion {
    OnCreate,
    UpdateContent,
    PostCreate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StateContainerSnapshot {
    pub(crate) host: Option<HostPermissions>,
    pub(crate) ssh_agent_identity: Option<String>,
    pub(crate) container_id: String,
    pub(crate) image: String,
    pub(crate) config_hash: String,
    pub(crate) config_file: Option<String>,
    pub(crate) mode: WorkspaceModeSnapshot,
}

struct StateMetadata {
    lifecycle: LifecycleState,
    created_at: String,
    last_started_at: String,
    last_used_at: Option<String>,
    exec_context: Option<ExecContextState>,
}

pub(crate) fn load_state_file(state_dir: impl AsRef<Path>) -> Result<Option<WorkspaceState>> {
    let path = state_file_path(state_dir);
    let content = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Failed to read decune state file: {}", path.display()));
        }
    };

    parse_state_file(&path, &content).map(Some)
}

pub fn parse_state_file(path: &Path, content: &str) -> Result<WorkspaceState> {
    let state = toml::from_str::<WorkspaceState>(content)
        .with_context(|| format!("Invalid decune state file: {}", path.display()))?;
    if state.version != STATE_VERSION {
        anyhow::bail!(
            "Unsupported decune state version {} in state file: {}",
            state.version,
            path.display()
        );
    }

    Ok(state)
}

#[cfg(test)]
pub(crate) fn sync_state_with_container(
    state_dir: impl AsRef<Path>,
    workspace_root: &Path,
    container: StateContainerSnapshot,
    default_lifecycle: LifecycleState,
) -> Result<WorkspaceState> {
    sync_state_with_container_and_compose_project(
        state_dir,
        workspace_root,
        container,
        None,
        default_lifecycle,
    )
}

pub(crate) fn sync_state_with_container_and_compose_project(
    state_dir: impl AsRef<Path>,
    workspace_root: &Path,
    container: StateContainerSnapshot,
    compose_project_name: Option<String>,
    default_lifecycle: LifecycleState,
) -> Result<WorkspaceState> {
    sync_state_with_container_and_compose_runtime(
        state_dir,
        workspace_root,
        container,
        compose_project_name,
        ComposeRuntimeState::default(),
        default_lifecycle,
    )
}

pub(crate) fn sync_state_with_container_and_compose_runtime(
    state_dir: impl AsRef<Path>,
    workspace_root: &Path,
    container: StateContainerSnapshot,
    compose_project_name: Option<String>,
    compose_runtime: ComposeRuntimeState,
    default_lifecycle: LifecycleState,
) -> Result<WorkspaceState> {
    let state_dir = state_dir.as_ref();
    let existing = load_state_file(state_dir).ok().flatten();
    let matching_existing = existing
        .as_ref()
        .filter(|state| state_matches_container(state, &container))
        .cloned();
    let lifecycle = matching_existing
        .as_ref()
        .map_or(default_lifecycle, |state| state.lifecycle);
    let now = current_timestamp();
    let created_at = matching_existing
        .as_ref()
        .map_or_else(|| now.clone(), |state| state.created_at.clone());
    let last_used_at = matching_existing
        .as_ref()
        .and_then(|state| state.last_used_at.clone());
    let exec_context = matching_existing
        .as_ref()
        .and_then(|state| exec_context_for_container(state, &container));

    write_state_for_container_with_metadata(
        state_dir,
        workspace_root,
        container,
        compose_project_name,
        compose_runtime,
        StateMetadata {
            lifecycle,
            created_at,
            last_started_at: now,
            last_used_at,
            exec_context,
        },
    )
}

pub(crate) fn write_reused_state_for_container(
    state_dir: impl AsRef<Path>,
    workspace_root: &Path,
    container: StateContainerSnapshot,
    compose_project_name: Option<String>,
    existing: &WorkspaceState,
    refresh_last_started_at: bool,
) -> Result<WorkspaceState> {
    write_reused_state_for_container_with_compose_runtime(
        state_dir,
        workspace_root,
        container,
        compose_project_name,
        ComposeRuntimeState::default(),
        existing,
        refresh_last_started_at,
    )
}

pub(crate) fn write_reused_state_for_container_with_compose_runtime(
    state_dir: impl AsRef<Path>,
    workspace_root: &Path,
    container: StateContainerSnapshot,
    compose_project_name: Option<String>,
    compose_runtime: ComposeRuntimeState,
    existing: &WorkspaceState,
    refresh_last_started_at: bool,
) -> Result<WorkspaceState> {
    let last_started_at = if refresh_last_started_at {
        current_timestamp()
    } else {
        existing.last_started_at.clone()
    };
    let exec_context = exec_context_for_container(existing, &container);

    write_state_for_container_with_metadata(
        state_dir,
        workspace_root,
        container,
        compose_project_name,
        compose_runtime,
        StateMetadata {
            lifecycle: existing.lifecycle,
            created_at: existing.created_at.clone(),
            last_started_at,
            last_used_at: existing.last_used_at.clone(),
            exec_context,
        },
    )
}

fn write_state_for_container_with_metadata(
    state_dir: impl AsRef<Path>,
    workspace_root: &Path,
    container: StateContainerSnapshot,
    compose_project_name: Option<String>,
    compose_runtime: ComposeRuntimeState,
    metadata: StateMetadata,
) -> Result<WorkspaceState> {
    let state_dir = state_dir.as_ref();
    let state = WorkspaceState {
        host: container.host,
        ssh_agent_identity: container.ssh_agent_identity,
        version: STATE_VERSION,
        workspace: workspace_root.display().to_string(),
        mode: container.mode,
        container_id: container.container_id,
        image: container.image,
        config_hash: container.config_hash,
        config_file: container.config_file,
        compose_project_name,
        external_volumes: compose_runtime.external_volumes,
        published_ports: compose_runtime.published_ports,
        clone_isolation: compose_runtime.clone_isolation,
        created_at: metadata.created_at,
        last_started_at: metadata.last_started_at,
        last_used_at: metadata.last_used_at,
        lifecycle: metadata.lifecycle,
        exec_context: metadata.exec_context,
    };
    write_state_file(state_dir, &state)?;

    Ok(state)
}

pub(crate) fn mark_state_used(
    state_dir: impl AsRef<Path>,
    state: &mut WorkspaceState,
) -> Result<()> {
    state.last_used_at = Some(current_timestamp());
    write_state_file(state_dir, state)
}

pub(crate) fn reconcile_state_without_container(state_dir: impl AsRef<Path>) -> Result<()> {
    let state_dir = state_dir.as_ref();
    if load_state_file(state_dir)?.is_some() {
        let path = state_file_path(state_dir);
        fs::remove_file(&path).with_context(|| {
            format!(
                "Failed to remove stale decune state file without Docker container: {}",
                path.display()
            )
        })?;
    }

    Ok(())
}

pub(crate) fn write_state_file(state_dir: impl AsRef<Path>, state: &WorkspaceState) -> Result<()> {
    let content = toml::to_string_pretty(state).context("Failed to serialize decune state")?;
    write_atomic(&state_file_path(state_dir), content.as_bytes())
}

fn retained_volumes_path(id: &WorkspaceId) -> Result<PathBuf> {
    Ok(decune_state_root()?
        .join("retained-volumes")
        .join(format!("{}.json", id.as_str())))
}

pub fn load_retained_volumes(id: &WorkspaceId) -> Result<BTreeSet<String>> {
    let path = retained_volumes_path(id)?;
    let content = match fs::read(&path) {
        Ok(content) => content,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Failed to read retained volumes: {}", path.display()));
        }
    };
    serde_json::from_slice(&content)
        .with_context(|| format!("Invalid retained volumes file: {}", path.display()))
}

pub fn write_retained_volumes(id: &WorkspaceId, names: &BTreeSet<String>) -> Result<()> {
    let path = retained_volumes_path(id)?;
    if names.is_empty() {
        fs::remove_file(&path).with_context(|| {
            format!("Failed to remove retained volumes file: {}", path.display())
        })?;
        return Ok(());
    }
    let content = serde_json::to_vec(names).context("Failed to serialize retained volumes")?;
    write_atomic(&path, &content)
}

fn write_atomic(path: &Path, content: &[u8]) -> Result<()> {
    let state_dir = path.parent().context("Missing decune state directory")?;
    fs::create_dir_all(state_dir).with_context(|| {
        format!(
            "Failed to create decune state directory: {}",
            state_dir.display()
        )
    })?;

    let temp_path = temporary_state_file_path(state_dir);
    let mut file = create_state_temp_file(&temp_path)?;
    file.write_all(content).with_context(|| {
        format!(
            "Failed to write temporary decune state file: {}",
            temp_path.display()
        )
    })?;
    file.sync_all().with_context(|| {
        format!(
            "Failed to flush temporary decune state file: {}",
            temp_path.display()
        )
    })?;
    drop(file);

    fs::rename(&temp_path, path).with_context(|| {
        format!(
            "Failed to replace decune state file atomically: {}",
            path.display()
        )
    })?;
    sync_directory(state_dir)?;

    Ok(())
}

// Docker Compose `ps --format json` may return truncated (12-char) container IDs while
// `docker container inspect` always returns the full 64-char ID. Compare as prefixes so
// a short ID stored in state.toml matches the full ID from inspect.
pub(crate) fn container_ids_match(a: &str, b: &str) -> bool {
    !a.is_empty() && !b.is_empty() && (a.starts_with(b) || b.starts_with(a))
}

fn state_matches_container(state: &WorkspaceState, container: &StateContainerSnapshot) -> bool {
    container_ids_match(&state.container_id, &container.container_id)
        && state.config_hash == container.config_hash
}

/// Returns the exec context of `state` when it still describes `container`.
///
/// The context is tied to one container, so it carries over only while both its container ID
/// and the reuse hash of the state match the container being recorded.
fn exec_context_for_container(
    state: &WorkspaceState,
    container: &StateContainerSnapshot,
) -> Option<ExecContextState> {
    state
        .exec_context
        .as_ref()
        .filter(|context| {
            container_ids_match(&context.container_id, &container.container_id)
                && state.config_hash == container.config_hash
        })
        .cloned()
}

fn temporary_state_file_path(state_dir: &Path) -> PathBuf {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    state_dir.join(format!(
        "state.toml.tmp.{}.{}",
        std::process::id(),
        timestamp
    ))
}

fn current_timestamp() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    format!("unix:{seconds}")
}

fn create_state_temp_file(path: &Path) -> Result<File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    options.open(path).with_context(|| {
        format!(
            "Failed to create temporary decune state file: {}",
            path.display()
        )
    })
}

fn sync_directory(path: &Path) -> Result<()> {
    File::open(path)
        .and_then(|directory| directory.sync_all())
        .with_context(|| format!("Failed to flush decune state directory: {}", path.display()))
}

pub fn remove_state_runtime_dirs(state_dir: Option<&Path>, runtime_dir: &Path) -> Result<()> {
    if let Some(state_dir) = state_dir {
        remove_dir_if_exists(state_dir)?;
    }
    remove_dir_if_exists(runtime_dir)?;
    remove_dir_if_exists(&crate::workspace::host_credentials_dir(runtime_dir))
}

fn remove_dir_if_exists(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error)
            .with_context(|| format!("Failed to remove decune directory: {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, fs, path::Path};

    use super::{
        ComposeRuntimeState, ExecContextState, LifecycleState, OnCreateLifecycleState,
        PostCreateLifecycleState, PublishedPortActualBinding, PublishedPortEndpointState,
        PublishedPortHostIpKind, PublishedPortRuntimeState, PublishedPortRuntimeType,
        PublishedPortSource, PublishedPortTarget, StateContainerSnapshot,
        UpdateContentLifecycleState, UserEnvProbeSnapshot, WorkspaceModeSnapshot, load_state_file,
        mark_state_used, reconcile_state_without_container, remove_state_runtime_dirs,
        state_file_path, sync_state_with_container, sync_state_with_container_and_compose_project,
        sync_state_with_container_and_compose_runtime, write_reused_state_for_container,
        write_state_file,
    };

    #[derive(Debug, Clone, Copy)]
    enum LifecycleStageFixture {
        Pending,
        Completed,
    }

    #[derive(Debug, Clone, Copy)]
    struct LifecycleStateFixture {
        on_create: LifecycleStageFixture,
        update_content: LifecycleStageFixture,
        post_create: LifecycleStageFixture,
    }

    use LifecycleStageFixture::{Completed, Pending};

    const fn lifecycle_state(fixture: LifecycleStateFixture) -> LifecycleState {
        LifecycleState {
            on_create: OnCreateLifecycleState {
                completed: stage_command_completed(fixture.on_create),
                after_completed: stage_after_completed(fixture.on_create),
            },
            update_content: UpdateContentLifecycleState {
                completed: stage_command_completed(fixture.update_content),
                after_completed: stage_after_completed(fixture.update_content),
            },
            post_create: PostCreateLifecycleState {
                completed: stage_command_completed(fixture.post_create),
                after_completed: stage_after_completed(fixture.post_create),
            },
        }
    }

    const fn stage_command_completed(stage: LifecycleStageFixture) -> bool {
        matches!(stage, LifecycleStageFixture::Completed)
    }

    const fn stage_after_completed(stage: LifecycleStageFixture) -> bool {
        matches!(stage, LifecycleStageFixture::Completed)
    }

    #[test]
    fn state_file_lives_under_workspace_state_directory() {
        assert_eq!(
            state_file_path(Path::new("/tmp/decune-state")),
            Path::new("/tmp/decune-state/state.toml")
        );
    }

    #[test]
    fn remove_state_runtime_dirs_removes_existing_directories_and_ignores_missing_paths() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        let runtime_dir = temp.path().join("runtime");
        fs::create_dir_all(&state_dir).unwrap();
        fs::create_dir_all(&runtime_dir).unwrap();
        fs::write(state_dir.join("state.toml"), "version = 1\n").unwrap();
        fs::write(runtime_dir.join("socket"), "").unwrap();
        let auth = crate::workspace::host_credentials_dir(&runtime_dir);
        fs::create_dir_all(&auth).unwrap();
        fs::write(auth.join("github-token"), "").unwrap();

        remove_state_runtime_dirs(Some(&state_dir), &runtime_dir).unwrap();
        remove_state_runtime_dirs(Some(&state_dir), &runtime_dir).unwrap();

        assert!(!state_dir.exists());
        assert!(!runtime_dir.exists());
        assert!(!auth.exists());
    }

    #[test]
    fn state_write_is_atomic_toml_and_leaves_no_temporary_file() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        let state = sync_state_with_container(
            &state_dir,
            Path::new("/workspace/project"),
            StateContainerSnapshot {
                host: None,
                ssh_agent_identity: None,
                container_id: "container-a".to_owned(),
                image: "decune/project:hash-a".to_owned(),
                config_hash: "hash-a".to_owned(),
                config_file: Some("/workspace/custom/devcontainer.json".to_owned()),
                mode: WorkspaceModeSnapshot::Dockerfile,
            },
            LifecycleState::default(),
        )
        .unwrap();

        write_state_file(&state_dir, &state).unwrap();

        let state_file = state_file_path(&state_dir);
        let content = fs::read_to_string(&state_file).unwrap();
        assert!(content.contains("version = 1"));
        assert!(content.contains("mode = \"dockerfile\""));
        assert!(content.contains("container_id = \"container-a\""));
        assert!(content.contains("config_file = \"/workspace/custom/devcontainer.json\""));
        assert!(!content.contains("last_used_at"));
        assert_eq!(load_state_file(&state_dir).unwrap(), Some(state));
        let temp_files = fs::read_dir(&state_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp."))
            .count();
        assert_eq!(temp_files, 0);
    }

    #[test]
    fn state_can_persist_compose_project_name_without_requiring_it_in_legacy_files() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        let state = sync_state_with_container_and_compose_project(
            &state_dir,
            Path::new("/workspace/project"),
            StateContainerSnapshot {
                host: None,
                ssh_agent_identity: None,
                container_id: "container-a".to_owned(),
                image: "decune/project:hash-a".to_owned(),
                config_hash: "hash-a".to_owned(),
                config_file: Some("/workspace/.devcontainer/devcontainer.json".to_owned()),
                mode: WorkspaceModeSnapshot::Compose,
            },
            Some("decune-project-abc123".to_owned()),
            LifecycleState::default(),
        )
        .unwrap();

        let state_file = state_file_path(&state_dir);
        let content = fs::read_to_string(&state_file).unwrap();
        assert!(content.contains("compose_project_name = \"decune-project-abc123\""));
        assert_eq!(
            load_state_file(&state_dir)
                .unwrap()
                .and_then(|state| state.compose_project_name),
            Some("decune-project-abc123".to_owned())
        );

        let legacy = content
            .lines()
            .filter(|line| !line.starts_with("compose_project_name = "))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&state_file, legacy).unwrap();

        let legacy_state = load_state_file(&state_dir).unwrap().unwrap();
        assert_eq!(legacy_state.compose_project_name, None);
        assert!(legacy_state.external_volumes.is_empty());
        assert_eq!(legacy_state.container_id, state.container_id);
    }

    #[test]
    fn state_mode_defaults_to_unknown_when_missing_from_existing_state() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        let state = sync_state_with_container(
            &state_dir,
            Path::new("/workspace/project"),
            StateContainerSnapshot {
                host: None,
                ssh_agent_identity: None,
                container_id: "container-a".to_owned(),
                image: "alpine:3.20".to_owned(),
                config_hash: "hash-a".to_owned(),
                config_file: None,
                mode: WorkspaceModeSnapshot::Image,
            },
            LifecycleState::default(),
        )
        .unwrap();
        let path = state_file_path(&state_dir);
        let content = fs::read_to_string(&path).unwrap();
        let legacy = content
            .lines()
            .filter(|line| !line.starts_with("mode = "))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&path, legacy).unwrap();

        let existing = load_state_file(&state_dir).unwrap().unwrap();

        assert_eq!(existing.mode, WorkspaceModeSnapshot::Unknown);
        assert_eq!(existing.container_id, state.container_id);
    }

    #[test]
    fn state_can_persist_published_port_runtime_state_without_requiring_it_in_legacy_files() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        let published_ports = vec![
            published_port_state(
                "app",
                0,
                PublishedPortEndpointState {
                    ip_kind: PublishedPortHostIpKind::Omitted,
                    ip_value: None,
                    host_port: 3000,
                },
                PublishedPortEndpointState {
                    ip_kind: PublishedPortHostIpKind::Omitted,
                    ip_value: None,
                    host_port: 3001,
                },
                vec![
                    PublishedPortActualBinding {
                        host_ip: "0.0.0.0".to_owned(),
                        host_port: 3001,
                    },
                    PublishedPortActualBinding {
                        host_ip: "::".to_owned(),
                        host_port: 3001,
                    },
                ],
                true,
            ),
            published_port_state(
                "db",
                1,
                PublishedPortEndpointState {
                    ip_kind: PublishedPortHostIpKind::Explicit,
                    ip_value: Some("0.0.0.0".to_owned()),
                    host_port: 5432,
                },
                PublishedPortEndpointState {
                    ip_kind: PublishedPortHostIpKind::Explicit,
                    ip_value: Some("0.0.0.0".to_owned()),
                    host_port: 5432,
                },
                Vec::new(),
                false,
            ),
        ];
        let state = sync_state_with_container_and_compose_runtime(
            &state_dir,
            Path::new("/workspace/project"),
            StateContainerSnapshot {
                host: None,
                ssh_agent_identity: None,
                container_id: "container-a".to_owned(),
                image: "decune/project:hash-a".to_owned(),
                config_hash: "hash-a".to_owned(),
                config_file: Some("/workspace/.devcontainer/devcontainer.json".to_owned()),
                mode: WorkspaceModeSnapshot::Compose,
            },
            Some("decune-project-abc123".to_owned()),
            ComposeRuntimeState {
                published_ports: published_ports.clone(),
                ..ComposeRuntimeState::default()
            },
            LifecycleState::default(),
        )
        .unwrap();

        let content = fs::read_to_string(state_file_path(&state_dir)).unwrap();
        assert!(content.contains("[[published_ports]]"));
        assert!(content.contains("host_ip_kind = \"omitted\""));
        assert!(content.contains("host_ip_kind = \"explicit\""));
        assert!(content.contains("host_ip_value = \"0.0.0.0\""));
        assert_eq!(state.published_ports, published_ports);
        assert_eq!(
            load_state_file(&state_dir)
                .unwrap()
                .unwrap()
                .published_ports,
            published_ports
        );

        let legacy = content
            .lines()
            .take_while(|line| *line != "[[published_ports]]")
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(state_file_path(&state_dir), legacy).unwrap();

        let legacy_state = load_state_file(&state_dir).unwrap().unwrap();
        assert_eq!(legacy_state.published_ports, Vec::new());
    }

    #[test]
    fn state_can_read_files_without_last_used_at() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();
        fs::write(
            state_file_path(&state_dir),
            r#"
version = 1
workspace = "/workspace/project"
container_id = "container-a"
image = "decune/project:hash-a"
config_hash = "hash-a"
created_at = "unix:1"
last_started_at = "unix:2"
"#,
        )
        .unwrap();

        let state = load_state_file(&state_dir).unwrap().unwrap();

        assert_eq!(state.last_used_at, None);
        assert_eq!(state.created_at, "unix:1");
        assert_eq!(state.last_started_at, "unix:2");
    }

    #[test]
    fn mark_state_used_records_last_used_at_and_preserves_existing_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        let mut state = sync_state_with_container_and_compose_project(
            &state_dir,
            Path::new("/workspace/project"),
            StateContainerSnapshot {
                host: None,
                ssh_agent_identity: None,
                container_id: "container-a".to_owned(),
                image: "decune/project:hash-a".to_owned(),
                config_hash: "hash-a".to_owned(),
                config_file: Some("/workspace/.devcontainer/devcontainer.json".to_owned()),
                mode: WorkspaceModeSnapshot::Compose,
            },
            Some("decune-project-abc123".to_owned()),
            lifecycle_state(LifecycleStateFixture {
                on_create: Completed,
                update_content: Pending,
                post_create: Pending,
            }),
        )
        .unwrap();
        let before = state.clone();

        mark_state_used(&state_dir, &mut state).unwrap();

        let content = fs::read_to_string(state_file_path(&state_dir)).unwrap();
        assert!(content.contains("last_used_at = \"unix:"));
        let loaded = load_state_file(&state_dir).unwrap().unwrap();
        assert!(
            loaded
                .last_used_at
                .as_deref()
                .is_some_and(|value| value.starts_with("unix:"))
        );
        assert_eq!(loaded.created_at, before.created_at);
        assert_eq!(loaded.last_started_at, before.last_started_at);
        assert_eq!(loaded.lifecycle, before.lifecycle);
        assert_eq!(loaded.compose_project_name, before.compose_project_name);
    }

    #[test]
    fn reused_state_preserves_last_used_at_and_controls_last_started_at() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        let mut existing = sync_state_with_container_and_compose_project(
            &state_dir,
            Path::new("/workspace/project"),
            StateContainerSnapshot {
                host: None,
                ssh_agent_identity: None,
                container_id: "container-a".to_owned(),
                image: "decune/project:hash-a".to_owned(),
                config_hash: "hash-a".to_owned(),
                config_file: None,
                mode: WorkspaceModeSnapshot::Compose,
            },
            Some("decune-project-abc123".to_owned()),
            LifecycleState::all_completed(),
        )
        .unwrap();
        existing.created_at = "unix:10".to_owned();
        existing.last_started_at = "unix:20".to_owned();
        existing.last_used_at = Some("unix:30".to_owned());
        existing.mode = WorkspaceModeSnapshot::Unknown;
        write_state_file(&state_dir, &existing).unwrap();

        let running_reuse = write_reused_state_for_container(
            &state_dir,
            Path::new("/workspace/project"),
            StateContainerSnapshot {
                host: None,
                ssh_agent_identity: None,
                container_id: "container-a".to_owned(),
                image: "decune/project:hash-a".to_owned(),
                config_hash: "hash-a".to_owned(),
                config_file: None,
                mode: WorkspaceModeSnapshot::Compose,
            },
            Some("decune-project-abc123".to_owned()),
            &existing,
            false,
        )
        .unwrap();
        assert_eq!(running_reuse.created_at, "unix:10");
        assert_eq!(running_reuse.last_started_at, "unix:20");
        assert_eq!(running_reuse.last_used_at.as_deref(), Some("unix:30"));
        assert_eq!(running_reuse.lifecycle, LifecycleState::all_completed());
        assert_eq!(running_reuse.mode, WorkspaceModeSnapshot::Compose);

        let started_reuse = write_reused_state_for_container(
            &state_dir,
            Path::new("/workspace/project"),
            StateContainerSnapshot {
                host: None,
                ssh_agent_identity: None,
                container_id: "container-a".to_owned(),
                image: "decune/project:hash-a".to_owned(),
                config_hash: "hash-a".to_owned(),
                config_file: None,
                mode: WorkspaceModeSnapshot::Compose,
            },
            Some("decune-project-abc123".to_owned()),
            &existing,
            true,
        )
        .unwrap();
        assert_eq!(started_reuse.created_at, "unix:10");
        assert_ne!(started_reuse.last_started_at, "unix:20");
        assert_eq!(started_reuse.last_used_at.as_deref(), Some("unix:30"));
        assert_eq!(started_reuse.lifecycle, LifecycleState::all_completed());
    }

    #[test]
    fn missing_state_is_regenerated_from_docker_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");

        let state = sync_state_with_container(
            &state_dir,
            Path::new("/workspace/project"),
            StateContainerSnapshot {
                host: None,
                ssh_agent_identity: None,
                container_id: "container-a".to_owned(),
                image: "decune/project:hash-a".to_owned(),
                config_hash: "hash-a".to_owned(),
                config_file: None,
                mode: WorkspaceModeSnapshot::Image,
            },
            LifecycleState::all_completed(),
        )
        .unwrap();

        assert_eq!(state.container_id, "container-a");
        assert_eq!(state.config_hash, "hash-a");
        assert!(state.lifecycle.on_create.completed);
        assert_eq!(load_state_file(&state_dir).unwrap(), Some(state));
    }

    #[test]
    fn stale_state_is_repaired_with_docker_snapshot_and_preserves_matching_lifecycle() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        let mut existing = sync_state_with_container(
            &state_dir,
            Path::new("/workspace/project"),
            StateContainerSnapshot {
                host: None,
                ssh_agent_identity: None,
                container_id: "container-a".to_owned(),
                image: "decune/project:hash-a".to_owned(),
                config_hash: "hash-a".to_owned(),
                config_file: None,
                mode: WorkspaceModeSnapshot::Image,
            },
            lifecycle_state(LifecycleStateFixture {
                on_create: Completed,
                update_content: Completed,
                post_create: Pending,
            }),
        )
        .unwrap();
        existing.container_id = "stale-container".to_owned();
        write_state_file(&state_dir, &existing).unwrap();

        let repaired = sync_state_with_container(
            &state_dir,
            Path::new("/workspace/project"),
            StateContainerSnapshot {
                host: None,
                ssh_agent_identity: None,
                container_id: "container-a".to_owned(),
                image: "decune/project:hash-a".to_owned(),
                config_hash: "hash-a".to_owned(),
                config_file: None,
                mode: WorkspaceModeSnapshot::Image,
            },
            LifecycleState::all_completed(),
        )
        .unwrap();

        assert_eq!(repaired.container_id, "container-a");
        assert_eq!(repaired.lifecycle, LifecycleState::all_completed());
        assert_eq!(load_state_file(&state_dir).unwrap(), Some(repaired));
    }

    #[test]
    fn corrupt_state_without_docker_repair_reports_state_path() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();
        let state_file = state_file_path(&state_dir);
        fs::write(&state_file, "version = [").unwrap();

        let error = reconcile_state_without_container(&state_dir).unwrap_err();

        assert!(
            error
                .to_string()
                .contains(&state_file.display().to_string())
        );
        assert!(state_file.exists());
    }

    #[test]
    fn corrupt_state_is_repaired_when_docker_snapshot_is_available() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();
        let state_file = state_file_path(&state_dir);
        fs::write(&state_file, "version = [").unwrap();

        let repaired = sync_state_with_container(
            &state_dir,
            Path::new("/workspace/project"),
            StateContainerSnapshot {
                host: None,
                ssh_agent_identity: None,
                container_id: "container-a".to_owned(),
                image: "decune/project:hash-a".to_owned(),
                config_hash: "hash-a".to_owned(),
                config_file: None,
                mode: WorkspaceModeSnapshot::Image,
            },
            LifecycleState::all_completed(),
        )
        .unwrap();

        assert_eq!(repaired.container_id, "container-a");
        assert_eq!(load_state_file(&state_dir).unwrap(), Some(repaired));
    }

    fn image_snapshot(container_id: &str, config_hash: &str) -> StateContainerSnapshot {
        StateContainerSnapshot {
            host: None,
            ssh_agent_identity: None,
            container_id: container_id.to_owned(),
            image: "decune/project:hash-a".to_owned(),
            config_hash: config_hash.to_owned(),
            config_file: None,
            mode: WorkspaceModeSnapshot::Image,
        }
    }

    fn exec_context(container_id: &str) -> ExecContextState {
        ExecContextState {
            container_id: container_id.to_owned(),
            remote_user: "1000:1000".to_owned(),
            remote_user_home: Some("/home/vscode".to_owned()),
            remote_user_shell: None,
            shell_override: None,
            shutdown_action: None,
            config_changed: false,
            workspace_folder: "/workspaces/project".to_owned(),
            user_env_probe: UserEnvProbeSnapshot::LoginInteractiveShell,
            sensitive_container_env_keys: vec!["NPM_TOKEN".to_owned()],
            remote_env: BTreeMap::from([("TOKEN".to_owned(), "${localEnv:TOKEN}".to_owned())]),
        }
    }

    // A state file written without an exec context, as by versions before `decune exec`,
    // reads as having no exec context.
    #[test]
    fn state_without_exec_context_reads_as_missing_exec_context() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();
        fs::write(
            state_file_path(&state_dir),
            r#"
version = 1
workspace = "/workspace/project"
container_id = "container-a"
image = "decune/project:hash-a"
config_hash = "hash-a"
created_at = "unix:1"
last_started_at = "unix:2"
last_used_at = "unix:3"
"#,
        )
        .unwrap();

        let state = load_state_file(&state_dir).unwrap().unwrap();

        assert_eq!(state.exec_context, None);
    }

    // An exec context round-trips through the state file, and the file is readable only by
    // its owner.
    #[test]
    fn exec_context_round_trips_through_owner_only_state_file() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        let mut state = sync_state_with_container(
            &state_dir,
            Path::new("/workspace/project"),
            image_snapshot("container-a", "hash-a"),
            LifecycleState::all_completed(),
        )
        .unwrap();
        state.exec_context = Some(exec_context("container-a"));

        mark_state_used(&state_dir, &mut state).unwrap();

        assert_eq!(load_state_file(&state_dir).unwrap(), Some(state));
        let mode = fs::metadata(state_file_path(&state_dir))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // Rewriting the state for the same container and reuse hash keeps the exec context, so a
    // failed lifecycle command in a later `up` of the same container leaves `exec` usable.
    #[test]
    fn state_sync_for_same_container_keeps_exec_context() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        let mut existing = sync_state_with_container(
            &state_dir,
            Path::new("/workspace/project"),
            image_snapshot("container-a", "hash-a"),
            LifecycleState::all_completed(),
        )
        .unwrap();
        existing.exec_context = Some(exec_context("container-a"));
        write_state_file(&state_dir, &existing).unwrap();

        let synced = sync_state_with_container(
            &state_dir,
            Path::new("/workspace/project"),
            image_snapshot("container-a", "hash-a"),
            LifecycleState::default(),
        )
        .unwrap();
        let reused = write_reused_state_for_container(
            &state_dir,
            Path::new("/workspace/project"),
            image_snapshot("container-a", "hash-a"),
            None,
            &existing,
            true,
        )
        .unwrap();

        assert_eq!(synced.exec_context, Some(exec_context("container-a")));
        assert_eq!(reused.exec_context, Some(exec_context("container-a")));
        assert_eq!(
            load_state_file(&state_dir).unwrap().unwrap().exec_context,
            Some(exec_context("container-a"))
        );
    }

    // Rewriting the state for another container or reuse hash drops the exec context, which
    // belongs to the old container.
    #[test]
    fn state_sync_for_other_container_drops_exec_context() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        let mut existing = sync_state_with_container(
            &state_dir,
            Path::new("/workspace/project"),
            image_snapshot("container-a", "hash-a"),
            LifecycleState::all_completed(),
        )
        .unwrap();
        existing.exec_context = Some(exec_context("container-a"));
        write_state_file(&state_dir, &existing).unwrap();

        for snapshot in [
            image_snapshot("container-b", "hash-a"),
            image_snapshot("container-a", "hash-b"),
        ] {
            write_state_file(&state_dir, &existing).unwrap();

            let synced = sync_state_with_container(
                &state_dir,
                Path::new("/workspace/project"),
                snapshot.clone(),
                LifecycleState::default(),
            )
            .unwrap();

            assert_eq!(synced.exec_context, None, "snapshot: {snapshot:?}");
        }
    }

    // A state whose own container ID matches but whose exec context names another container
    // does not carry that exec context over.
    #[test]
    fn reused_state_drops_exec_context_of_another_container() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        let mut existing = sync_state_with_container(
            &state_dir,
            Path::new("/workspace/project"),
            image_snapshot("container-a", "hash-a"),
            LifecycleState::all_completed(),
        )
        .unwrap();
        existing.exec_context = Some(exec_context("container-old"));
        write_state_file(&state_dir, &existing).unwrap();

        let synced = sync_state_with_container(
            &state_dir,
            Path::new("/workspace/project"),
            image_snapshot("container-a", "hash-a"),
            LifecycleState::default(),
        )
        .unwrap();
        let reused = write_reused_state_for_container(
            &state_dir,
            Path::new("/workspace/project"),
            image_snapshot("container-a", "hash-a"),
            None,
            &existing,
            false,
        )
        .unwrap();

        assert_eq!(synced.exec_context, None);
        assert_eq!(reused.exec_context, None);
    }

    fn published_port_state(
        service: &str,
        port_entry_index: usize,
        requested: PublishedPortEndpointState,
        planned: PublishedPortEndpointState,
        actual_bindings: Vec<PublishedPortActualBinding>,
        relocated: bool,
    ) -> PublishedPortRuntimeState {
        PublishedPortRuntimeState {
            source: PublishedPortSource::Compose,
            kind: PublishedPortRuntimeType::Published,
            service: service.to_owned(),
            port_entry_index,
            target: PublishedPortTarget {
                port: 3000,
                protocol: "tcp".to_owned(),
            },
            requested,
            planned,
            actual_bindings,
            relocated,
        }
    }

    #[test]
    fn stale_state_without_docker_container_is_removed() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        let state = sync_state_with_container(
            &state_dir,
            Path::new("/workspace/project"),
            StateContainerSnapshot {
                host: None,
                ssh_agent_identity: None,
                container_id: "container-a".to_owned(),
                image: "decune/project:hash-a".to_owned(),
                config_hash: "hash-a".to_owned(),
                config_file: None,
                mode: WorkspaceModeSnapshot::Image,
            },
            LifecycleState::default(),
        )
        .unwrap();
        write_state_file(&state_dir, &state).unwrap();

        reconcile_state_without_container(&state_dir).unwrap();

        assert!(!state_file_path(&state_dir).exists());
    }
}
