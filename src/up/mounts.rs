use std::{collections::BTreeMap, path::Path};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::{
    config::{
        MountBindOptionsHashInput, MountHashInput, MountVolumeDriverConfigHashInput,
        MountVolumeOptionsHashInput,
        hash::DotfileHashInput,
        layer::LayerDevcontainerMount,
        resolved::{ResolvedConfig, ResolvedDevcontainerSource},
        types::MountType,
        variables::expand_variables,
    },
    docker::{
        dotfiles::{DotfileSkeletonPlan, dotfile_mount_plan, materialize_dotfile_skeletons},
        mounts::{
            DockerMountSpec, MountBindOptions, MountVolumeOptions, config_mount_plan,
            creates_bind_source, materialize_bind_source_dirs, normalize_container_path,
            reject_workspace_target, workspace_mount_spec as devcontainer_workspace_mount_spec,
        },
    },
    workspace::Workspace,
};

use super::{MountResolution, UpPlan, WorkspaceLocation};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::up) enum WorkspaceLocationValidation {
    Preliminary,
    ConfigResolved,
    RuntimeResolved,
}

impl WorkspaceLocationValidation {
    const fn require_explicit_workspace_folder(self) -> bool {
        matches!(self, Self::ConfigResolved | Self::RuntimeResolved)
    }

    const fn validate_workspace_folder_under_mount(self) -> bool {
        matches!(self, Self::RuntimeResolved)
    }
}

pub(crate) fn default_workspace_folder(workspace: &Workspace) -> String {
    format!("/workspaces/{}", workspace.basename())
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(in crate::up) struct WorkspaceMountPlan {
    pub(in crate::up) mounts: Vec<DockerMountSpec>,
    pub(in crate::up) bind_source_dirs: Vec<String>,
    pub(in crate::up) dotfile_skeletons: Vec<DotfileSkeletonPlan>,
    pub(in crate::up) dotfile_hash_inputs: BTreeMap<String, DotfileHashInput>,
}

pub(in crate::up) fn workspace_mount_plan_from_resolved(
    workspace_mount: DockerMountSpec,
    workspace_root: &Path,
    config: &ResolvedConfig,
    variables: &crate::config::variables::VariableContext,
    mount_resolution: MountResolution,
    state_root: &Path,
    compose_volumes: &[Value],
) -> Result<WorkspaceMountPlan> {
    let compose = matches!(
        config.devcontainer.source,
        Some(ResolvedDevcontainerSource::Compose(_))
    );
    let mut plan = WorkspaceMountPlan::default();
    if !compose {
        plan.mounts.push(workspace_mount);
    }
    if !mount_resolution.resolves_config_mounts() {
        return Ok(plan);
    }

    let protected_targets = if compose {
        compose_workspace_targets(compose_volumes, workspace_root)
    } else {
        vec![plan.mounts[0].target.clone()]
    };
    let dotfiles = dotfile_mount_plan(config, workspace_root, variables, state_root)?;
    for mount in &dotfiles.mounts {
        reject_workspace_target(&mount.target, &protected_targets)?;
    }

    let config_mounts = config_mount_plan(config, workspace_root, variables, &protected_targets)?;
    plan.bind_source_dirs = config_mounts.bind_source_dirs;
    if !compose
        && creates_bind_source(plan.mounts[0].bind_options.as_ref())
        && let Some(source) = &plan.mounts[0].source
    {
        plan.bind_source_dirs.push(source.clone());
    }
    plan.mounts.extend(config_mounts.mounts);
    plan.mounts.extend(dotfiles.mounts);
    plan.dotfile_skeletons = dotfiles.skeletons;
    plan.dotfile_hash_inputs = dotfiles.hash_inputs;
    Ok(plan)
}

pub(in crate::up) fn materialize_mounts(plan: &UpPlan) -> Result<()> {
    materialize_bind_source_dirs(&plan.bind_source_dirs)?;
    materialize_dotfile_skeletons(&plan.dotfile_skeletons)
}

fn compose_workspace_targets(volumes: &[Value], workspace_root: &Path) -> Vec<String> {
    volumes
        .iter()
        .filter(|volume| volume["type"].as_str() == Some("bind"))
        .filter_map(|volume| {
            let source = Path::new(volume["source"].as_str()?);
            let target = volume["target"].as_str()?;
            (source == workspace_root
                || source
                    .canonicalize()
                    .is_ok_and(|resolved| resolved == workspace_root))
            .then(|| normalize_container_path(target))
        })
        .collect()
}

pub(super) fn resolve_workspace_location<F>(
    workspace: &Workspace,
    config: &ResolvedConfig,
    validation: WorkspaceLocationValidation,
    variables_for_workspace_folder: F,
) -> Result<WorkspaceLocation>
where
    F: Fn(&str) -> crate::config::variables::VariableContext,
{
    let default_folder = default_workspace_folder(workspace);
    let explicit_workspace_folder = config.devcontainer.workspace_folder.as_deref();
    if config.devcontainer.workspace_mount.is_some()
        && explicit_workspace_folder.is_none()
        && validation.require_explicit_workspace_folder()
    {
        bail!("workspaceFolder is required when workspaceMount is specified");
    }

    let pre_variables = variables_for_workspace_folder(&default_folder);
    let workspace_folder = match explicit_workspace_folder {
        Some(workspace_folder) => {
            let expanded_workspace_folder = expand_variables(workspace_folder, &pre_variables)
                .context("Failed to expand workspaceFolder")?;
            validate_workspace_folder(&expanded_workspace_folder)?
        }
        None => validate_workspace_folder(&default_folder)?,
    };
    let variables = variables_for_workspace_folder(&workspace_folder);
    let workspace_mount = workspace_mount_spec(workspace, config, &variables)?;
    let workspace_folder = if explicit_workspace_folder.is_some() {
        workspace_folder
    } else {
        workspace_mount.target.clone()
    };

    if config.devcontainer.workspace_mount.is_some()
        && validation.validate_workspace_folder_under_mount()
    {
        validate_workspace_folder_under_mount(&workspace_folder, &workspace_mount.target)?;
    }

    Ok(WorkspaceLocation {
        workspace_folder,
        workspace_mount,
    })
}

fn validate_workspace_folder(workspace_folder: &str) -> Result<String> {
    if !workspace_folder.starts_with('/') {
        bail!("workspaceFolder must be an absolute container path: {workspace_folder}");
    }

    Ok(normalize_container_path(workspace_folder))
}

fn validate_workspace_folder_under_mount(
    workspace_folder: &str,
    workspace_mount_target: &str,
) -> Result<()> {
    let workspace_folder = normalize_container_path(workspace_folder);
    let workspace_mount_target = normalize_container_path(workspace_mount_target);

    if workspace_mount_target == "/"
        || workspace_folder == workspace_mount_target
        || workspace_folder.starts_with(&format!("{workspace_mount_target}/"))
    {
        return Ok(());
    }

    bail!(
        "workspaceFolder must be under the workspaceMount target: workspaceFolder={workspace_folder}, workspaceMount target={workspace_mount_target}"
    );
}

fn workspace_mount_spec(
    workspace: &Workspace,
    config: &ResolvedConfig,
    variables: &crate::config::variables::VariableContext,
) -> Result<DockerMountSpec> {
    if let Some(workspace_mount) = &config.devcontainer.workspace_mount {
        return devcontainer_workspace_mount_spec(
            &LayerDevcontainerMount::String(workspace_mount.clone()),
            workspace.root(),
            variables,
        )
        .context("Failed to resolve workspaceMount");
    }

    Ok(DockerMountSpec {
        source: Some(workspace.root().display().to_string()),
        target: default_workspace_folder(workspace),
        mount_type: MountType::Bind,
        read_only: false,
        consistency: None,
        bind_options: None,
        volume_options: None,
    })
}

pub(crate) fn mount_hash_inputs(mounts: &[DockerMountSpec]) -> Vec<MountHashInput> {
    mounts
        .iter()
        .map(|mount| MountHashInput {
            source: mount.source.clone(),
            target: mount.target.clone(),
            mount_type: mount.mount_type,
            read_only: mount.read_only,
            consistency: mount.consistency.clone(),
            bind_options: mount.bind_options.as_ref().map(bind_options_hash_input),
            volume_options: mount.volume_options.as_ref().map(volume_options_hash_input),
        })
        .collect()
}

fn bind_options_hash_input(options: &MountBindOptions) -> MountBindOptionsHashInput {
    MountBindOptionsHashInput {
        propagation: options.propagation.map(|value| value.to_string()),
        non_recursive: options.non_recursive,
        create_mountpoint: options.create_mountpoint,
        read_only_non_recursive: options.read_only_non_recursive,
        read_only_force_recursive: options.read_only_force_recursive,
    }
}

fn volume_options_hash_input(options: &MountVolumeOptions) -> MountVolumeOptionsHashInput {
    MountVolumeOptionsHashInput {
        no_copy: options.no_copy,
        labels: options
            .labels
            .clone()
            .map(|labels| labels.into_iter().collect()),
        driver_config: options.driver_config.as_ref().map(|driver_config| {
            MountVolumeDriverConfigHashInput {
                name: driver_config.name.clone(),
                options: driver_config
                    .options
                    .clone()
                    .map(|options| options.into_iter().collect()),
            }
        }),
        subpath: options.subpath.clone(),
    }
}

pub(super) fn static_mount_variable_context(
    workspace: &Workspace,
    workspace_folder: &str,
    config: &ResolvedConfig,
) -> crate::config::variables::VariableContext {
    let remote_user = config
        .devcontainer
        .remote_user
        .clone()
        .or_else(|| config.devcontainer.container_user.clone())
        .unwrap_or_else(|| "root".to_owned());

    mount_variable_context(
        workspace,
        workspace_folder,
        remote_user,
        Some("/root".to_owned()),
    )
}

pub(crate) fn mount_variable_context(
    workspace: &Workspace,
    workspace_folder: &str,
    remote_user: String,
    remote_user_home: Option<String>,
) -> crate::config::variables::VariableContext {
    crate::config::variables::VariableContext::new(crate::config::variables::VariableContextInput {
        local_workspace_folder: workspace.root().to_path_buf(),
        local_workspace_folder_basename: workspace.basename().to_owned(),
        container_workspace_folder: workspace_folder.to_owned(),
        container_workspace_folder_basename: container_workspace_folder_basename(
            workspace_folder,
            workspace,
        ),
        devcontainer_id: workspace.id().to_owned(),
        uid: current_uid(),
        gid: current_gid(),
        remote_user,
        remote_user_home,
    })
}

fn container_workspace_folder_basename(workspace_folder: &str, workspace: &Workspace) -> String {
    Path::new(workspace_folder)
        .file_name()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| workspace.basename())
        .to_owned()
}

#[cfg(unix)]
fn current_uid() -> u32 {
    // SAFETY: getuid has no preconditions, takes no pointers, and cannot fail.
    unsafe { libc::getuid() }
}

#[cfg(not(unix))]
fn current_uid() -> u32 {
    0
}

#[cfg(unix)]
fn current_gid() -> u32 {
    // SAFETY: getgid has no preconditions, takes no pointers, and cannot fail.
    unsafe { libc::getgid() }
}

#[cfg(not(unix))]
fn current_gid() -> u32 {
    0
}

#[cfg(test)]
mod tests {
    use super::{default_workspace_folder, mount_hash_inputs};
    use crate::{config::types::MountType, docker::mounts::DockerMountSpec, workspace::Workspace};

    #[test]
    fn default_workspace_folder_uses_real_workspace_basename() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("Project Name!");
        std::fs::create_dir_all(&root).unwrap();
        let workspace = Workspace::resolve(&root).unwrap();

        assert_eq!(
            default_workspace_folder(&workspace),
            "/workspaces/Project Name!"
        );
    }

    #[test]
    fn protects_all_primary_compose_bind_targets_sharing_workspace_root() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().canonicalize().unwrap();
        let service: crate::runtime::compose_cli::ComposeConfigService =
            serde_json::from_value(serde_json::json!({
                "volumes": [
                    {"type": "bind", "source": root.join("."), "target": "/code/."},
                    {"type": "bind", "source": root, "target": "/alternate//workspace"},
                    {"type": "bind", "source": root.join("tools"), "target": "/tools"},
                    {"type": "volume", "source": "cache", "target": "/cache"}
                ]
            }))
            .unwrap();
        assert_eq!(
            super::compose_workspace_targets(&service.volumes, &root),
            ["/code", "/alternate/workspace"],
        );
    }

    #[test]
    fn mount_hash_inputs_preserve_resolved_mount_fields() {
        let mount = DockerMountSpec {
            source: Some("/host/project".to_owned()),
            target: "/workspaces/project".to_owned(),
            mount_type: MountType::Bind,
            read_only: true,
            consistency: Some("cached".to_owned()),
            bind_options: None,
            volume_options: None,
        };

        let input = mount_hash_inputs(&[mount]);

        assert_eq!(input.len(), 1);
        assert_eq!(input[0].source.as_deref(), Some("/host/project"));
        assert_eq!(input[0].target, "/workspaces/project");
        assert_eq!(input[0].mount_type, MountType::Bind);
        assert!(input[0].read_only);
        assert_eq!(input[0].consistency.as_deref(), Some("cached"));
    }
}
