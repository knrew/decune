use std::{env, fs, io, os::unix::fs::FileTypeExt, path::PathBuf};

use anyhow::{Context, Result, bail};

use crate::{
    config::{resolved::ResolvedGitCredentials, types::SshAgentMode},
    ui,
};

#[derive(Debug)]
pub enum SshAgentSocket {
    Available(PathBuf),
    Missing,
    NotSocket,
}

impl SshAgentSocket {
    pub(crate) fn from_env(git: &ResolvedGitCredentials) -> Result<Self> {
        let Some(path) = env::var_os("SSH_AUTH_SOCK").filter(|value| !value.is_empty()) else {
            return Ok(Self::Missing);
        };
        Self::inspect(git, PathBuf::from(path))
    }

    fn inspect(git: &ResolvedGitCredentials, path: PathBuf) -> Result<Self> {
        if !git.enabled || git.ssh_agent == SshAgentMode::Off {
            return Ok(Self::Missing);
        }
        match fs::metadata(&path) {
            Ok(metadata) if metadata.file_type().is_socket() => Ok(Self::Available(path)),
            Ok(_) => Ok(Self::NotSocket),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::Missing),
            Err(error) => {
                let error = anyhow::Error::new(error).context(format!(
                    "Failed to inspect SSH_AUTH_SOCK path: {}",
                    path.display()
                ));
                if git.ssh_agent == SshAgentMode::Required {
                    return Err(error).context(
                        "SSH agent forwarding is required, but failed to inspect SSH_AUTH_SOCK",
                    );
                }
                ui::warn(&format!("SSH agent forwarding is unavailable: {error:#}"));
                Ok(Self::Missing)
            }
        }
    }

    pub(super) fn forwarded(self, git: &ResolvedGitCredentials) -> Result<Option<PathBuf>> {
        if !git.enabled || git.ssh_agent == SshAgentMode::Off {
            return Ok(None);
        }
        let reason = match self {
            Self::Available(path) => return Ok(Some(path)),
            Self::Missing => "SSH_AUTH_SOCK is not available",
            Self::NotSocket => "SSH_AUTH_SOCK is not a Unix socket",
        };
        if git.ssh_agent == SshAgentMode::Required {
            bail!("SSH agent forwarding is required, but {reason}");
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::OsString,
        fs,
        os::unix::{ffi::OsStringExt, net::UnixListener},
        path::{Path, PathBuf},
    };

    use tempfile::TempDir;

    use super::*;
    use crate::{
        config::{resolved::ResolvedConfig, types::SshAgentMode},
        host::credentials::{CredentialForwarding, CredentialMountPlan, SSH_AGENT_SOCKET_TARGET},
    };

    fn ssh_plan(
        config: &ResolvedConfig,
        path: Option<&Path>,
    ) -> Result<CredentialMountPlan<'static>> {
        let socket = path.map_or(Ok(SshAgentSocket::Missing), |path| {
            SshAgentSocket::inspect(&config.credentials.git, path.to_owned())
        })?;
        Ok(CredentialForwarding::resolve(&config.credentials, socket)?
            .mount_plan(Path::new("/runtime"), false))
    }

    fn assert_no_ssh_agent(plan: &CredentialMountPlan<'_>) {
        assert!(
            plan.mounts()
                .iter()
                .all(|mount| mount.target != SSH_AGENT_SOCKET_TARGET)
        );
        assert!(plan.container_env().is_empty());
    }

    #[test]
    fn ssh_agent_auto_adds_mount_and_container_env_when_socket_exists() {
        let temp = TempDir::new().unwrap();
        let socket_path = temp.path().join("agent.sock");
        let _listener = UnixListener::bind(&socket_path).unwrap();

        let runtime = ssh_plan(&ResolvedConfig::default(), Some(&socket_path)).unwrap();

        let mounts = runtime.mounts();
        let mount = mounts
            .iter()
            .find(|mount| mount.target == SSH_AGENT_SOCKET_TARGET)
            .unwrap();
        assert_eq!(mount.source.as_deref(), socket_path.to_str());
        assert!(!mount.read_only);
        assert_eq!(
            runtime
                .container_env()
                .get("SSH_AUTH_SOCK")
                .map(String::as_str),
            Some(SSH_AGENT_SOCKET_TARGET)
        );
    }

    #[test]
    fn ssh_agent_required_errors_when_socket_is_absent() {
        let mut config = ResolvedConfig::default();
        config.credentials.git.ssh_agent = SshAgentMode::Required;

        let error = ssh_plan(&config, None).unwrap_err();

        assert!(
            error
                .to_string()
                .contains("SSH agent forwarding is required")
        );
    }

    #[test]
    fn ssh_agent_required_errors_when_socket_path_is_regular_file() {
        let temp = TempDir::new().unwrap();
        let socket_path = temp.path().join("agent.sock");
        fs::write(&socket_path, "").unwrap();
        let mut config = ResolvedConfig::default();
        config.credentials.git.ssh_agent = SshAgentMode::Required;

        let error = ssh_plan(&config, Some(&socket_path)).unwrap_err();

        assert!(error.to_string().contains("not a Unix socket"));
    }

    #[test]
    fn ssh_agent_required_errors_when_socket_path_is_directory() {
        let temp = TempDir::new().unwrap();
        let socket_path = temp.path().join("agent.sock");
        fs::create_dir_all(&socket_path).unwrap();
        let mut config = ResolvedConfig::default();
        config.credentials.git.ssh_agent = SshAgentMode::Required;

        let error = ssh_plan(&config, Some(&socket_path)).unwrap_err();

        assert!(error.to_string().contains("not a Unix socket"));
    }

    #[test]
    fn ssh_agent_auto_omits_mount_and_container_env_when_socket_is_absent() {
        let runtime = ssh_plan(&ResolvedConfig::default(), None).unwrap();

        assert_no_ssh_agent(&runtime);
    }

    #[test]
    fn ssh_agent_auto_omits_mount_and_container_env_when_socket_path_is_regular_file() {
        let temp = TempDir::new().unwrap();
        let socket_path = temp.path().join("agent.sock");
        fs::write(&socket_path, "").unwrap();

        let runtime = ssh_plan(&ResolvedConfig::default(), Some(&socket_path)).unwrap();

        assert_no_ssh_agent(&runtime);
    }

    #[test]
    fn ssh_agent_auto_omits_mount_and_container_env_when_socket_inspection_fails() {
        let socket_path = invalid_path_with_nul();

        let runtime = ssh_plan(&ResolvedConfig::default(), Some(&socket_path)).unwrap();

        assert_no_ssh_agent(&runtime);
    }

    #[test]
    fn ssh_agent_required_errors_when_socket_inspection_fails() {
        let socket_path = invalid_path_with_nul();
        let mut config = ResolvedConfig::default();
        config.credentials.git.ssh_agent = SshAgentMode::Required;

        let error = ssh_plan(&config, Some(&socket_path)).unwrap_err();
        let message = format!("{error:#}");

        assert!(message.contains("SSH agent forwarding is required"));
        assert!(message.contains("Failed to inspect SSH_AUTH_SOCK"));
    }

    #[test]
    fn ssh_agent_off_omits_mount_and_container_env() {
        let temp = TempDir::new().unwrap();
        let socket_path = temp.path().join("agent.sock");
        let _listener = UnixListener::bind(&socket_path).unwrap();
        let mut config = ResolvedConfig::default();
        config.credentials.git.ssh_agent = SshAgentMode::Off;

        let runtime = ssh_plan(&config, Some(&socket_path)).unwrap();

        assert_no_ssh_agent(&runtime);
    }

    #[test]
    fn ssh_agent_socket_path_is_not_canonicalized() {
        let temp = TempDir::new().unwrap();
        let real_socket_path = temp.path().join("real-agent.sock");
        let symlink_socket_path = temp.path().join("linked-agent.sock");
        let _listener = UnixListener::bind(&real_socket_path).unwrap();
        std::os::unix::fs::symlink(&real_socket_path, &symlink_socket_path).unwrap();

        let runtime = ssh_plan(&ResolvedConfig::default(), Some(&symlink_socket_path)).unwrap();

        assert_eq!(
            runtime
                .mounts()
                .iter()
                .find(|mount| mount.target == SSH_AGENT_SOCKET_TARGET)
                .and_then(|mount| mount.source.as_deref()),
            symlink_socket_path.to_str()
        );
    }

    fn invalid_path_with_nul() -> PathBuf {
        PathBuf::from(OsString::from_vec(b"invalid\0socket".to_vec()))
    }
}
