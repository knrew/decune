use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use tokio::{sync::oneshot, task::JoinHandle};

use crate::{
    config::types::GitHttpsMode,
    docker::user::ResolvedRemoteUser,
    host::daemon::{
        HOST_DAEMON_VERSION_MISMATCH, HostDaemon, HostDaemonStartError,
        ensure_host_daemon_access_for_remote_user, ensure_host_daemon_available_for_remote_user,
        host_daemon_metadata_is_version_incompatible, lock_daemon_session,
    },
    host::query_context::HostDaemonCliQueryPolicy,
    ui,
    up::UpPlan,
    workspace::Workspace,
};

const REUSED_HOST_DAEMON_MONITOR_INTERVAL: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::up) enum HostDaemonSessionMode {
    Attached,
    Detached,
}

#[derive(Debug)]
pub(in crate::up) enum HostDaemonGuard {
    Owned(HostDaemon),
    Reused {
        stop: oneshot::Sender<()>,
        monitor: JoinHandle<Result<()>>,
    },
}

impl HostDaemonGuard {
    pub(in crate::up) async fn stop(self) -> Result<()> {
        match self {
            Self::Owned(daemon) => daemon.stop().await,
            Self::Reused { stop, monitor } => {
                drop(stop);
                monitor
                    .await
                    .context("Failed to stop the decune host daemon monitor")?
            }
        }
    }

    fn reused(
        runtime_dir: PathBuf,
        remote_user_id: u32,
        remote_group_id: u32,
        git_https_mode: GitHttpsMode,
        cli_query_policy: HostDaemonCliQueryPolicy,
    ) -> Result<Self> {
        let session = lock_daemon_session(&runtime_dir)?;
        let (stop, stopped) = oneshot::channel();
        let monitor = tokio::spawn(monitor_reused_host_daemon(
            runtime_dir,
            session,
            remote_user_id,
            remote_group_id,
            git_https_mode,
            cli_query_policy,
            stopped,
        ));
        Ok(Self::Reused { stop, monitor })
    }
}

pub(in crate::up) async fn start_host_daemon_for_up(
    workspace: &Workspace,
    plan: &UpPlan,
    remote_user: &ResolvedRemoteUser,
    session_mode: HostDaemonSessionMode,
) -> Result<HostDaemonGuard> {
    let cli_query_policy =
        cli_query_policy_for_up(session_mode, plan.config.session.container_cli, workspace)?;

    start_host_daemon_for_remote_user(
        workspace.paths().runtime_dir(),
        workspace.id(),
        remote_user.uid,
        remote_user.gid,
        plan.config.host.git_https,
        cli_query_policy,
    )
    .await
}

fn cli_query_policy_for_up(
    session_mode: HostDaemonSessionMode,
    configured_enabled: bool,
    workspace: &Workspace,
) -> Result<HostDaemonCliQueryPolicy> {
    match session_mode {
        HostDaemonSessionMode::Attached => {
            HostDaemonCliQueryPolicy::for_workspace(configured_enabled, workspace)
        }
        HostDaemonSessionMode::Detached => Ok(HostDaemonCliQueryPolicy::Disabled),
    }
}

async fn start_host_daemon_for_remote_user(
    runtime_dir: &Path,
    workspace_id: &str,
    remote_user_id: u32,
    remote_group_id: u32,
    git_https_mode: GitHttpsMode,
    cli_query_policy: HostDaemonCliQueryPolicy,
) -> Result<HostDaemonGuard> {
    match HostDaemon::start_for_remote_user_with_git_https_mode(
        runtime_dir,
        remote_user_id,
        remote_group_id,
        git_https_mode,
        cli_query_policy.clone(),
    )
    .await
    {
        Ok(daemon) => Ok(HostDaemonGuard::Owned(daemon)),
        Err(error) => {
            if HostDaemonStartError::is_socket_already_in_use(&error) {
                match ensure_host_daemon_access_for_remote_user(
                    runtime_dir,
                    remote_user_id,
                    remote_group_id,
                    git_https_mode,
                    &cli_query_policy,
                ) {
                    Ok(true) => {
                        return HostDaemonGuard::reused(
                            runtime_dir.to_path_buf(),
                            remote_user_id,
                            remote_group_id,
                            git_https_mode,
                            cli_query_policy,
                        );
                    }
                    Ok(false) => {
                        if host_daemon_metadata_is_version_incompatible(runtime_dir) {
                            return Err(anyhow::anyhow!(HOST_DAEMON_VERSION_MISMATCH))
                                .with_context(|| {
                                    format!(
                                        "Failed to start decune host daemon for workspace: {workspace_id}"
                                    )
                                });
                        }
                    }
                    Err(access_error) => {
                        return Err(access_error).with_context(|| {
                            format!(
                                "Failed to start decune host daemon for workspace: {workspace_id}"
                            )
                        });
                    }
                }
            }
            Err(error).with_context(|| {
                format!("Failed to start decune host daemon for workspace: {workspace_id}")
            })
        }
    }
}

async fn monitor_reused_host_daemon(
    runtime_dir: PathBuf,
    _session: std::fs::File,
    remote_user_id: u32,
    remote_group_id: u32,
    git_https_mode: GitHttpsMode,
    cli_query_policy: HostDaemonCliQueryPolicy,
    mut stopped: oneshot::Receiver<()>,
) -> Result<()> {
    let mut daemon = None;
    let mut warned_failure = false;
    while tokio::time::timeout(REUSED_HOST_DAEMON_MONITOR_INTERVAL, &mut stopped)
        .await
        .is_err()
    {
        match ensure_host_daemon_available_for_remote_user(
            &runtime_dir,
            remote_user_id,
            remote_group_id,
            git_https_mode,
            &cli_query_policy,
        )
        .await
        {
            Ok(true) => {
                warned_failure = false;
                continue;
            }
            Ok(false) => {}
            Err(error) => {
                warn_once_about_host_daemon_monitor_failure(&mut warned_failure, &error);
                continue;
            }
        }

        match HostDaemon::start_for_remote_user_with_git_https_mode(
            &runtime_dir,
            remote_user_id,
            remote_group_id,
            git_https_mode,
            cli_query_policy.clone(),
        )
        .await
        {
            Ok(restarted) => {
                daemon = Some(restarted);
                warned_failure = false;
            }
            Err(error) if HostDaemonStartError::is_socket_already_in_use(&error) => {
                match ensure_host_daemon_access_for_remote_user(
                    &runtime_dir,
                    remote_user_id,
                    remote_group_id,
                    git_https_mode,
                    &cli_query_policy,
                ) {
                    Ok(true) => warned_failure = false,
                    Ok(false) => {
                        warn_once_about_host_daemon_monitor_failure(&mut warned_failure, &error);
                    }
                    Err(access_error) => warn_once_about_host_daemon_monitor_failure(
                        &mut warned_failure,
                        &access_error,
                    ),
                }
            }
            Err(error) => warn_once_about_host_daemon_monitor_failure(&mut warned_failure, &error),
        }
    }
    if let Some(daemon) = daemon {
        daemon.stop().await?;
    }
    Ok(())
}

fn warn_once_about_host_daemon_monitor_failure(warned: &mut bool, error: &anyhow::Error) {
    if *warned {
        return;
    }
    *warned = true;
    ui::warn(&format!(
        "Failed to keep decune host daemon available for this session: {error:#}"
    ));
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        os::unix::{fs::PermissionsExt, fs::symlink},
        path::Path,
        time::Duration,
    };

    use tempfile::TempDir;
    use tokio::net::{UnixListener, UnixStream};

    use super::{
        HostDaemonSessionMode, cli_query_policy_for_up, start_host_daemon_for_remote_user,
    };
    use crate::{
        config::types::GitHttpsMode, host::daemon::HostDaemon,
        host::query_context::HostDaemonCliQueryPolicy, up::test_support::test_workspace,
    };

    #[test]
    fn cli_query_policy_is_enabled_only_for_enabled_attached_sessions() {
        let workspace = test_workspace("host-daemon-cli-query-session-mode");
        let cases = [
            (HostDaemonSessionMode::Attached, true, true),
            (HostDaemonSessionMode::Attached, false, false),
            (HostDaemonSessionMode::Detached, true, false),
            (HostDaemonSessionMode::Detached, false, false),
        ];

        for (session_mode, configured_enabled, expected_enabled) in cases {
            let policy =
                cli_query_policy_for_up(session_mode, configured_enabled, &workspace).unwrap();
            assert_eq!(
                matches!(policy, HostDaemonCliQueryPolicy::Enabled(_)),
                expected_enabled,
                "unexpected query policy for {session_mode:?} with configured_enabled={configured_enabled}"
            );
        }
    }

    #[test]
    fn host_daemon_skips_startup_when_daemon_already_running() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let temp = TempDir::new().unwrap();
        let runtime_dir = temp.path().join("runtime");

        runtime.block_on(async {
            let remote_user_id = if current_uid() == 20001 { 20002 } else { 20001 };
            let remote_group_id = if current_gid() == 20001 { 20002 } else { 20001 };
            let existing =
                HostDaemon::start_for_remote_user(&runtime_dir, remote_user_id, remote_group_id)
                    .await
                    .unwrap();

            let guard = start_host_daemon_for_remote_user(
                &runtime_dir,
                "workspace-test",
                remote_user_id,
                remote_group_id,
                GitHttpsMode::ReadWrite,
                HostDaemonCliQueryPolicy::Disabled,
            )
            .await
            .unwrap();

            assert_eq!(mode(&runtime_dir), 0o711);

            drop(guard);
            existing.stop().await.unwrap();
        });
    }

    #[test]
    fn host_daemon_reuse_restarts_when_existing_owner_stops() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let temp = TempDir::new().unwrap();
        let runtime_dir = temp.path().join("runtime");

        runtime.block_on(async {
            let remote_user_id = if current_uid() == 20001 { 20002 } else { 20001 };
            let remote_group_id = if current_gid() == 20001 { 20002 } else { 20001 };
            let cli_query_policy = enabled_policy(&runtime_dir, "state-a");
            let existing = HostDaemon::start_for_remote_user_with_git_https_mode(
                &runtime_dir,
                remote_user_id,
                remote_group_id,
                GitHttpsMode::ReadWrite,
                cli_query_policy.clone(),
            )
            .await
            .unwrap();

            let guard = start_host_daemon_for_remote_user(
                &runtime_dir,
                "workspace-test",
                remote_user_id,
                remote_group_id,
                GitHttpsMode::ReadWrite,
                cli_query_policy,
            )
            .await
            .unwrap();
            let existing_identity = metadata_container_cli_identity(&runtime_dir);

            existing.stop().await.unwrap();

            crate::host::daemon::ensure_host_daemon_idle(&runtime_dir)
                .await
                .expect_err("a session is waiting to take over the socket");
            wait_for_socket(&runtime_dir.join("host-daemon.sock")).await;
            assert_eq!(mode(&runtime_dir), 0o711);
            assert_eq!(mode(&runtime_dir.join("host-daemon.sock")), 0o666);
            assert_eq!(
                metadata_container_cli_identity(&runtime_dir),
                existing_identity
            );

            guard.stop().await.unwrap();
            crate::host::daemon::ensure_host_daemon_idle(&runtime_dir)
                .await
                .unwrap();
        });
    }

    #[test]
    fn host_daemon_reuse_rejects_different_container_cli_policy_with_explicit_error() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let temp = TempDir::new().unwrap();
        let runtime_dir = temp.path().join("runtime");

        runtime.block_on(async {
            let remote_user_id = if current_uid() == 20001 { 20002 } else { 20001 };
            let remote_group_id = if current_gid() == 20001 { 20002 } else { 20001 };
            let existing =
                HostDaemon::start_for_remote_user(&runtime_dir, remote_user_id, remote_group_id)
                    .await
                    .unwrap();

            let error = start_host_daemon_for_remote_user(
                &runtime_dir,
                "workspace-test",
                remote_user_id,
                remote_group_id,
                GitHttpsMode::ReadWrite,
                enabled_policy(&runtime_dir, "state-a"),
            )
            .await
            .unwrap_err();

            assert!(format!("{error:#}").contains(
                "An active decune up session uses a different decune container CLI policy or daemon query context; stop all decune up sessions for this workspace and retry"
            ));

            existing.stop().await.unwrap();
        });
    }

    #[test]
    fn host_daemon_reuse_rejects_different_query_context_with_explicit_error() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let temp = TempDir::new().unwrap();
        let runtime_dir = temp.path().join("runtime");

        runtime.block_on(async {
            let remote_user_id = if current_uid() == 20001 { 20002 } else { 20001 };
            let remote_group_id = if current_gid() == 20001 { 20002 } else { 20001 };
            let existing = HostDaemon::start_for_remote_user_with_git_https_mode(
                &runtime_dir,
                remote_user_id,
                remote_group_id,
                GitHttpsMode::ReadWrite,
                enabled_policy(&runtime_dir, "state-a"),
            )
            .await
            .unwrap();

            let error = start_host_daemon_for_remote_user(
                &runtime_dir,
                "workspace-test",
                remote_user_id,
                remote_group_id,
                GitHttpsMode::ReadWrite,
                enabled_policy(&runtime_dir, "state-b"),
            )
            .await
            .unwrap_err();

            assert!(format!("{error:#}").contains(
                "An active decune up session uses a different decune container CLI policy or daemon query context; stop all decune up sessions for this workspace and retry"
            ));

            existing.stop().await.unwrap();
        });
    }

    #[test]
    fn host_daemon_reuse_reports_version_mismatch_for_unreadable_metadata() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let temp = TempDir::new().unwrap();
        let runtime_dir = temp.path().join("runtime");

        runtime.block_on(async {
            let remote_user_id = if current_uid() == 20001 { 20002 } else { 20001 };
            let remote_group_id = if current_gid() == 20001 { 20002 } else { 20001 };
            let existing =
                HostDaemon::start_for_remote_user(&runtime_dir, remote_user_id, remote_group_id)
                    .await
                    .unwrap();

            // Simulates metadata written by a decune version without the container_cli field.
            let metadata_path = runtime_dir.join("host-daemon.json");
            let mut metadata: serde_json::Value =
                serde_json::from_slice(&fs::read(&metadata_path).unwrap()).unwrap();
            metadata.as_object_mut().unwrap().remove("container_cli");
            fs::write(&metadata_path, serde_json::to_vec(&metadata).unwrap()).unwrap();

            let error = start_host_daemon_for_remote_user(
                &runtime_dir,
                "workspace-test",
                remote_user_id,
                remote_group_id,
                GitHttpsMode::ReadWrite,
                HostDaemonCliQueryPolicy::Disabled,
            )
            .await
            .unwrap_err();

            assert!(format!("{error:#}").contains(
                "An active decune up session uses an incompatible decune host daemon metadata or protocol version, possibly from a different decune version; stop all decune up sessions for this workspace and retry"
            ));

            existing.stop().await.unwrap();
        });
    }

    #[test]
    fn host_daemon_reuse_expands_access_when_remote_gid_changes() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let temp = TempDir::new().unwrap();
        let runtime_dir = temp.path().join("runtime");

        runtime.block_on(async {
            let remote_user_id = if current_uid() == 20001 { 20002 } else { 20001 };
            let group_access_gid = current_gid();
            let world_access_gid = if current_gid() == 20001 { 20002 } else { 20001 };
            let existing =
                HostDaemon::start_for_remote_user(&runtime_dir, remote_user_id, group_access_gid)
                    .await
                    .unwrap();

            assert_eq!(mode(&runtime_dir), 0o710);
            assert_eq!(mode(&runtime_dir.join("host-daemon.sock")), 0o660);

            let guard = start_host_daemon_for_remote_user(
                &runtime_dir,
                "workspace-test",
                remote_user_id,
                world_access_gid,
                GitHttpsMode::ReadWrite,
                HostDaemonCliQueryPolicy::Disabled,
            )
            .await
            .unwrap();

            assert_eq!(mode(&runtime_dir), 0o711);
            assert_eq!(mode(&runtime_dir.join("host-daemon.sock")), 0o666);

            drop(guard);
            existing.stop().await.unwrap();
        });
    }

    #[test]
    fn host_daemon_reuse_does_not_narrow_existing_access() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let temp = TempDir::new().unwrap();
        let runtime_dir = temp.path().join("runtime");

        runtime.block_on(async {
            let remote_user_id = if current_uid() == 20001 { 20002 } else { 20001 };
            let world_access_gid = if current_gid() == 20001 { 20002 } else { 20001 };
            let group_access_gid = current_gid();
            let existing =
                HostDaemon::start_for_remote_user(&runtime_dir, remote_user_id, world_access_gid)
                    .await
                    .unwrap();

            assert_eq!(mode(&runtime_dir), 0o711);
            assert_eq!(mode(&runtime_dir.join("host-daemon.sock")), 0o666);

            let guard = start_host_daemon_for_remote_user(
                &runtime_dir,
                "workspace-test",
                remote_user_id,
                group_access_gid,
                GitHttpsMode::ReadWrite,
                HostDaemonCliQueryPolicy::Disabled,
            )
            .await
            .unwrap();

            assert_eq!(mode(&runtime_dir), 0o711);
            assert_eq!(mode(&runtime_dir.join("host-daemon.sock")), 0o666);

            drop(guard);
            existing.stop().await.unwrap();
        });
    }

    #[test]
    fn host_daemon_reuse_requires_matching_git_https_mode() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let temp = TempDir::new().unwrap();
        let runtime_dir = temp.path().join("runtime");

        runtime.block_on(async {
            let remote_user_id = if current_uid() == 20001 { 20002 } else { 20001 };
            let remote_group_id = if current_gid() == 20001 { 20002 } else { 20001 };
            let existing =
                HostDaemon::start_for_remote_user(&runtime_dir, remote_user_id, remote_group_id)
                    .await
                    .unwrap();

            let error = start_host_daemon_for_remote_user(
                &runtime_dir,
                "workspace-test",
                remote_user_id,
                remote_group_id,
                GitHttpsMode::ReadOnly,
                HostDaemonCliQueryPolicy::Disabled,
            )
            .await
            .unwrap_err();

            assert!(
                format!("{error:#}").contains("decune host daemon socket is already in use"),
                "{error:#}"
            );

            existing.stop().await.unwrap();
        });
    }

    #[test]
    fn host_daemon_start_does_not_ignore_symlink_runtime_dir_with_active_socket() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let temp = TempDir::new().unwrap();
        let target_dir = temp.path().join("target-runtime");
        let runtime_dir = temp.path().join("runtime");
        fs::create_dir_all(&target_dir).unwrap();
        symlink(&target_dir, &runtime_dir).unwrap();

        runtime.block_on(async {
            let _listener = UnixListener::bind(target_dir.join("host-daemon.sock")).unwrap();

            let error = start_host_daemon_for_remote_user(
                &runtime_dir,
                "workspace-test",
                20001,
                20001,
                GitHttpsMode::ReadWrite,
                HostDaemonCliQueryPolicy::Disabled,
            )
            .await
            .unwrap_err();

            assert!(
                error
                    .to_string()
                    .contains("Failed to start decune host daemon for workspace: workspace-test")
            );
            assert!(
                format!("{error:#}")
                    .contains("decune host daemon runtime directory must not be a symlink")
            );
        });
    }

    #[test]
    fn host_daemon_start_does_not_reuse_active_socket_without_decune_metadata() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let temp = TempDir::new().unwrap();
        let runtime_dir = temp.path().join("runtime");
        fs::create_dir_all(&runtime_dir).unwrap();

        runtime.block_on(async {
            let _listener = UnixListener::bind(runtime_dir.join("host-daemon.sock")).unwrap();

            let error = start_host_daemon_for_remote_user(
                &runtime_dir,
                "workspace-test",
                20001,
                20001,
                GitHttpsMode::ReadWrite,
                HostDaemonCliQueryPolicy::Disabled,
            )
            .await
            .unwrap_err();

            assert!(
                error
                    .to_string()
                    .contains("Failed to start decune host daemon for workspace: workspace-test")
            );
            assert!(format!("{error:#}").contains("decune host daemon socket is already in use"));
        });
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    async fn wait_for_socket(socket_path: &Path) {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if UnixStream::connect(socket_path).await.is_ok() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "decune host daemon socket did not become connectable: {}",
                socket_path.display()
            )
        });
    }

    fn enabled_policy(runtime_dir: &Path, state_name: &str) -> HostDaemonCliQueryPolicy {
        HostDaemonCliQueryPolicy::enabled_for_test(
            "012345abcdef",
            runtime_dir.join(state_name),
            runtime_dir.to_path_buf(),
        )
    }

    fn metadata_container_cli_identity(runtime_dir: &Path) -> serde_json::Value {
        let metadata = fs::read(runtime_dir.join("host-daemon.json")).unwrap();
        serde_json::from_slice::<serde_json::Value>(&metadata).unwrap()["container_cli"].clone()
    }

    fn current_uid() -> u32 {
        // SAFETY: getuid has no preconditions, takes no pointers, and cannot fail.
        unsafe { libc::getuid() }
    }

    fn current_gid() -> u32 {
        // SAFETY: getgid has no preconditions, takes no pointers, and cannot fail.
        unsafe { libc::getgid() }
    }
}
