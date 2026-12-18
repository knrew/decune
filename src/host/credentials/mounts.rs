use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::Result;

use super::{
    github::github_token_path,
    runtime::{
        DECUNE_RUNTIME_TARGET, GITHUB_CLI_CONFIG_TARGET, GITHUB_CLI_TOKEN_TARGET,
        SSH_AGENT_SOCKET_TARGET,
    },
    ssh::SshAgentSocket,
};
use crate::{
    config::{resolved::HostPermissions, types::MountType},
    docker::mounts::DockerMountSpec,
};

pub struct CredentialForwarding {
    pub(crate) github: bool,
    ssh_socket: Option<(PathBuf, String)>,
}

impl CredentialForwarding {
    pub(crate) fn from_host(host: HostPermissions) -> Result<Self> {
        let socket = SshAgentSocket::from_env(host.ssh_agent)?;
        Self::resolve(host, socket)
    }

    pub(crate) fn resolve(host: HostPermissions, socket: SshAgentSocket) -> Result<Self> {
        Ok(Self {
            github: host.github_cli,
            ssh_socket: socket.forwarded(host.ssh_agent)?,
        })
    }

    pub(crate) fn mount_plan(self, runtime_dir: &Path) -> CredentialMountPlan<'_> {
        CredentialMountPlan {
            runtime_dir,
            github_token_file: self.github.then(|| github_token_path(runtime_dir)),
            ssh_socket: self.ssh_socket,
        }
    }
}

#[derive(Debug)]
pub struct CredentialMountPlan<'a> {
    runtime_dir: &'a Path,
    github_token_file: Option<PathBuf>,
    ssh_socket: Option<(PathBuf, String)>,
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
        if let Some((socket, _)) = &self.ssh_socket {
            mounts.push(bind(socket, SSH_AGENT_SOCKET_TARGET, false));
        }
        mounts
    }

    pub(crate) fn ssh_identity(&self) -> Option<&str> {
        self.ssh_socket
            .as_ref()
            .map(|(_, identity)| identity.as_str())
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
        let plan = |github_cli| {
            CredentialForwarding::resolve(
                HostPermissions {
                    ssh_agent: crate::config::types::SshAgentMode::Auto,
                    github_cli,
                    ..Default::default()
                },
                SshAgentSocket::Available(socket.clone(), "identity".to_owned()),
            )
            .unwrap()
            .mount_plan(&runtime)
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

        let token = github_token_path(&runtime);
        fs::create_dir_all(token.parent().unwrap()).unwrap();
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
