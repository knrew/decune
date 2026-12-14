use std::path::Path;

use anyhow::Result;

use super::prepare_feature_entrypoint_sentinel_runtime;
use crate::{
    config::resolved::ResolvedDevcontainerSource,
    docker::{
        client::DockerClient,
        image::image_container_tool_platform,
        mounts::{DockerMountSpec, normalize_container_path},
    },
    host::{
        container_cli::prepare_container_cli_artifact,
        container_tools::ContainerToolPlatform,
        credentials::{
            CredentialForwarding, GitCredentialRuntime, GithubCliRuntime, SshAgentSocket,
            host_github_auth_token, prepare_git_credential_runtime, prepare_github_cli_runtime,
        },
        forward::{
            ForwardRuntime, ServiceForwardRuntime, prepare_forward_runtime,
            prepare_service_forward_runtimes,
        },
    },
    up::UpPlan,
};

pub(in crate::up) struct CredentialRuntime {
    _git_credentials: GitCredentialRuntime,
    _github_cli: GithubCliRuntime,
    _forward: ForwardRuntime,
    service_forward: Vec<ServiceForwardRuntime>,
    pub(super) required_mounts: Vec<DockerMountSpec>,
}

impl CredentialRuntime {
    pub(super) fn service_forward(&self) -> &[ServiceForwardRuntime] {
        &self.service_forward
    }
}

pub(super) async fn container_tool_platform_for_plan(
    client: &DockerClient,
    plan: &UpPlan,
    existing_container_image: Option<&str>,
) -> Result<ContainerToolPlatform> {
    let image = existing_container_image.unwrap_or(&plan.image);
    image_container_tool_platform(client, image).await
}

pub(super) fn add_credential_runtime_mounts(
    plan: UpPlan,
    runtime_dir: &Path,
    platform: ContainerToolPlatform,
) -> Result<(UpPlan, CredentialRuntime)> {
    let socket = SshAgentSocket::from_env(&plan.config.credentials.git)?;
    let forwarding = CredentialForwarding::resolve(&plan.config.credentials, socket)?;
    let token = forwarding.github.then(host_github_auth_token).flatten();
    prepare_runtime(plan, runtime_dir, platform, forwarding, token.as_deref())
}

fn prepare_runtime(
    mut plan: UpPlan,
    runtime_dir: &Path,
    platform: ContainerToolPlatform,
    forwarding: CredentialForwarding,
    github_token: Option<&str>,
) -> Result<(UpPlan, CredentialRuntime)> {
    let credentials = forwarding.mount_plan(runtime_dir, github_token.is_some());
    let required_mounts = credentials.mounts();

    prepare_container_cli_artifact(plan.config.container.cli.enabled, platform, runtime_dir)?;
    let github_cli = prepare_github_cli_runtime(&credentials, github_token)?;
    let forward = prepare_forward_runtime(&plan.forward_ports, runtime_dir, platform)?;
    let service_forward = prepare_service_forward_runtimes(
        &plan.forward_ports,
        primary_compose_service(&plan),
        runtime_dir,
        platform,
    )?;
    let git_credentials = prepare_git_credential_runtime(&plan.config, runtime_dir, platform)?;
    extend_runtime_mounts(&mut plan.mounts, &required_mounts);
    plan.config
        .devcontainer
        .container_env
        .extend(credentials.container_env());
    prepare_feature_entrypoint_sentinel_runtime(&plan, runtime_dir)?;

    Ok((
        plan,
        CredentialRuntime {
            _git_credentials: git_credentials,
            _github_cli: github_cli,
            _forward: forward,
            service_forward,
            required_mounts,
        },
    ))
}

fn extend_runtime_mounts(mounts: &mut Vec<DockerMountSpec>, runtime_mounts: &[DockerMountSpec]) {
    for mount in runtime_mounts {
        let target = normalize_container_path(&mount.target);
        if mounts
            .iter()
            .any(|existing| normalize_container_path(&existing.target) == target)
        {
            continue;
        }
        mounts.push(mount.clone());
    }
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
        ContainerToolPlatform, CredentialForwarding, CredentialRuntime, SshAgentSocket, UpPlan,
        prepare_runtime,
    };
    use crate::{
        config::{
            resolved::ResolvedConfig,
            types::{GitHttpsMode, GithubCredentialsMode, PortProtocol},
        },
        docker::ports::ResolvedForwardPort,
        host::credentials::{
            DECUNE_RUNTIME_TARGET, GITHUB_CLI_CONFIG_TARGET, GITHUB_CLI_TOKEN_TARGET,
            SSH_AGENT_SOCKET_TARGET,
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
        token: Option<&str>,
    ) -> anyhow::Result<(UpPlan, CredentialRuntime)> {
        let socket = socket.map_or(SshAgentSocket::Missing, |p| {
            SshAgentSocket::Available(p.to_owned())
        });
        let forwarding = CredentialForwarding::resolve(&plan.config.credentials, socket)?;
        prepare_runtime(
            plan,
            runtime_dir,
            ContainerToolPlatform::LinuxAmd64,
            forwarding,
            token,
        )
    }

    #[test]
    fn credential_runtime_mounts_add_ssh_agent_without_hashing_socket_path() {
        let temp = tempfile::tempdir().unwrap();
        let socket_path_a = temp.path().join("agent-a.sock");
        let socket_path_b = temp.path().join("agent-b.sock");
        let runtime_dir = temp.path().join("runtime");
        let mut config = ResolvedConfig::default();
        config.credentials.git.https = GitHttpsMode::Off;
        let plan = test_up_plan_with_config(config);

        let (plan_a, _runtime_a) =
            prepare_test_runtime(plan.clone(), &runtime_dir, Some(&socket_path_a), None).unwrap();
        let (plan_b, _runtime_b) =
            prepare_test_runtime(plan, &runtime_dir, Some(&socket_path_b), None).unwrap();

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
        config.credentials.git.https = GitHttpsMode::Off;
        let plan = test_up_plan_with_config(config);

        let (plan_a, _runtime_a) =
            prepare_test_runtime(plan.clone(), &runtime_dir, None, Some("first-secret\n")).unwrap();
        let (plan_b, _runtime_b) =
            prepare_test_runtime(plan, &runtime_dir, None, Some("second-secret\n")).unwrap();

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
                    .is_some_and(|source| source.ends_with("secrets/github-token"))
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
        let mut config = ResolvedConfig::default();
        config.credentials.git.https = GitHttpsMode::Off;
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

        let (plan, runtime) = prepare_test_runtime(plan, &runtime_dir, None, None).unwrap();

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
        let mut config = ResolvedConfig::default();
        config.credentials.git.enabled = false;
        config.credentials.github.enabled = false;
        config.credentials.github.mode = GithubCredentialsMode::Off;
        let plan = test_up_plan_with_config(config);

        let (plan, runtime) = prepare_test_runtime(plan, &runtime_dir, None, None).unwrap();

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
        enabled_config.container.cli.enabled = true;
        enabled_config.credentials.git.enabled = false;
        enabled_config.credentials.github.enabled = false;
        enabled_config.credentials.github.mode = GithubCredentialsMode::Off;

        let (enabled_plan, enabled_runtime) = prepare_test_runtime(
            test_up_plan_with_config(enabled_config),
            &runtime_dir,
            None,
            None,
        )
        .unwrap();

        assert!(runtime_dir.join("decune").is_file());
        assert!(enabled_plan.mounts.iter().any(|mount| {
            mount.target == DECUNE_RUNTIME_TARGET
                && mount.source.as_deref() == Some(runtime_dir.to_str().unwrap())
        }));
        drop(enabled_runtime);
        assert!(runtime_dir.join("decune").is_file());

        let mut disabled_config = ResolvedConfig::default();
        disabled_config.container.cli.enabled = false;
        disabled_config.credentials.git.enabled = false;
        disabled_config.credentials.github.enabled = false;
        disabled_config.credentials.github.mode = GithubCredentialsMode::Off;
        let (_disabled_plan, _disabled_runtime) = prepare_test_runtime(
            test_up_plan_with_config(disabled_config),
            &runtime_dir,
            None,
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

        let (plan, _runtime) = prepare_test_runtime(
            plan,
            &runtime_dir,
            Some(&socket_path),
            Some("compose-github-secret\n"),
        )
        .unwrap();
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
        let mut config = ResolvedConfig::default();
        config.credentials.git.enabled = false;
        config.credentials.github.enabled = false;
        config.credentials.github.mode = GithubCredentialsMode::Off;
        let plan = test_up_plan_with_config(config);

        let (plan, _runtime) = prepare_test_runtime(
            plan,
            &runtime_dir,
            Some(&socket_path),
            Some("disabled-github-secret\n"),
        )
        .unwrap();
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
        let mut config = ResolvedConfig::default();
        config.credentials.git.enabled = false;
        config.credentials.github.enabled = false;
        config.credentials.github.mode = GithubCredentialsMode::Off;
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
        let (_plan, runtime) = prepare_test_runtime(plan, runtime_dir.path(), None, None).unwrap();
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
