use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::Result;

use super::{
    github::{github_cli_credentials_enabled, github_token_path},
    runtime::{
        DECUNE_RUNTIME_TARGET, GITHUB_CLI_CONFIG_TARGET, GITHUB_CLI_TOKEN_TARGET,
        SSH_AGENT_SOCKET_TARGET,
    },
    ssh::SshAgentSocket,
};
use crate::{
    config::{resolved::ResolvedCredentials, types::MountType},
    docker::mounts::DockerMountSpec,
};

pub struct CredentialForwarding {
    pub(crate) github: bool,
    ssh_socket: Option<PathBuf>,
}

impl CredentialForwarding {
    pub(crate) fn resolve(
        credentials: &ResolvedCredentials,
        socket: SshAgentSocket,
    ) -> Result<Self> {
        Ok(Self {
            github: github_cli_credentials_enabled(&credentials.github),
            ssh_socket: socket.forwarded(&credentials.git)?,
        })
    }

    pub(crate) fn mount_plan(
        self,
        runtime_dir: &Path,
        github_token_available: bool,
    ) -> CredentialMountPlan<'_> {
        CredentialMountPlan {
            runtime_dir,
            github_token_file: (self.github && github_token_available)
                .then(|| github_token_path(runtime_dir)),
            ssh_socket: self.ssh_socket,
        }
    }
}

#[derive(Debug)]
pub struct CredentialMountPlan<'a> {
    pub(super) runtime_dir: &'a Path,
    pub(super) github_token_file: Option<PathBuf>,
    ssh_socket: Option<PathBuf>,
}

impl CredentialMountPlan<'_> {
    pub(crate) fn mounts(&self) -> Vec<DockerMountSpec> {
        let mut mounts = vec![bind(self.runtime_dir, DECUNE_RUNTIME_TARGET, false)];
        if let Some(token_file) = &self.github_token_file {
            mounts.push(bind(token_file, GITHUB_CLI_TOKEN_TARGET, true));
            mounts.push(DockerMountSpec {
                source: None,
                target: GITHUB_CLI_CONFIG_TARGET.to_owned(),
                mount_type: MountType::Tmpfs,
                read_only: false,
                consistency: None,
                bind_options: None,
                volume_options: None,
            });
        }
        if let Some(socket) = &self.ssh_socket {
            mounts.push(bind(socket, SSH_AGENT_SOCKET_TARGET, false));
        }
        mounts
    }

    pub(crate) fn container_env(&self) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        if self.github_token_file.is_some() {
            env.insert(
                "GH_CONFIG_DIR".to_owned(),
                GITHUB_CLI_CONFIG_TARGET.to_owned(),
            );
        }
        if self.ssh_socket.is_some() {
            env.insert(
                "SSH_AUTH_SOCK".to_owned(),
                SSH_AGENT_SOCKET_TARGET.to_owned(),
            );
        }
        env
    }
}

fn bind(source: &Path, target: &str, read_only: bool) -> DockerMountSpec {
    DockerMountSpec {
        source: Some(source.display().to_string()),
        target: target.to_owned(),
        mount_type: MountType::Bind,
        read_only,
        consistency: None,
        bind_options: None,
        volume_options: None,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn planning_uses_observed_facts_without_preparing_or_removing_files() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = temp.path().join("runtime");
        let socket = temp.path().join("agent.sock");
        let plan = |available| {
            CredentialForwarding::resolve(
                &ResolvedCredentials::default(),
                SshAgentSocket::Available(socket.clone()),
            )
            .unwrap()
            .mount_plan(&runtime, available)
        };

        let mounts = plan(true).mounts();
        assert!(
            mounts
                .iter()
                .any(|mount| mount.target == SSH_AGENT_SOCKET_TARGET
                    && mount.source.as_deref() == socket.to_str())
        );
        assert!(
            mounts
                .iter()
                .any(|mount| mount.target == GITHUB_CLI_TOKEN_TARGET && mount.read_only)
        );
        assert!(!runtime.exists());

        let token = runtime.join("secrets/github-token");
        fs::create_dir_all(runtime.join("secrets")).unwrap();
        fs::write(&token, "existing").unwrap();
        assert!(
            plan(false)
                .mounts()
                .iter()
                .all(|mount| mount.target != GITHUB_CLI_TOKEN_TARGET)
        );
        drop(plan(true));
        assert_eq!(fs::read_to_string(token).unwrap(), "existing");
    }
}
