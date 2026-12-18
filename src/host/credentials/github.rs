use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions, TryLockError},
    io::{self, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, ensure};

use super::runtime::{GITHUB_CLI_CONFIG_TARGET, GITHUB_CLI_TOKEN_TARGET};
use crate::{
    docker::{
        client::DockerClient,
        exec::{ExecCommandSpec, exec_capture_output},
        user::ResolvedRemoteUser,
    },
    host::runtime::prepare_private_runtime_dir,
    ui,
    workspace::host_credentials_dir,
};

pub(crate) async fn lock_workspace(root: &Path) -> Result<File> {
    let directory = File::open(root)
        .with_context(|| format!("Failed to open workspace for locking: {}", root.display()))?;
    while !try_exclusive(&directory)? {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(directory)
}

pub(super) fn github_token_path(runtime_dir: &Path) -> PathBuf {
    host_credentials_dir(runtime_dir).join("github-token")
}

fn open_private(path: &Path, create: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o777 != 0o600 {
        return Err(io::Error::other("expected a regular file with mode 0600"));
    }
    Ok(file)
}

pub(crate) fn prepare_empty_github_token_mount(runtime_dir: &Path) -> Result<()> {
    prepare_private_runtime_dir(&host_credentials_dir(runtime_dir), "GitHub CLI")?;
    // Docker otherwise creates a root-owned directory for the nested file mount.
    prepare_private_runtime_dir(&runtime_dir.join("secrets"), "GitHub CLI mount")?;
    let path = github_token_path(runtime_dir);
    open_private(&path, true).with_context(|| {
        format!(
            "Failed to prepare GitHub CLI token mount: {}",
            path.display()
        )
    })?;
    Ok(())
}

fn read_token(runtime_dir: &Path) -> Result<Option<String>> {
    let path = github_token_path(runtime_dir);
    let token = open_private(&path, false)
        .and_then(io::read_to_string)
        .with_context(|| {
            format!(
                "Failed to read active GitHub CLI token file: {}",
                path.display()
            )
        })?;
    Ok((!token.is_empty()).then_some(token))
}

fn set_token(runtime_dir: &Path, token: &str) -> Result<()> {
    let path = github_token_path(runtime_dir);
    let write = || -> io::Result<()> {
        let mut file = open_private(&path, false)?;
        file.set_len(0)?;
        file.write_all(token.as_bytes())?;
        file.sync_all()
    };
    write().with_context(|| format!("Failed to update GitHub CLI token file: {}", path.display()))
}

fn try_exclusive(file: &File) -> Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(error)) => Err(error).context("Failed to lock credential session"),
    }
}

fn open_lease(runtime_dir: &Path, create: bool) -> Result<Option<File>> {
    let path = host_credentials_dir(runtime_dir).join("github-lease");
    match open_private(&path, create) {
        Ok(file) => Ok(Some(file)),
        Err(error) if !create && error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| {
            format!(
                "Failed to open GitHub CLI session lease: {}",
                path.display()
            )
        }),
    }
}

pub enum GithubCliJoin {
    Inactive,
    Active(GithubCliSession),
    DeferredShutdown(PendingShutdown),
}

pub enum GithubCliRelease {
    Shared,
    Idle,
    DeferredShutdown(PendingShutdown),
}

pub struct PendingShutdown(File);

impl PendingShutdown {
    pub(crate) fn complete(self) -> Result<()> {
        write_owner(&self.0, "")
    }
}

pub(crate) struct GithubCliSession {
    lease: File,
    token: Option<String>,
}

// Workspace locking serializes changes to the lease. A shared kernel lock is held for the entire
// use period, including exec, and is released automatically when a process dies.
impl GithubCliSession {
    pub(crate) async fn start(
        client: &DockerClient,
        runtime_dir: &Path,
        container: &str,
        remote_user: &ResolvedRemoteUser,
    ) -> Result<Self> {
        let lease = open_lease(runtime_dir, true)?.context("Missing GitHub CLI session lease")?;
        let token = if try_exclusive(&lease)? {
            clear_idle(client, runtime_dir, &lease).await?;
            write_owner(&lease, container)?;
            let initialized = match set_token(runtime_dir, "") {
                Ok(()) => initialize(client, runtime_dir, container, remote_user).await,
                Err(error) => Err(error),
            };
            let token = match initialized {
                Ok(token) => token,
                Err(error) => {
                    return cleanup_after_error(client, runtime_dir, container, &lease, error)
                        .await;
                }
            };
            if let Err(error) = lease
                .lock_shared()
                .context("Failed to join GitHub CLI session")
            {
                return cleanup_after_error(client, runtime_dir, container, &lease, error).await;
            }
            token
        } else {
            join(&lease, container)?;
            read_token(runtime_dir)?
        };
        Ok(Self { lease, token })
    }

    pub(crate) async fn join_active(
        client: &DockerClient,
        runtime_dir: &Path,
        container: &str,
    ) -> Result<GithubCliJoin> {
        let Some(lease) = open_lease(runtime_dir, false)? else {
            return Ok(GithubCliJoin::Inactive);
        };
        if try_exclusive(&lease)? {
            let (owner, pending) = read_owner(&lease)?;
            if pending && owner == container {
                clear(client, runtime_dir, container).await?;
                return Ok(GithubCliJoin::DeferredShutdown(PendingShutdown(lease)));
            }
            clear_idle_owner(client, runtime_dir, &lease, &owner).await?;
            return Ok(GithubCliJoin::Inactive);
        }
        join(&lease, container)?;
        Ok(GithubCliJoin::Active(Self {
            lease,
            token: read_token(runtime_dir)?,
        }))
    }

    pub(crate) fn request_shutdown(&self, container: &str) -> Result<()> {
        use std::os::unix::fs::FileExt as _;

        let (owner, pending) = read_owner(&self.lease)?;
        ensure!(
            owner == container,
            "GitHub CLI session owner changed before shutdown"
        );
        if !pending {
            self.lease
                .write_all_at(b"\nstop", owner.len() as u64)
                .context("Failed to record deferred shutdown")?;
        }
        Ok(())
    }

    pub(crate) fn token_for_redaction(&self) -> Option<String> {
        self.token.clone()
    }

    pub(crate) async fn finish(
        self,
        client: &DockerClient,
        runtime_dir: &Path,
        container: &str,
    ) -> Result<GithubCliRelease> {
        if !leave(&self.lease)? {
            return Ok(GithubCliRelease::Shared);
        }
        clear(client, runtime_dir, container).await?;
        let (owner, pending) = read_owner(&self.lease)?;
        ensure!(
            owner == container,
            "GitHub CLI session owner changed before cleanup"
        );
        if pending {
            return Ok(GithubCliRelease::DeferredShutdown(PendingShutdown(
                self.lease,
            )));
        }
        write_owner(&self.lease, "")?;
        Ok(GithubCliRelease::Idle)
    }
}

fn read_owner(lease: &File) -> Result<(String, bool)> {
    use std::os::unix::fs::FileExt as _;

    let mut bytes = [0; 128];
    let len = lease
        .read_at(&mut bytes, 0)
        .context("Failed to read GitHub CLI session owner")?;
    let entry = std::str::from_utf8(&bytes[..len]).context("Invalid GitHub CLI session owner")?;
    let owner = entry.strip_suffix("\nstop");
    Ok((owner.unwrap_or(entry).to_owned(), owner.is_some()))
}

fn write_owner(lease: &File, container: &str) -> Result<()> {
    use std::os::unix::fs::FileExt as _;

    lease
        .set_len(0)
        .context("Failed to reset GitHub CLI session owner")?;
    lease
        .write_all_at(container.as_bytes(), 0)
        .context("Failed to record GitHub CLI session owner")
}

fn join(lease: &File, container: &str) -> Result<()> {
    ensure!(
        read_owner(lease)?.0 == container,
        "Another container is using this workspace's GitHub CLI session"
    );
    lease
        .try_lock_shared()
        .context("Failed to join GitHub CLI session")
}

fn leave(lease: &File) -> Result<bool> {
    lease
        .unlock()
        .context("Failed to leave GitHub CLI session")?;
    try_exclusive(lease)
}

pub(crate) async fn clear_idle(
    client: &DockerClient,
    runtime_dir: &Path,
    lease: &File,
) -> Result<()> {
    let (owner, _) = read_owner(lease)?;
    clear_idle_owner(client, runtime_dir, lease, &owner).await
}

async fn clear_idle_owner(
    client: &DockerClient,
    runtime_dir: &Path,
    lease: &File,
    owner: &str,
) -> Result<()> {
    if !owner.is_empty() {
        clear(client, runtime_dir, owner).await?;
        write_owner(lease, "")?;
    }
    Ok(())
}

pub(crate) fn ensure_no_active_github_session(runtime_dir: &Path) -> Result<Option<File>> {
    let Some(lease) = open_lease(runtime_dir, false)? else {
        return Ok(None);
    };
    ensure!(
        try_exclusive(&lease)?,
        "A session is using GitHub CLI credentials for this workspace. Exit the session before stopping or recreating its container."
    );
    Ok(Some(lease))
}

pub(crate) fn remove_runtime_tokens(runtime_dir: &Path) -> Result<()> {
    for (directory, name) in [("secrets", "github-token"), ("gh-token", "token")] {
        let directory = runtime_dir.join(directory);
        match directory.symlink_metadata() {
            Ok(meta) => ensure!(
                meta.is_dir(),
                "Expected a GitHub CLI directory: {}",
                directory.display()
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "Failed to inspect GitHub CLI directory: {}",
                        directory.display()
                    )
                });
            }
        }
        let path = directory.join(name);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "Failed to remove stale GitHub CLI token: {}",
                        path.display()
                    )
                });
            }
        }
    }
    Ok(())
}

pub(crate) fn cleanup_github_cli_token_file(runtime_dir: &Path) -> Result<()> {
    let path = github_token_path(runtime_dir);
    match open_private(&path, false) {
        Ok(file) => file
            .set_len(0)
            .with_context(|| format!("Failed to clear GitHub CLI token file: {}", path.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error)
            .with_context(|| format!("Failed to open GitHub CLI token file: {}", path.display())),
    }
}

pub(crate) fn remove_github_cli_token_file(runtime_dir: &Path) -> Result<()> {
    cleanup_github_cli_token_file(runtime_dir)?;
    let path = github_token_path(runtime_dir);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error)
            .with_context(|| format!("Failed to remove GitHub CLI token file: {}", path.display())),
    }
}

async fn cleanup_after_error<T>(
    client: &DockerClient,
    runtime_dir: &Path,
    container: &str,
    lease: &File,
    error: anyhow::Error,
) -> Result<T> {
    match clear(client, runtime_dir, container)
        .await
        .and_then(|()| write_owner(lease, ""))
    {
        Ok(()) => Err(error),
        Err(cleanup) => Err(error.context(format!("GitHub CLI cleanup also failed: {cleanup:#}"))),
    }
}

async fn clear(client: &DockerClient, runtime_dir: &Path, container: &str) -> Result<()> {
    let token_result = cleanup_github_cli_token_file(runtime_dir);
    // Docker discards the tmpfs when the container stops.
    let config_result = match client.cli().inspect_container_if_present(container).await {
        Ok(Some(inspect))
            if inspect
                .state
                .as_ref()
                .is_some_and(|state| state.running == Some(true)) =>
        {
            reset_config_dir(client, container).await
        }
        Ok(_) => Ok(()),
        Err(error) => Err(error),
    };
    token_result.and(config_result)
}

async fn reset_config_dir(client: &DockerClient, container: &str) -> Result<()> {
    let script = r#"set -eu
test -d "$GH_CONFIG_DIR"
rm -rf -- "$GH_CONFIG_DIR"/* "$GH_CONFIG_DIR"/.[!.]* "$GH_CONFIG_DIR"/..?*
"#;
    let output = run_script(
        client,
        container,
        "root",
        "-c",
        script,
        &[],
        BTreeMap::new(),
    )
    .await
    .with_context(|| {
        format!("Failed to clear GitHub CLI config directory in container: {container}")
    })?;
    ensure!(
        output.exit_code == 0,
        "Failed to clear GitHub CLI config directory in container: {container}"
    );
    Ok(())
}

async fn initialize(
    client: &DockerClient,
    runtime_dir: &Path,
    container: &str,
    remote_user: &ResolvedRemoteUser,
) -> Result<Option<String>> {
    reset_config_dir(client, container).await?;
    let env = remote_user
        .home
        .as_ref()
        .map_or_else(BTreeMap::new, |home| {
            BTreeMap::from([("HOME".to_owned(), home.clone())])
        });
    let mut output = run_script(
        client,
        container,
        &remote_user.user,
        "-lc",
        "command -v gh",
        &[],
        env.clone(),
    )
    .await
    .with_context(|| format!("Failed to check for gh in container: {container}"))?;
    if matches!(output.exit_code, 1 | 127) {
        output = run_script(
            client,
            container,
            &remote_user.user,
            "-c",
            "command -v gh",
            &[],
            env,
        )
        .await
        .with_context(|| format!("Failed to check for gh in container: {container}"))?;
    }
    ensure!(
        matches!(output.exit_code, 0 | 1 | 127),
        "Failed to check for gh in container: {container}"
    );
    let gh = std::str::from_utf8(&output.stdout)
        .ok()
        .and_then(|text| text.lines().last())
        .map(str::trim);
    let Some(gh) = gh.filter(|path| output.exit_code == 0 && path.starts_with('/')) else {
        ui::warn(&format!(
            "GitHub CLI forwarding skipped: gh is unavailable in container {container}"
        ));
        return Ok(None);
    };
    let Some(token) = host_github_auth_token()? else {
        ui::warn("GitHub CLI forwarding skipped: host gh is unavailable or unauthenticated");
        return Ok(None);
    };
    set_token(runtime_dir, &token)?;

    // Keep credential storage inside the dedicated tmpfs. Feed the credential on stdin and
    // suppress gh output, which can contain credentials from third-party gh implementations.
    let owner = format!("{}:{}", remote_user.uid, remote_user.gid);
    let script = r#"set -eu
unset GH_TOKEN GITHUB_TOKEN GH_ENTERPRISE_TOKEN GITHUB_ENTERPRISE_TOKEN
"$1" auth login --with-token --hostname github.com --insecure-storage < "$2" >/dev/null 2>&1
chown -R "$3" "$GH_CONFIG_DIR"
chmod 700 "$GH_CONFIG_DIR"
"#;
    let output = run_script(
        client,
        container,
        "root",
        "-c",
        script,
        &[gh, GITHUB_CLI_TOKEN_TARGET, &owner],
        BTreeMap::new(),
    )
    .await
    .with_context(|| format!("Failed to configure GitHub CLI in container: {container}"))?;
    ensure!(
        output.exit_code == 0,
        "Failed to configure GitHub CLI in container: {container}"
    );
    Ok(Some(token))
}

async fn run_script(
    client: &DockerClient,
    container: &str,
    user: &str,
    flags: &str,
    script: &str,
    args: &[&str],
    mut env: BTreeMap<String, String>,
) -> Result<crate::docker::exec::ExecOutput> {
    env.insert(
        "GH_CONFIG_DIR".to_owned(),
        GITHUB_CLI_CONFIG_TARGET.to_owned(),
    );
    let mut command = vec![
        "/bin/sh".to_owned(),
        flags.to_owned(),
        script.to_owned(),
        "decune".to_owned(),
    ];
    command.extend(args.iter().map(|arg| (*arg).to_owned()));
    exec_capture_output(
        client,
        container,
        &ExecCommandSpec {
            command,
            user: Some(user.to_owned()),
            working_dir: None,
            env,
            redactions: Vec::new(),
            tty: false,
        },
    )
    .await
}

fn host_github_auth_token() -> Result<Option<String>> {
    let output = match Command::new("gh")
        .args(["auth", "token", "--hostname", "github.com"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        Ok(output) => output,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("Failed to run host gh auth token"),
    };
    if !output.status.success() {
        return Ok(None);
    }
    let token = String::from_utf8(output.stdout)
        .map_err(|error| error.utf8_error())
        .context("Host gh auth token returned invalid UTF-8")?;
    let token = token.trim_end_matches(['\r', '\n']);
    Ok((!token.is_empty()).then(|| format!("{token}\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_leases_prevent_other_sessions_from_rewriting_the_token() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = temp.path().join("runtime");
        prepare_empty_github_token_mount(&runtime).unwrap();
        set_token(&runtime, "example-token\n").unwrap();
        let first = open_lease(&runtime, true).unwrap().unwrap();
        assert!(try_exclusive(&first).unwrap());
        write_owner(&first, "container-a").unwrap();
        first.lock_shared().unwrap();

        let second = open_lease(&runtime, false).unwrap().unwrap();
        assert!(!try_exclusive(&second).unwrap());
        join(&second, "container-a").unwrap();
        let other = open_lease(&runtime, false).unwrap().unwrap();
        assert!(join(&other, "other-container").is_err());
        // A concurrent fork can retain a copy until exec closes it.
        let _inherited = second.try_clone().unwrap();
        assert!(!leave(&first).unwrap());
        assert!(ensure_no_active_github_session(&runtime).is_err());
        assert_eq!(
            std::fs::read_to_string(github_token_path(&runtime)).unwrap(),
            "example-token\n"
        );
        assert!(leave(&second).unwrap());
        second.unlock().unwrap();
        let _last = ensure_no_active_github_session(&runtime).unwrap();
        cleanup_github_cli_token_file(&runtime).unwrap();
        assert_eq!(
            std::fs::metadata(github_token_path(&runtime))
                .unwrap()
                .len(),
            0
        );
        assert!(!github_token_path(&runtime).starts_with(&runtime));
    }

    #[test]
    fn cleanup_can_recover_a_lease_released_by_a_crashed_process() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = temp.path().join("runtime");
        prepare_empty_github_token_mount(&runtime).unwrap();
        let lease_path = host_credentials_dir(&runtime).join("github-lease");
        let lease = open_lease(&runtime, true).unwrap().unwrap();
        write_owner(&lease, "container-a").unwrap();
        drop(lease);
        set_token(&runtime, "leftover\n").unwrap();

        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "host::credentials::github::tests::crash_lease_child",
                "--nocapture",
            ])
            .env("DECUNE_TEST_CRASH_LEASE", &lease_path)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        {
            use std::io::BufRead as _;
            let output = std::io::BufReader::new(child.stdout.take().unwrap());
            assert!(
                output
                    .lines()
                    .map_while(Result::ok)
                    .any(|line| line == "lease held")
            );
        }
        let before_crash = ensure_no_active_github_session(&runtime);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(before_crash.is_err());
        let recovered = ensure_no_active_github_session(&runtime).unwrap().unwrap();
        assert_eq!(
            read_owner(&recovered).unwrap(),
            ("container-a".to_owned(), false)
        );
        cleanup_github_cli_token_file(&runtime).unwrap();
        assert_eq!(
            std::fs::metadata(github_token_path(&runtime))
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn crash_lease_child() {
        let Some(path) = std::env::var_os("DECUNE_TEST_CRASH_LEASE") else {
            return;
        };
        let file = open_private(Path::new(&path), false).unwrap();
        file.lock_shared().unwrap();
        println!("lease held");
        std::io::stdout().flush().unwrap();
        std::thread::park();
    }
}
