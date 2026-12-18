use std::path::Path;

use anyhow::{Context, Result, ensure};

use super::{
    existing::{CONFIG_CHANGED_ERROR, container_matches_credential_mounts},
    prepare_feature_entrypoint_sentinel_runtime,
};
use crate::{
    config::{
        resolved::{HostPermissions, ResolvedDevcontainerSource},
        types::GitHttpsMode,
    },
    docker::client::DockerClient,
    docker::mounts::{DockerMountSpec, normalize_container_path},
    host::{
        container_cli::prepare_container_cli_artifact,
        container_tools::{ContainerTool, ContainerToolPlatform, remove_container_tool},
        credentials::{
            CredentialForwarding, CredentialMountPlan, cleanup_github_cli_token_file,
            clear_idle_github_cli_session, ensure_no_active_github_session,
            prepare_empty_github_token_mount, prepare_git_credential_runtime,
            remove_runtime_tokens,
        },
        forward::{
            ForwardRuntime, ServiceForwardRuntime, prepare_forward_runtime,
            prepare_service_forward_runtimes,
        },
    },
    state,
    up::{UpContainerSummary, UpPlan},
    workspace::Workspace,
};

pub(in crate::up) struct CredentialRuntime {
    _forward: ForwardRuntime,
    service_forward: Vec<ServiceForwardRuntime>,
    pub(super) required_mounts: Vec<DockerMountSpec>,
}

impl CredentialRuntime {
    pub(super) fn service_forward(&self) -> &[ServiceForwardRuntime] {
        &self.service_forward
    }
}

pub(super) fn add_credential_runtime_mounts(
    plan: UpPlan,
    runtime_dir: &Path,
    platform: ContainerToolPlatform,
) -> Result<(UpPlan, CredentialRuntime)> {
    let forwarding = CredentialForwarding::from_host(plan.config.host)?;
    prepare_runtime(plan, runtime_dir, platform, forwarding)
}

fn prepare_runtime(
    mut plan: UpPlan,
    runtime_dir: &Path,
    platform: ContainerToolPlatform,
    forwarding: CredentialForwarding,
) -> Result<(UpPlan, CredentialRuntime)> {
    let credentials = forwarding.mount_plan(runtime_dir);
    validate_reserved_env(&plan, &credentials)?;
    let required_mounts = credentials.mounts();
    plan.ssh_agent_identity = credentials.ssh_identity().map(str::to_owned);

    prepare_container_cli_artifact(plan.config.session.container_cli, platform, runtime_dir)?;
    if plan.config.host.github_cli {
        prepare_empty_github_token_mount(runtime_dir)?;
    }
    let forward = prepare_forward_runtime(&plan.forward_ports, runtime_dir, platform)?;
    let service_forward = prepare_service_forward_runtimes(
        &plan.forward_ports,
        primary_compose_service(&plan),
        runtime_dir,
        platform,
    )?;
    prepare_git_credential_runtime(plan.config.host, runtime_dir, platform)?;
    extend_runtime_mounts(&mut plan.mounts, &required_mounts)?;
    plan.config
        .devcontainer
        .container_env
        .extend(credentials.container_env());
    prepare_feature_entrypoint_sentinel_runtime(&plan, runtime_dir)?;

    Ok((
        plan,
        CredentialRuntime {
            _forward: forward,
            service_forward,
            required_mounts,
        },
    ))
}

pub(super) fn credential_mount_plan(
    host: HostPermissions,
    runtime_dir: &Path,
) -> Result<CredentialMountPlan<'_>> {
    Ok(CredentialForwarding::from_host(host)?.mount_plan(runtime_dir))
}

pub(super) fn validate_existing_credentials(
    workspace: &Workspace,
    container: &UpContainerSummary,
    host: HostPermissions,
) -> Result<()> {
    let saved = state::load_state_file(workspace.paths().state_dir())
        .with_context(|| super::state_sync::missing_lifecycle_state(workspace))?
        .ok_or_else(|| super::state_sync::missing_lifecycle_state(workspace))?;
    ensure!(
        state::container_ids_match(&saved.container_id, &container.id)
            && container.config_hash.as_ref() == Some(&saved.config_hash),
        CONFIG_CHANGED_ERROR
    );
    ensure!(
        saved.host == Some(host),
        "Host permissions changed or were not recorded. Run decune rebuild to recreate the container."
    );
    let required = credential_mount_plan(host, workspace.paths().runtime_dir())
        .context(CONFIG_CHANGED_ERROR)?;
    ensure!(
        saved.ssh_agent_identity.as_deref() == required.ssh_identity()
            && container_matches_credential_mounts(container, &required.mounts()),
        "Credential mounts no longer match the container. Run decune rebuild to recreate it."
    );
    Ok(())
}

pub(super) async fn ensure_runtime_idle(workspace: &Workspace) -> Result<()> {
    let runtime_dir = workspace.paths().runtime_dir();
    crate::host::daemon::ensure_host_daemon_idle(runtime_dir).await?;
    ensure_no_active_github_session(runtime_dir)?;
    Ok(())
}

pub(super) async fn prepare_credentials_before_start(
    client: &DockerClient,
    workspace: &Workspace,
    host: HostPermissions,
) -> Result<()> {
    let runtime_dir = workspace.paths().runtime_dir();
    crate::host::daemon::ensure_host_daemon_idle(runtime_dir).await?;
    let lease = ensure_no_active_github_session(runtime_dir)?;
    if let Some(lease) = &lease {
        clear_idle_github_cli_session(client, runtime_dir, lease).await?;
    }
    remove_runtime_tokens(runtime_dir)?;
    cleanup_github_cli_token_file(runtime_dir)?;
    if host.git_https == GitHttpsMode::Off {
        remove_container_tool(ContainerTool::GitCredentialHelper, runtime_dir)?;
    }
    Ok(())
}

pub(super) fn validate_reserved_env(
    plan: &UpPlan,
    credentials: &CredentialMountPlan<'_>,
) -> Result<()> {
    for key in credentials.container_env().keys() {
        ensure!(
            !plan.config.devcontainer.container_env.contains_key(key)
                && !plan.config.devcontainer.remote_env.contains_key(key),
            "Environment variable {key} is reserved for host credential forwarding"
        );
    }
    Ok(())
}

fn extend_runtime_mounts(
    mounts: &mut Vec<DockerMountSpec>,
    runtime_mounts: &[DockerMountSpec],
) -> Result<()> {
    for mount in runtime_mounts {
        let target = normalize_container_path(&mount.target);
        if target != crate::host::credentials::DECUNE_RUNTIME_TARGET {
            ensure!(
                !mounts
                    .iter()
                    .any(|existing| normalize_container_path(&existing.target) == target),
                "Mount destination {target} is reserved for host credential forwarding"
            );
        } else if mounts
            .iter()
            .any(|existing| normalize_container_path(&existing.target) == target)
        {
            continue;
        }
        mounts.push(mount.clone());
    }
    Ok(())
}

fn primary_compose_service(plan: &UpPlan) -> Option<&str> {
    match &plan.config.devcontainer.source {
        Some(ResolvedDevcontainerSource::Compose(compose)) => Some(&compose.service),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ContainerToolPlatform, CredentialForwarding, CredentialRuntime, UpPlan, prepare_runtime,
    };
    use crate::{
        config::{
            resolved::ResolvedConfig,
            types::{PortProtocol, SshAgentMode},
        },
        docker::ports::ResolvedForwardPort,
        host::credentials::{
            DECUNE_RUNTIME_TARGET, GITHUB_CLI_CONFIG_TARGET, GITHUB_CLI_TOKEN_TARGET,
            SSH_AGENT_SOCKET_TARGET, SshAgentSocket,
        },
        up::{
            ExistingContainerDecision, UpContainerSummary,
            existing::decide_existing_container,
            start::generated_compose_override_content,
            test_support::{mount_summary, test_up_plan_with_config},
        },
    };
    use std::path::Path;

    fn prepare_test_runtime(
        plan: UpPlan,
        runtime_dir: &Path,
        socket: Option<&Path>,
    ) -> anyhow::Result<(UpPlan, CredentialRuntime)> {
        let socket = socket.map_or(SshAgentSocket::Missing, |p| {
            SshAgentSocket::Available(p.to_owned(), "identity".to_owned())
        });
        let forwarding = CredentialForwarding::resolve(plan.config.host, socket)?;
        prepare_runtime(
            plan,
            runtime_dir,
            ContainerToolPlatform::LinuxAmd64,
            forwarding,
        )
    }

    #[test]
    fn reserved_remote_env_refuses_before_preparing_a_credential_file() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = temp.path().join("runtime");
        let mut config = ResolvedConfig::default();
        config.host.github_cli = true;
        config
            .devcontainer
            .remote_env
            .insert("GH_CONFIG_DIR".to_owned(), "secret-value".to_owned());
        let result = prepare_test_runtime(test_up_plan_with_config(config), &runtime, None);
        let message = result
            .err()
            .expect("reserved env must be rejected")
            .to_string();
        assert!(message.contains("GH_CONFIG_DIR"));
        assert!(!message.contains("secret-value"));
        assert!(!runtime.with_extension("auth").exists());
    }

    #[test]
    fn credential_runtime_mounts_add_ssh_agent_without_hashing_socket_path() {
        let temp = tempfile::tempdir().unwrap();
        let socket_path_a = temp.path().join("agent-a.sock");
        let socket_path_b = temp.path().join("agent-b.sock");
        let runtime_dir = temp.path().join("runtime");
        let mut config = ResolvedConfig::default();
        config.host.ssh_agent = SshAgentMode::Auto;
        let plan = test_up_plan_with_config(config);

        let (plan_a, _runtime_a) =
            prepare_test_runtime(plan.clone(), &runtime_dir, Some(&socket_path_a)).unwrap();
        let (plan_b, _runtime_b) =
            prepare_test_runtime(plan, &runtime_dir, Some(&socket_path_b)).unwrap();

        assert_eq!(plan_a.resources.config_hash, "stable-hash");
        assert_eq!(plan_b.resources.config_hash, "stable-hash");
        assert_eq!(
            plan_a
                .config
                .devcontainer
                .container_env
                .get("SSH_AUTH_SOCK")
                .map(String::as_str),
            Some(SSH_AGENT_SOCKET_TARGET)
        );
        assert_eq!(
            plan_a
                .mounts
                .iter()
                .find(|mount| mount.target == SSH_AGENT_SOCKET_TARGET)
                .and_then(|mount| mount.source.as_deref()),
            socket_path_a.to_str()
        );
        assert_eq!(
            plan_b
                .mounts
                .iter()
                .find(|mount| mount.target == SSH_AGENT_SOCKET_TARGET)
                .and_then(|mount| mount.source.as_deref()),
            socket_path_b.to_str()
        );
    }
    #[test]
    fn credential_runtime_mounts_add_github_token_file_without_hashing_token_or_env() {
        let temp = tempfile::tempdir().unwrap();
        let runtime_dir = temp.path().join("runtime");
        let mut config = ResolvedConfig::default();
        config.host.github_cli = true;
        let plan = test_up_plan_with_config(config);

        let (plan_a, _runtime_a) = prepare_test_runtime(plan.clone(), &runtime_dir, None).unwrap();
        let (plan_b, _runtime_b) = prepare_test_runtime(plan, &runtime_dir, None).unwrap();

        assert_eq!(plan_a.resources.config_hash, "stable-hash");
        assert_eq!(plan_b.resources.config_hash, "stable-hash");
        assert!(
            plan_a
                .config
                .devcontainer
                .container_env
                .values()
                .all(|value| !value.contains("first-secret"))
        );
        assert!(
            plan_a
                .resources
                .labels
                .values()
                .all(|value| !value.contains("first-secret"))
        );
        assert!(plan_a.mounts.iter().any(|mount| {
            mount.target == GITHUB_CLI_TOKEN_TARGET
                && mount
                    .source
                    .as_deref()
                    .is_some_and(|source| source.ends_with(".auth/github-token"))
                && mount.read_only
        }));
        assert_eq!(
            plan_a
                .config
                .devcontainer
                .container_env
                .get("GH_CONFIG_DIR")
                .map(String::as_str),
            Some(GITHUB_CLI_CONFIG_TARGET)
        );
        assert!(
            plan_a
                .mounts
                .iter()
                .any(|mount| mount.target == GITHUB_CLI_CONFIG_TARGET && !mount.read_only)
        );
    }
    #[test]
    fn credential_runtime_mounts_add_forward_agent_without_hashing_ports() {
        let temp = tempfile::tempdir().unwrap();
        let runtime_dir = temp.path().join("runtime");
        let config = ResolvedConfig::default();
        let mut plan = test_up_plan_with_config(config);
        plan.forward_ports = vec![ResolvedForwardPort {
            service: None,
            container: 4321,
            requested_host: 54321,
            host: 54321,
            host_ip: "127.0.0.1".to_owned(),
            protocol: PortProtocol::Tcp,
            require_local: false,
            label: None,
        }];

        let (plan, runtime) = prepare_test_runtime(plan, &runtime_dir, None).unwrap();

        assert_eq!(plan.resources.config_hash, "stable-hash");
        assert!(runtime_dir.join("decune-forward-agent").is_file());
        assert!(plan.mounts.iter().any(|mount| {
            mount.target == DECUNE_RUNTIME_TARGET
                && mount.source.as_deref() == Some(runtime_dir.to_str().unwrap())
                && !mount.read_only
        }));
        assert!(
            runtime
                .required_mounts
                .iter()
                .any(|mount| mount.target == DECUNE_RUNTIME_TARGET)
        );
    }
    #[test]
    fn credential_runtime_mounts_add_forward_runtime_without_ports() {
        let temp = tempfile::tempdir().unwrap();
        let runtime_dir = temp.path().join("runtime");
        let config = ResolvedConfig::default();
        let plan = test_up_plan_with_config(config);

        let (plan, runtime) = prepare_test_runtime(plan, &runtime_dir, None).unwrap();

        assert_eq!(plan.resources.config_hash, "stable-hash");
        assert!(runtime_dir.join("decune-forward-agent").is_file());
        assert!(plan.mounts.iter().any(|mount| {
            mount.target == DECUNE_RUNTIME_TARGET
                && mount.source.as_deref() == Some(runtime_dir.to_str().unwrap())
                && !mount.read_only
        }));
        assert!(
            runtime
                .required_mounts
                .iter()
                .any(|mount| mount.target == DECUNE_RUNTIME_TARGET)
        );
    }

    #[test]
    fn container_cli_runtime_stages_enabled_artifact_and_cleans_stale_disabled_artifact() {
        let temp = tempfile::tempdir().unwrap();
        let runtime_dir = temp.path().join("runtime");
        let mut enabled_config = ResolvedConfig::default();
        enabled_config.session.container_cli = true;

        let (enabled_plan, enabled_runtime) =
            prepare_test_runtime(test_up_plan_with_config(enabled_config), &runtime_dir, None)
                .unwrap();

        assert!(runtime_dir.join("decune").is_file());
        assert!(enabled_plan.mounts.iter().any(|mount| {
            mount.target == DECUNE_RUNTIME_TARGET
                && mount.source.as_deref() == Some(runtime_dir.to_str().unwrap())
        }));
        drop(enabled_runtime);
        assert!(runtime_dir.join("decune").is_file());

        let mut disabled_config = ResolvedConfig::default();
        disabled_config.session.container_cli = false;
        let (_disabled_plan, _disabled_runtime) = prepare_test_runtime(
            test_up_plan_with_config(disabled_config),
            &runtime_dir,
            None,
        )
        .unwrap();

        assert!(runtime_dir.join("decune").symlink_metadata().is_err());
    }

    #[test]
    fn compose_credentials_secret_leak_generated_override_injects_primary_runtime_mounts() {
        let temp = tempfile::tempdir().unwrap();
        let runtime_dir = temp.path().join("runtime");
        let socket_path = temp.path().join("agent.sock");
        let mut config = ResolvedConfig::default();
        config.host.github_cli = true;
        config.host.ssh_agent = SshAgentMode::Auto;
        config
            .devcontainer
            .container_env
            .insert("APP_ENV".to_owned(), "compose-credentials-test".to_owned());
        let mut plan = test_up_plan_with_config(config);
        plan.forward_ports = vec![ResolvedForwardPort {
            service: None,
            container: 4321,
            requested_host: 54321,
            host: 54321,
            host_ip: "127.0.0.1".to_owned(),
            protocol: PortProtocol::Tcp,
            require_local: false,
            label: None,
        }];

        let (plan, _runtime) =
            prepare_test_runtime(plan, &runtime_dir, Some(&socket_path)).unwrap();
        let yaml = generated_compose_override_content("app", &plan).unwrap();

        assert!(yaml.contains("  'app':\n"));
        assert!(!yaml.contains("sidecar"));
        assert!(yaml.contains(DECUNE_RUNTIME_TARGET));
        assert!(yaml.contains(SSH_AGENT_SOCKET_TARGET));
        assert!(yaml.contains(GITHUB_CLI_TOKEN_TARGET));
        assert!(yaml.contains("read_only: true"));
        assert!(yaml.contains(GITHUB_CLI_CONFIG_TARGET));
        assert!(yaml.contains("type: tmpfs"));
        assert!(yaml.contains("'SSH_AUTH_SOCK': '/run/decune/ssh-agent.sock'"));
        assert!(yaml.contains("'GH_CONFIG_DIR': '/run/decune/gh'"));
        assert!(!yaml.contains("compose-github-secret"));
    }
    #[test]
    fn compose_credentials_generated_override_honors_disabled_credentials() {
        let temp = tempfile::tempdir().unwrap();
        let runtime_dir = temp.path().join("runtime");
        let socket_path = temp.path().join("agent.sock");
        let config = ResolvedConfig::default();
        let plan = test_up_plan_with_config(config);

        let (plan, _runtime) =
            prepare_test_runtime(plan, &runtime_dir, Some(&socket_path)).unwrap();
        let yaml = generated_compose_override_content("app", &plan).unwrap();

        assert!(yaml.contains("  'app':\n"));
        assert!(yaml.contains(DECUNE_RUNTIME_TARGET));
        assert!(!yaml.contains(SSH_AGENT_SOCKET_TARGET));
        assert!(!yaml.contains(GITHUB_CLI_TOKEN_TARGET));
        assert!(!yaml.contains(GITHUB_CLI_CONFIG_TARGET));
        assert!(!yaml.contains("SSH_AUTH_SOCK"));
        assert!(!yaml.contains("GH_CONFIG_DIR"));
        assert!(!yaml.contains("disabled-github-secret"));
    }
    #[test]
    fn existing_container_decision_reuses_runtime_mount_when_forward_ports_are_added_later() {
        let runtime_dir = tempfile::tempdir().unwrap();
        let config = ResolvedConfig::default();
        let mut plan = test_up_plan_with_config(config);
        plan.forward_ports = vec![ResolvedForwardPort {
            service: None,
            container: 4321,
            requested_host: 54321,
            host: 54321,
            host_ip: "127.0.0.1".to_owned(),
            protocol: PortProtocol::Tcp,
            require_local: false,
            label: None,
        }];
        let (_plan, runtime) = prepare_test_runtime(plan, runtime_dir.path(), None).unwrap();
        let container = UpContainerSummary {
            id: "container-id".to_owned(),
            name: "decune-project-abc123".to_owned(),
            image_id: None,
            config_hash: Some("stable-hash".to_owned()),
            config_file: None,
            mounts: Some(vec![mount_summary(
                runtime_dir.path().to_str(),
                DECUNE_RUNTIME_TARGET,
            )]),
            running: true,
        };

        let decision =
            decide_existing_container(&[container], "stable-hash", &runtime.required_mounts, false)
                .unwrap();

        assert_eq!(
            decision,
            ExistingContainerDecision::ReuseRunning {
                id: "container-id".to_owned(),
                name: "decune-project-abc123".to_owned()
            }
        );
    }
}
