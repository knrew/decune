use crate::{
    docker::{
        client::DockerClient,
        image::DockerImageInspect,
        mounts::{DockerMountSpec, normalize_container_path},
    },
    host::credentials::{
        DECUNE_RUNTIME_TARGET, GITHUB_CLI_CONFIG_TARGET, GITHUB_CLI_LEGACY_TOKEN_DIR_TARGET,
        GITHUB_CLI_TOKEN_TARGET, SSH_AGENT_SOCKET_TARGET,
    },
    state,
    workspace::Workspace,
};
use anyhow::{Context, Result, bail};

#[cfg(test)]
use crate::{config::types::MountType, docker::container::ContainerInspect};

use super::{ExistingContainerDecision, UpContainerSummary, UpMountSummary};

const DECUNE_MANAGED_RUNTIME_MOUNT_TARGETS: &[&str] = &[
    DECUNE_RUNTIME_TARGET,
    SSH_AGENT_SOCKET_TARGET,
    GITHUB_CLI_LEGACY_TOKEN_DIR_TARGET,
    GITHUB_CLI_TOKEN_TARGET,
    GITHUB_CLI_CONFIG_TARGET,
];

pub(super) const CONFIG_CHANGED_ERROR: &str =
    "Dev container configuration changed. Run decune rebuild to recreate it.";

pub(super) fn config_changed(container: &UpContainerSummary, expected_hash: &str) -> bool {
    existing_container_config_hash(container) != Some(expected_hash)
}

pub(crate) fn decide_existing_container(
    containers: &[UpContainerSummary],
    expected_config_hash: &str,
    required_mounts: &[DockerMountSpec],
    rebuild: bool,
) -> Result<ExistingContainerDecision> {
    if rebuild {
        return if containers.is_empty() {
            Ok(ExistingContainerDecision::Create)
        } else {
            Ok(ExistingContainerDecision::Recreate {
                containers: containers.to_vec(),
            })
        };
    }

    let Some(container) = containers.first() else {
        return Ok(ExistingContainerDecision::Create);
    };

    if config_changed(container, expected_config_hash) {
        bail!(CONFIG_CHANGED_ERROR);
    }

    if !container_matches_credential_mounts(container, required_mounts) {
        return Ok(ExistingContainerDecision::Recreate {
            containers: containers.to_vec(),
        });
    }

    if container.running {
        Ok(ExistingContainerDecision::ReuseRunning {
            id: container.id.clone(),
            name: container.name.clone(),
        })
    } else {
        Ok(ExistingContainerDecision::StartStopped {
            id: container.id.clone(),
            name: container.name.clone(),
        })
    }
}

pub(crate) fn container_matches_credential_mounts(
    container: &UpContainerSummary,
    required: &[DockerMountSpec],
) -> bool {
    credential_mounts_match(container.mounts.as_deref().unwrap_or_default(), required)
}

pub(crate) fn credential_mounts_match(
    existing: &[UpMountSummary],
    required: &[DockerMountSpec],
) -> bool {
    required.iter().all(|mount| {
        existing
            .iter()
            .any(|actual| mount_matches_required(actual, mount))
    }) && existing.iter().all(|actual| {
        let target = normalize_container_path(&actual.target);
        !DECUNE_MANAGED_RUNTIME_MOUNT_TARGETS.contains(&target.as_str())
            || required
                .iter()
                .any(|mount| mount_matches_required(actual, mount))
    })
}

fn mount_matches_required(existing: &UpMountSummary, required: &DockerMountSpec) -> bool {
    if normalize_container_path(&existing.target) != normalize_container_path(&required.target) {
        return false;
    }
    if existing.mount_type != required.mount_type {
        return false;
    }
    if existing.read_only != required.read_only {
        return false;
    }

    required
        .source
        .as_deref()
        .is_none_or(|required_source| existing.source.as_deref() == Some(required_source))
}

#[cfg(test)]
pub(crate) fn container_summary(container: ContainerInspect) -> Option<UpContainerSummary> {
    let id = container.id?;
    let name = container.name.map_or_else(
        || id.clone(),
        |name| name.trim_start_matches('/').to_owned(),
    );
    let config_hash = None;
    let config_file = container
        .config
        .as_ref()
        .and_then(|config| config.labels.as_ref())
        .and_then(|labels| labels.get("devcontainer.config_file"))
        .cloned();
    let mounts = container.mounts.map(|mounts| {
        mounts
            .into_iter()
            .filter_map(|mount| {
                let read_only = !mount.rw.unwrap_or(true);
                let mount_type = mount_type_from_summary(mount.typ.as_deref())?;
                mount.destination.map(|target| UpMountSummary {
                    source: mount.source,
                    target,
                    mount_type,
                    read_only,
                })
            })
            .collect()
    });
    let running = container
        .state
        .as_ref()
        .and_then(|state| state.running)
        .unwrap_or(false);

    Some(UpContainerSummary {
        id,
        name,
        image_id: container.image,
        config_hash,
        config_file,
        mounts,
        running,
    })
}

#[cfg(test)]
fn mount_type_from_summary(value: Option<&str>) -> Option<MountType> {
    match value {
        Some("bind") => Some(MountType::Bind),
        Some("volume") => Some(MountType::Volume),
        Some("tmpfs") => Some(MountType::Tmpfs),
        _ => None,
    }
}

pub(super) struct ExistingImage {
    pub(super) reference: String,
    pub(super) inspect: DockerImageInspect,
    pub(super) user: Option<ExistingImageUser>,
}

#[derive(Debug)]
pub(super) struct ExistingImageUser {
    pub(super) name: String,
    pub(super) home: Option<String>,
}

pub(super) async fn image_for_reuse(
    client: &DockerClient,
    workspace: &Workspace,
    container: &UpContainerSummary,
) -> Result<Option<ExistingImage>> {
    if let Some(id) = container
        .image_id
        .as_deref()
        .and_then(crate::text::non_empty_trimmed)
        && let Some(inspect) = client.cli().inspect_image_if_present(id).await?
    {
        return Ok(Some(ExistingImage {
            reference: id.to_owned(),
            inspect,
            user: None,
        }));
    }

    // The containerd image store can lose the original index digest when a tag moves.
    let config = client
        .cli()
        .inspect_container(&container.id)
        .await?
        .config
        .with_context(|| format!("Missing Docker config for container {}", container.id))?;
    let reference = config
        .image
        .filter(|image| !image.trim().is_empty())
        .with_context(|| {
            format!(
                "Missing Docker image reference for container {}",
                container.id
            )
        })?;
    let Some(inspect) = client
        .cli()
        .inspect_image_if_present(&reference)
        .await
        .with_context(|| {
            format!(
                "Failed to inspect image {reference} for existing container {}",
                container.id
            )
        })?
    else {
        return Ok(None);
    };
    let image_user = inspect
        .config
        .as_ref()
        .and_then(|image| image.user.as_deref());
    let user = if config.user.as_deref() == image_user {
        None
    } else {
        let container_user = config
            .user
            .as_deref()
            .and_then(crate::text::non_empty_trimmed)
            .unwrap_or("root");
        recorded_user(workspace, container)?.filter(|user| user.name == container_user)
    };
    Ok(Some(ExistingImage {
        reference,
        inspect,
        user,
    }))
}

pub(super) fn recorded_user(
    workspace: &Workspace,
    container: &UpContainerSummary,
) -> Result<Option<ExistingImageUser>> {
    Ok(state::load_state_file(workspace.paths().state_dir())?
        .filter(|saved| !config_changed(container, &saved.config_hash))
        .and_then(|saved| saved.exec_context)
        .filter(|context| context.container_id == container.id)
        .map(|context| ExistingImageUser {
            name: context.remote_user,
            home: context.remote_user_home,
        }))
}

pub(crate) fn existing_container_config_hash(container: &UpContainerSummary) -> Option<&str> {
    container
        .config_hash
        .as_deref()
        .filter(|config_hash| !config_hash.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::{resolved::HostPermissions, types::MountType},
        docker::container::{ContainerMount, ContainerState},
        host::credentials::{CredentialForwarding, SshAgentSocket},
        up::test_support::{mount_summary_with_type, mount_summary_with_type_and_read_only},
        up::{ExistingContainerDecision, UpContainerSummary, UpMountSummary},
    };

    #[test]
    fn existing_container_decision_creates_when_no_container_exists() {
        let decision = decide_existing_container(&[], "hash123", &[], false).unwrap();

        assert_eq!(decision, ExistingContainerDecision::Create);
    }

    #[test]
    fn existing_container_decision_reuses_running_container_with_matching_hash() {
        let container = UpContainerSummary {
            id: "container-id".to_owned(),
            name: "decune-project-abc123".to_owned(),
            image_id: None,
            config_hash: Some("hash123".to_owned()),
            config_file: None,
            mounts: Some(Vec::new()),
            running: true,
        };

        let decision = decide_existing_container(&[container], "hash123", &[], false).unwrap();

        assert_eq!(
            decision,
            ExistingContainerDecision::ReuseRunning {
                id: "container-id".to_owned(),
                name: "decune-project-abc123".to_owned(),
            }
        );
    }

    fn runtime_mounts(socket: Option<&str>, github: bool) -> Vec<DockerMountSpec> {
        let socket = socket.map_or(SshAgentSocket::Missing, |path| {
            SshAgentSocket::Available(path.into(), "identity".to_owned())
        });
        CredentialForwarding::resolve(
            HostPermissions {
                ssh_agent: crate::config::types::SshAgentMode::Auto,
                github_cli: github,
                ..Default::default()
            },
            socket,
        )
        .unwrap()
        .mount_plan(std::path::Path::new("/tmp"))
        .mounts()
    }

    fn runtime_container() -> UpContainerSummary {
        UpContainerSummary {
            id: "container-id".to_owned(),
            name: "decune-project-abc123".to_owned(),
            image_id: None,
            config_hash: Some("hash123".to_owned()),
            config_file: None,
            mounts: Some(vec![mount_summary_with_type(
                Some("/tmp"),
                DECUNE_RUNTIME_TARGET,
                MountType::Bind,
            )]),
            running: true,
        }
    }

    #[test]
    fn existing_container_decision_recreates_when_required_mount_missing() {
        let container = runtime_container();
        let required = runtime_mounts(Some("/tmp/socket"), false);
        assert_recreate(container, &required);
    }

    fn assert_recreate(container: UpContainerSummary, required: &[DockerMountSpec]) {
        let decision =
            decide_existing_container(std::slice::from_ref(&container), "hash123", required, false)
                .unwrap();
        assert_eq!(
            decision,
            ExistingContainerDecision::Recreate {
                containers: vec![container]
            }
        );
    }

    #[test]
    fn existing_container_decision_starts_stopped_container_with_matching_hash() {
        let container = UpContainerSummary {
            id: "container-id".to_owned(),
            name: "decune-project-abc123".to_owned(),
            image_id: None,
            config_hash: Some("hash123".to_owned()),
            config_file: None,
            mounts: Some(Vec::new()),
            running: false,
        };

        let decision = decide_existing_container(&[container], "hash123", &[], false).unwrap();

        assert_eq!(
            decision,
            ExistingContainerDecision::StartStopped {
                id: "container-id".to_owned(),
                name: "decune-project-abc123".to_owned()
            }
        );
    }
    #[test]
    fn existing_container_decision_checks_the_ssh_socket_source_and_removal() {
        let mut container = runtime_container();
        container
            .mounts
            .as_mut()
            .unwrap()
            .push(mount_summary_with_type(
                Some("/tmp/agent-a.sock"),
                SSH_AGENT_SOCKET_TARGET,
                MountType::Bind,
            ));
        assert!(container_matches_credential_mounts(
            &container,
            &runtime_mounts(Some("/tmp/agent-a.sock"), false)
        ));
        assert_recreate(
            container.clone(),
            &runtime_mounts(Some("/tmp/agent-b.sock"), false),
        );
        assert_recreate(container, &runtime_mounts(None, false));
    }

    #[test]
    fn existing_container_decision_requires_both_github_mounts_with_matching_access() {
        let mut container = runtime_container();
        let required = runtime_mounts(None, true);
        let token = mount_summary_with_type_and_read_only(
            Some("/tmp.auth/github-token"),
            GITHUB_CLI_TOKEN_TARGET,
            MountType::Bind,
            true,
        );
        let config = mount_summary_with_type(None, GITHUB_CLI_CONFIG_TARGET, MountType::Tmpfs);
        container
            .mounts
            .as_mut()
            .unwrap()
            .extend([token.clone(), config.clone()]);
        assert!(matches!(
            decide_existing_container(
                std::slice::from_ref(&container),
                "hash123",
                &required,
                false
            )
            .unwrap(),
            ExistingContainerDecision::ReuseRunning { .. }
        ));
        assert_recreate(container, &runtime_mounts(None, false));

        for mounts in [
            vec![token.clone()],
            vec![config.clone()],
            vec![
                UpMountSummary {
                    read_only: false,
                    ..token.clone()
                },
                config,
            ],
            vec![
                token,
                mount_summary_with_type(
                    Some("/tmp/gh-config"),
                    GITHUB_CLI_CONFIG_TARGET,
                    MountType::Bind,
                ),
            ],
        ] {
            let mut container = runtime_container();
            container.mounts.as_mut().unwrap().extend(mounts);
            assert_recreate(container, &required);
        }
    }

    #[test]
    fn existing_container_decision_recreates_when_legacy_github_mount_is_stale() {
        let mut container = runtime_container();
        container
            .mounts
            .as_mut()
            .unwrap()
            .push(mount_summary_with_type_and_read_only(
                Some("/tmp/gh-token"),
                GITHUB_CLI_LEGACY_TOKEN_DIR_TARGET,
                MountType::Bind,
                true,
            ));
        assert_recreate(container, &runtime_mounts(None, false));
    }

    #[test]
    fn container_summary_restores_read_only_from_docker_mount_rw() {
        let summary = container_summary(ContainerInspect {
            id: Some("container-id".to_owned()),
            name: Some("/decune-project-abc123".to_owned()),
            state: Some(ContainerState {
                running: Some(true),
                exit_code: None,
                pid: None,
                ..ContainerState::default()
            }),
            mounts: Some(vec![
                ContainerMount {
                    typ: Some("bind".to_owned()),
                    name: None,
                    source: Some("/tmp.auth/github-token".to_owned()),
                    destination: Some(GITHUB_CLI_TOKEN_TARGET.to_owned()),
                    rw: Some(false),
                },
                ContainerMount {
                    typ: Some("bind".to_owned()),
                    name: None,
                    source: Some("/tmp/agent.sock".to_owned()),
                    destination: Some(SSH_AGENT_SOCKET_TARGET.to_owned()),
                    rw: Some(true),
                },
            ]),
            ..ContainerInspect::default()
        })
        .unwrap();

        let mounts = summary.mounts.unwrap();
        assert!(mounts[0].read_only);
        assert!(!mounts[1].read_only);
    }
    #[test]
    fn existing_container_decision_rejects_changed_config_hash() {
        let container = UpContainerSummary {
            id: "container-id".to_owned(),
            name: "decune-project-abc123".to_owned(),
            image_id: None,
            config_hash: Some("old-hash".to_owned()),
            config_file: None,
            mounts: Some(Vec::new()),
            running: true,
        };

        let error = decide_existing_container(&[container], "new-hash", &[], false).unwrap_err();

        assert!(error.to_string().contains("Run decune rebuild"));
    }
    #[test]
    fn existing_container_decision_recreates_when_rebuild_is_requested() {
        let container = UpContainerSummary {
            id: "container-id".to_owned(),
            name: "decune-project-abc123".to_owned(),
            image_id: None,
            config_hash: Some("old-hash".to_owned()),
            config_file: None,
            mounts: Some(Vec::new()),
            running: true,
        };

        let decision =
            decide_existing_container(std::slice::from_ref(&container), "new-hash", &[], true)
                .unwrap();

        assert_eq!(
            decision,
            ExistingContainerDecision::Recreate {
                containers: vec![container]
            }
        );
    }
}
