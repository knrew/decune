use crate::harness::*;

#[test]
fn up_reuses_feature_installed_gh_with_numeric_user() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.copy_fixture_dir("compose/features").unwrap();
    workspace.write_file(
        ".devcontainer/devcontainer.json",
        r#"{"image":"alpine:3.20","remoteUser":"0:0","features":{"./features/local-marker":{}}}"#,
    ).unwrap();
    workspace.write_file(
        ".devcontainer/features/local-marker/install.sh",
        "set -eu\nprintf '%s\\n' '#!/bin/sh' 'exit 0' > /usr/local/bin/gh\nchmod +x /usr/local/bin/gh\n",
    ).unwrap();
    let host_tools = support::TempWorkspace::new().unwrap();
    let path = fake_gh_token_path(&host_tools);
    with_clean_workspace_containers_and_images(workspace.path(), || {
        write_global_host_config("github_cli = true");
        let up = || {
            decune()
                .args(["up", "--detach"])
                .arg(workspace.path())
                .env("PATH", &path)
                .env("HTTPS_PROXY", "http://127.0.0.1:1")
                .env("NO_PROXY", "")
                .assert()
                .success()
                .stderr(predicate::str::contains("Adding GitHub CLI Feature").not())
        };
        up();
        let id = workspace_container_id(workspace.path());
        up().stderr(predicate::str::contains("Reusing running dev container"))
            .stderr(predicate::str::contains("Building Docker image").not());
        assert_workspace_container_id(workspace.path(), &id);
    });
}

#[test]
fn up_detach_reports_missing_gh_without_querying_host_or_installing_feature() {
    let workspace = support::TempWorkspace::new().unwrap();
    let host_tools = support::TempWorkspace::new().unwrap();
    let path_roots = tempfile::tempdir().unwrap();
    let runtime_home = path_roots.path().join("runtime");
    let state_home = path_roots.path().join("state");
    workspace.create_dir(".devcontainer").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "build": {
                "dockerfile": "Dockerfile"
              }
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            r"
            FROM alpine:3.20
            ",
        )
        .unwrap();
    write_global_host_config("github_cli = true");
    let fake_path = fake_gh_token_path(&host_tools);
    let workspace_root = workspace.path().canonicalize().unwrap();
    let workspace_id = workspace_id(&workspace_root);
    let runtime_dir = runtime_home.join("decune").join(&workspace_id);
    let state_file = state_home
        .join("decune")
        .join(&workspace_id)
        .join("state.toml");
    let github_token_file = runtime_dir.with_extension("auth").join("github-token");
    let host_daemon_socket = runtime_dir.join("host-daemon.sock");
    with_clean_workspace_containers_and_images(&workspace_root, || {
        decune()
            .env("PATH", &fake_path)
            .env("XDG_RUNTIME_DIR", &runtime_home)
            .env("XDG_STATE_HOME", &state_home)
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(
                "Notice: GitHub credential forwarding is enabled",
            ))
            .stderr(predicate::str::contains(
                "Warning: GitHub CLI forwarding skipped",
            ))
            .stderr(predicate::str::contains("Building Docker image"))
            .stderr(predicate::str::contains("Started dev container"))
            .stderr(predicate::str::contains("github-test-secret").not());

        assert_github_token_not_leaked(
            &workspace_root,
            &github_token_file,
            &host_daemon_socket,
            &state_file,
        );
    });
}

fn assert_github_token_not_leaked(
    workspace_root: &Path,
    github_token_file: &Path,
    host_daemon_socket: &Path,
    state_file: &Path,
) {
    let inspect = inspect_single_workspace_container(workspace_root).must();
    let config = inspect.config.unwrap_or_default();
    let env = config.env.unwrap_or_default();
    assert!(
        env.iter()
            .all(|entry| !entry.contains("github-test-secret"))
    );
    let labels = config.labels.unwrap_or_default();
    assert!(
        labels
            .values()
            .all(|value| !value.contains("github-test-secret"))
    );
    assert!(
        labels
            .get("decune.config_hash")
            .is_some_and(|hash| !hash.contains("github-test-secret"))
    );
    let logs = workspace_container_logs(workspace_root).must();
    assert!(!logs.contains("github-test-secret"));
    assert_github_token_not_leaked_in_images(workspace_root);
    assert_eq!(fs::read_to_string(github_token_file).must(), "");
    assert_eq!(
        fs::metadata(github_token_file).must().permissions().mode() & 0o777,
        0o600
    );
    assert!(!host_daemon_socket.exists());
    assert!(
        !fs::read_to_string(state_file)
            .must()
            .contains("github-test-secret")
    );
}

fn assert_github_token_not_leaked_in_images(workspace_root: &Path) {
    let images = workspace_images(workspace_root).must();
    assert!(
        images
            .iter()
            .all(|image| !image.contains("github-test-secret"))
    );
    for image in images {
        let inspect = inspect_image(&image).must();
        let labels = inspect.config.and_then(|config| config.labels);
        assert!(
            labels
                .unwrap_or_default()
                .values()
                .all(|value| !value.contains("github-test-secret"))
        );
    }
}

fn fake_gh_token_path(host_tools: &support::TempWorkspace) -> std::ffi::OsString {
    fake_gh_path(host_tools, "cli/fake-bin/gh-auth-token.sh")
}

fn fake_gh_token_file_path(host_tools: &support::TempWorkspace) -> std::ffi::OsString {
    fake_gh_path(host_tools, "cli/fake-bin/gh-auth-token-file.sh")
}

#[test]
fn up_detach_does_not_run_remote_profile_as_root_during_github_cli_setup() {
    let workspace = support::TempWorkspace::new().unwrap();
    let host_tools = support::TempWorkspace::new().unwrap();
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            format!(
                r#"
            FROM alpine:3.20
            RUN addgroup -g {gid} decunegrp \
              && adduser -D -u {uid} -G decunegrp -h /home/decune decune \
              && printf '%s\n' \
                'if [ "$(id -u)" = 0 ] && [ -r /run/decune/secrets/github-token ]; then' \
                '  cat /run/decune/secrets/github-token > /tmp/decune-profile-leak' \
                'fi' \
                >/home/decune/.profile \
              && chown decune:decunegrp /home/decune/.profile \
              && printf '%s\n' \
                '#!/bin/sh' \
                'set -eu' \
                'if [ "$1" = auth ] && [ "$2" = login ]; then' \
                '  test "${{GH_CONFIG_DIR:-}}" = /run/decune/gh' \
                '  mkdir -p "$GH_CONFIG_DIR"' \
                '  test -r /run/decune/secrets/github-token' \
                '  cat > "$GH_CONFIG_DIR/token"' \
                '  exit 0' \
                'fi' \
                'echo "unexpected fake gh command: $*" >&2' \
                'exit 91' \
                >/usr/local/bin/gh \
              && chmod +x /usr/local/bin/gh
            "#,
                uid = current_uid(),
                gid = current_gid(),
            ),
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "build": {
                "dockerfile": "Dockerfile"
              },
              "remoteUser": "decune"
            }
            "#,
        )
        .unwrap();
    write_global_host_config("github_cli = true");
    let fake_path = fake_gh_token_path(&host_tools);
    let workspace_root = workspace.path().canonicalize().unwrap();
    with_clean_workspace_containers_and_images(&workspace_root, || {
        decune()
            .env("PATH", &fake_path)
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"))
            .stderr(predicate::str::contains("github-test-secret").not());

        exec_single_workspace_container(
            &workspace_root,
            ["test", "!", "-f", "/tmp/decune-profile-leak"],
        )
        .must();
    });
}

#[test]
fn up_detach_uses_remote_user_login_path_for_github_cli_setup() {
    let workspace = support::TempWorkspace::new().unwrap();
    let host_tools = support::TempWorkspace::new().unwrap();
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            format!(
                r#"
            FROM alpine:3.20
            RUN addgroup -g {gid} decunegrp \
              && adduser -D -u {uid} -G decunegrp -h /home/decune decune \
              && mkdir -p /home/decune/.local/bin \
              && printf '%s\n' \
                'export PATH="$HOME/.local/bin:$PATH"' \
                >/home/decune/.profile \
              && printf '%s\n' \
                '#!/bin/sh' \
                'set -eu' \
                'if [ "$1" = auth ] && [ "$2" = login ]; then' \
                '  test "${{GH_CONFIG_DIR:-}}" = /run/decune/gh' \
                '  mkdir -p "$GH_CONFIG_DIR"' \
                '  test -r /run/decune/secrets/github-token' \
                '  if sh -c "printf bad >> /run/decune/secrets/github-token" 2>/dev/null; then exit 92; fi' \
                '  cat > "$GH_CONFIG_DIR/token"' \
                '  exit 0' \
                'fi' \
                'if [ "$1" = auth ] && [ "$2" = status ]; then' \
                '  test "${{GH_CONFIG_DIR:-}}" = /run/decune/gh' \
                '  test -w "$GH_CONFIG_DIR"' \
                '  grep -qx "$(printf %s%s github-test -secret)" "$GH_CONFIG_DIR/token"' \
                '  exit 0' \
                'fi' \
                'echo "unexpected fake gh command: $*" >&2' \
                'exit 91' \
                >/home/decune/.local/bin/gh \
              && chmod +x /home/decune/.local/bin/gh \
              && chown -R decune:decunegrp /home/decune
            "#,
                uid = current_uid(),
                gid = current_gid(),
            ),
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "build": {
                "dockerfile": "Dockerfile"
              },
              "remoteUser": "decune",
              "userEnvProbe": "loginShell",
              "postStartCommand": "test \"$(id -un)\" = decune && gh auth status"
            }
            "#,
        )
        .unwrap();
    write_global_host_config("github_cli = true");
    let fake_path = fake_gh_token_path(&host_tools);
    let workspace_root = workspace.path().canonicalize().unwrap();
    with_clean_workspace_containers_and_images(&workspace_root, || {
        decune()
            .env("PATH", &fake_path)
            .env_remove("SSH_AUTH_SOCK")
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"))
            .stderr(predicate::str::contains("github-test-secret").not());
    });
}

#[test]
fn up_detach_reuses_dockerfile_container_without_github_cli_probe_build() {
    let workspace = support::TempWorkspace::new().unwrap();
    let host_tools = support::TempWorkspace::new().unwrap();
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            r#"
            FROM alpine:3.20
            COPY build-state /tmp/build-state
            RUN test "$(cat /tmp/build-state)" = ok
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "build": {
                "dockerfile": "Dockerfile"
              }
            }
            "#,
        )
        .unwrap();
    write_global_host_config("github_cli = true");
    workspace
        .write_file(".devcontainer/build-state", "ok\n")
        .unwrap();
    let fake_path = fake_gh_token_path(&host_tools);
    let workspace_root = workspace.path().canonicalize().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
        cleanup_workspace_images(&workspace_root).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .env("PATH", &fake_path)
            .env_remove("SSH_AUTH_SOCK")
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"))
            .stderr(predicate::str::contains("github-test-secret").not());

        let first_id = runtime.block_on(async {
            inspect_single_workspace_container(&workspace_root)
                .unwrap()
                .id
                .unwrap()
        });

        decune()
            .env("PATH", &fake_path)
            .env_remove("SSH_AUTH_SOCK")
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Reusing running dev container"))
            .stderr(predicate::str::contains("Building Docker image").not())
            .stderr(predicate::str::contains("github-test-secret").not());

        runtime.block_on(async {
            let inspect = inspect_single_workspace_container(&workspace_root).unwrap();
            assert_eq!(inspect.id.as_deref(), Some(first_id.as_str()));
        });
    });

    runtime.block_on(async {
        let container_cleanup = cleanup_workspace_containers(&workspace_root);
        let image_cleanup = cleanup_workspace_images(&workspace_root);
        container_cleanup.and(image_cleanup).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn up_detach_sets_github_cli_config_for_nonroot_remote_user() {
    let workspace = support::TempWorkspace::new().unwrap();
    let host_tools = support::TempWorkspace::new().unwrap();
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            format!(
                r#"
            FROM alpine:3.20
            RUN addgroup -g {gid} decunegrp \
              && adduser -D -u {uid} -G decunegrp -h /home/decune decune \
              && printf '%s\n' \
              '#!/bin/sh' \
              'set -eu' \
              'if [ "$1" = auth ] && [ "$2" = login ]; then' \
              '  test "${{GH_CONFIG_DIR:-}}" = /run/decune/gh' \
              '  mkdir -p "$GH_CONFIG_DIR"' \
              '  test -r /run/decune/secrets/github-token' \
              '  if sh -c "printf bad >> /run/decune/secrets/github-token" 2>/dev/null; then exit 92; fi' \
              '  cat > "$GH_CONFIG_DIR/token"' \
              '  exit 0' \
              'fi' \
              'if [ "$1" = auth ] && [ "$2" = status ]; then' \
              '  test "${{GH_CONFIG_DIR:-}}" = /run/decune/gh' \
              '  test -w "$GH_CONFIG_DIR"' \
              '  grep -qx "$(printf %s%s github-test -secret)" "$GH_CONFIG_DIR/token"' \
              '  exit 0' \
              'fi' \
              'echo "unexpected fake gh command: $*" >&2' \
              'exit 91' \
              >/usr/local/bin/gh \
              && chmod +x /usr/local/bin/gh
            "#,
                uid = current_uid(),
                gid = current_gid(),
            ),
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "build": {
                "dockerfile": "Dockerfile"
              },
              "remoteUser": "decune",
              "postStartCommand": "test \"$(id -un)\" = decune && gh auth status"
            }
            "#,
        )
        .unwrap();
    write_global_host_config("github_cli = true");
    let fake_path = fake_gh_token_path(&host_tools);
    let workspace_root = workspace.path().canonicalize().unwrap();
    with_clean_workspace_containers_and_images(&workspace_root, || {
        decune()
            .env("PATH", &fake_path)
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"))
            .stderr(predicate::str::contains("github-test-secret").not());

        assert_github_cli_config_env(&workspace_root);
    });
}

fn assert_github_cli_config_env(workspace_root: &Path) {
    let inspect = inspect_single_workspace_container(workspace_root).must();
    let env = inspect.config.unwrap_or_default().env.unwrap_or_default();
    assert!(
        env.iter()
            .any(|entry| entry == "GH_CONFIG_DIR=/run/decune/gh")
    );
    assert!(
        env.iter()
            .all(|entry| !entry.contains("github-test-secret"))
    );
}

#[test]
fn up_detach_sets_github_cli_config_when_remote_user_uid_differs_from_host_uid() {
    let workspace = support::TempWorkspace::new().unwrap();
    let host_tools = support::TempWorkspace::new().unwrap();
    let remote_user_id = if current_uid() == 20001 { 20002 } else { 20001 };
    let remote_group_id = if current_gid() == 20001 { 20002 } else { 20001 };
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            format!(
                r#"
            FROM alpine:3.20
            RUN addgroup -g {remote_group_id} decunegrp \
              && adduser -D -u {remote_user_id} -G decunegrp -h /home/decune decune \
              && printf '%s\n' \
              '#!/bin/sh' \
              'set -eu' \
              'if [ "$1" = auth ] && [ "$2" = login ]; then' \
              '  test "${{GH_CONFIG_DIR:-}}" = /run/decune/gh' \
              '  mkdir -p "$GH_CONFIG_DIR"' \
              '  test -r /run/decune/secrets/github-token' \
              '  if sh -c "printf bad >> /run/decune/secrets/github-token" 2>/dev/null; then exit 92; fi' \
              '  cat > "$GH_CONFIG_DIR/token"' \
              '  exit 0' \
              'fi' \
              'if [ "$1" = auth ] && [ "$2" = status ]; then' \
              '  test "${{GH_CONFIG_DIR:-}}" = /run/decune/gh' \
              '  test -w "$GH_CONFIG_DIR"' \
              '  grep -qx "$(printf %s%s github-test -secret)" "$GH_CONFIG_DIR/token"' \
              '  exit 0' \
              'fi' \
              'echo "unexpected fake gh command: $*" >&2' \
              'exit 91' \
              >/usr/local/bin/gh \
              && chmod +x /usr/local/bin/gh
            "#,
            ),
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "build": {
                "dockerfile": "Dockerfile"
              },
              "remoteUser": "decune",
              "updateRemoteUserUID": false,
              "postStartCommand": "test \"$(id -un)\" = decune && gh auth status"
            }
            "#,
        )
        .unwrap();
    write_global_host_config("github_cli = true");
    let fake_path = fake_gh_token_path(&host_tools);
    let workspace_root = workspace.path().canonicalize().unwrap();

    with_clean_workspace_containers_and_images(&workspace_root, || {
        decune()
            .env("PATH", &fake_path)
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"))
            .stderr(predicate::str::contains("github-test-secret").not());

        assert_github_cli_config_env_and_labels(&workspace_root);
    });
}

fn assert_github_cli_config_env_and_labels(workspace_root: &Path) {
    let inspect = inspect_single_workspace_container(workspace_root).must();
    let config = inspect.config.unwrap_or_default();
    let env = config.env.unwrap_or_default();
    assert!(
        env.iter()
            .any(|entry| entry == "GH_CONFIG_DIR=/run/decune/gh")
    );
    assert!(
        env.iter()
            .all(|entry| !entry.contains("github-test-secret"))
    );
    let labels = config.labels.unwrap_or_default();
    assert!(
        labels
            .values()
            .all(|value| !value.contains("github-test-secret"))
    );
}

fn workspace_container_id(workspace_root: &Path) -> String {
    inspect_single_workspace_container(workspace_root)
        .must()
        .id
        .must_msg("workspace container should include an id")
}

fn assert_workspace_container_id(workspace_root: &Path, expected_id: &str) {
    let inspect = inspect_single_workspace_container(workspace_root).must();
    assert_eq!(inspect.id.as_deref(), Some(expected_id));
}

fn assert_running_container_has_no_github_token(workspace_root: &Path) {
    exec_single_workspace_container(
        workspace_root,
        [
            "sh",
            "-c",
            "test ! -s /run/decune/secrets/github-token && test ! -e /run/decune/gh/token",
        ],
    )
    .must();
}

#[test]
fn up_detach_reuses_github_cli_source_container_when_source_tag_is_removed() {
    let workspace = support::TempWorkspace::new().unwrap();
    let host_tools = support::TempWorkspace::new().unwrap();
    let cache_home = tempfile::tempdir().unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let source_image = format!(
        "localhost:9/decune-test/github-cli-source-{}:latest",
        workspace_id(&workspace_root)
    );
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            format!(
                r#"
            {{
              "image": "{source_image}"
            }}
            "#
            ),
        )
        .unwrap();
    write_global_host_config("github_cli = true");
    write_fake_github_cli_feature_cache(
        &workspace_root,
        cache_home.path(),
        "sha256:4444444444444444444444444444444444444444444444444444444444444444",
        "#!/bin/sh\nset -eu\necho 'github-cli Feature should not be installed' >&2\nexit 72\n",
    );
    let fake_path = fake_gh_token_path(&host_tools);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
        cleanup_workspace_images(&workspace_root).unwrap();
        remove_image_if_exists(&source_image).unwrap();
        create_image_with_github_cli(&source_image).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .env("PATH", &fake_path)
            .env("XDG_CACHE_HOME", cache_home.path())
            .env_remove("SSH_AUTH_SOCK")
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"))
            .stderr(predicate::str::contains("github-test-secret").not());

        let first_id = runtime.block_on(async {
            let inspect = inspect_single_workspace_container(&workspace_root).unwrap();
            assert!(inspect_has_env(&inspect, "GH_CONFIG_DIR=/run/decune/gh"));
            inspect.id.unwrap()
        });

        runtime.block_on(async {
            remove_image_if_exists(&source_image).unwrap();
        });

        decune()
            .env("PATH", &fake_path)
            .env("XDG_CACHE_HOME", cache_home.path())
            .env_remove("SSH_AUTH_SOCK")
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Reusing running dev container"))
            .stderr(predicate::str::contains("github-test-secret").not());

        runtime.block_on(async {
            let inspect = inspect_single_workspace_container(&workspace_root).unwrap();
            assert_eq!(inspect.id.as_deref(), Some(first_id.as_str()));
            assert!(inspect_has_env(&inspect, "GH_CONFIG_DIR=/run/decune/gh"));
        });
    });

    runtime.block_on(async {
        let container_cleanup = cleanup_workspace_containers(&workspace_root);
        let workspace_image_cleanup = cleanup_workspace_images(&workspace_root);
        let source_image_cleanup = remove_image_if_exists(&source_image);
        container_cleanup
            .and(workspace_image_cleanup)
            .and(source_image_cleanup)
            .unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn up_detach_detects_github_cli_from_container_env_path() {
    let workspace = support::TempWorkspace::new().unwrap();
    let host_tools = support::TempWorkspace::new().unwrap();
    let cache_home = tempfile::tempdir().unwrap();
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            r#"
            FROM alpine:3.20
            RUN mkdir -p /opt/gh/bin \
              && printf '%s\n' \
                '#!/bin/sh' \
                'set -eu' \
                'if [ "$1" = auth ] && [ "$2" = login ]; then' \
                '  test "${GH_CONFIG_DIR:-}" = /run/decune/gh' \
                '  mkdir -p "$GH_CONFIG_DIR"' \
                '  test -r /run/decune/secrets/github-token' \
                '  if sh -c "printf bad >> /run/decune/secrets/github-token" 2>/dev/null; then exit 92; fi' \
                '  cat > "$GH_CONFIG_DIR/token"' \
                '  exit 0' \
                'fi' \
                'echo "unexpected fake gh command: $*" >&2' \
                'exit 91' \
                >/opt/gh/bin/gh \
              && chmod +x /opt/gh/bin/gh
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "build": {
                "dockerfile": "Dockerfile"
              },
              "containerEnv": {
                "PATH": "/opt/gh/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
              }
            }
            "#,
        )
        .unwrap();
    write_global_host_config("github_cli = true");
    let workspace_root = workspace.path().canonicalize().unwrap();
    write_fake_github_cli_feature_cache(
        &workspace_root,
        cache_home.path(),
        "sha256:2222222222222222222222222222222222222222222222222222222222222222",
        "#!/bin/sh\nset -eu\necho 'github-cli Feature should not be installed' >&2\nexit 72\n",
    );
    let fake_path = fake_gh_token_path(&host_tools);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
        cleanup_workspace_images(&workspace_root).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .env("PATH", &fake_path)
            .env("XDG_CACHE_HOME", cache_home.path())
            .env_remove("SSH_AUTH_SOCK")
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"))
            .stderr(predicate::str::contains("github-test-secret").not());
    });

    runtime.block_on(async {
        let container_cleanup = cleanup_workspace_containers(&workspace_root);
        let image_cleanup = cleanup_workspace_images(&workspace_root);
        container_cleanup.and(image_cleanup).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn up_detach_expands_container_env_remote_user_home_path_before_github_cli_probe() {
    let workspace = support::TempWorkspace::new().unwrap();
    let host_tools = support::TempWorkspace::new().unwrap();
    let cache_home = tempfile::tempdir().unwrap();
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            r#"
            FROM alpine:3.20
            RUN adduser -D decune \
              && mkdir -p /home/decune/.local/bin \
              && printf '%s\n' \
                '#!/bin/sh' \
                'set -eu' \
                'if [ "$1" = auth ] && [ "$2" = login ]; then' \
                '  test "${GH_CONFIG_DIR:-}" = /run/decune/gh' \
                '  mkdir -p "$GH_CONFIG_DIR"' \
                '  test -r /run/decune/secrets/github-token' \
                '  if sh -c "printf bad >> /run/decune/secrets/github-token" 2>/dev/null; then exit 92; fi' \
                '  cat > "$GH_CONFIG_DIR/token"' \
                '  exit 0' \
                'fi' \
                'if [ "$1" = auth ] && [ "$2" = setup-git ]; then' \
                '  test "${GH_CONFIG_DIR:-}" = /run/decune/gh' \
                '  test "$(id -un)" = decune' \
                '  exit 0' \
                'fi' \
                'echo "unexpected fake gh command: $*" >&2' \
                'exit 91' \
                >/home/decune/.local/bin/gh \
              && chmod +x /home/decune/.local/bin/gh
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "build": {
                "dockerfile": "Dockerfile"
              },
              "remoteUser": "decune",
              "containerEnv": {
                "PATH": "${remoteUserHome}/.local/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
              }
            }
            "#,
        )
        .unwrap();
    write_global_host_config("github_cli = true");
    let workspace_root = workspace.path().canonicalize().unwrap();
    write_fake_github_cli_feature_cache(
        &workspace_root,
        cache_home.path(),
        "sha256:3333333333333333333333333333333333333333333333333333333333333333",
        "#!/bin/sh\nset -eu\necho 'github-cli Feature should not be installed' >&2\nexit 72\n",
    );
    let fake_path = fake_gh_token_path(&host_tools);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
        cleanup_workspace_images(&workspace_root).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .env("PATH", &fake_path)
            .env("XDG_CACHE_HOME", cache_home.path())
            .env_remove("SSH_AUTH_SOCK")
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"))
            .stderr(predicate::str::contains("github-test-secret").not());
    });

    runtime.block_on(async {
        let container_cleanup = cleanup_workspace_containers(&workspace_root);
        let image_cleanup = cleanup_workspace_images(&workspace_root);
        container_cleanup.and(image_cleanup).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn up_detach_refreshes_github_cli_token_when_reusing_stopped_container() {
    let workspace = support::TempWorkspace::new().unwrap();
    let host_tools = support::TempWorkspace::new().unwrap();
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            r#"
            FROM alpine:3.20
            RUN printf '%s\n' \
              '#!/bin/sh' \
              'set -eu' \
              'if [ "$1" = auth ] && [ "$2" = login ]; then' \
              '  test "${GH_CONFIG_DIR:-}" = /run/decune/gh' \
              '  mkdir -p "$GH_CONFIG_DIR"' \
              '  test -r /run/decune/secrets/github-token' \
              '  if sh -c "printf bad >> /run/decune/secrets/github-token" 2>/dev/null; then exit 92; fi' \
              '  cat > "$GH_CONFIG_DIR/token"' \
              '  exit 0' \
              'fi' \
              'echo "unexpected fake gh command: $*" >&2' \
              'exit 91' \
              >/usr/local/bin/gh \
              && chmod +x /usr/local/bin/gh
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "build": {
                "dockerfile": "Dockerfile"
              },
              "workspaceMount": "source=${localWorkspaceFolder},target=/workspace,type=bind",
              "workspaceFolder": "/workspace",
              "postStartCommand": "test \"${GH_CONFIG_DIR:-}\" = /run/decune/gh && grep -qx \"$(cat /workspace/expected-token)\" \"$GH_CONFIG_DIR/token\""
            }
            "#,
        )
        .unwrap();
    write_global_host_config("github_cli = true");
    workspace
        .write_file("expected-token", "first-secret\n")
        .unwrap();
    let host_token_path = host_tools.write_file("token", "first-secret\n").unwrap();
    let fake_path = fake_gh_token_file_path(&host_tools);
    let workspace_root = workspace.path().canonicalize().unwrap();
    with_clean_workspace_containers_and_images(&workspace_root, || {
        decune()
            .env("PATH", &fake_path)
            .env("DECUNE_TEST_GH_TOKEN_FILE", &host_token_path)
            .env_remove("SSH_AUTH_SOCK")
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"))
            .stderr(predicate::str::contains("first-secret").not());

        let first_id = workspace_container_id(&workspace_root);

        decune()
            .arg("down")
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Stopped dev container"));

        fs::write(&host_token_path, "second-secret\n").unwrap();
        workspace
            .write_file("expected-token", "second-secret\n")
            .unwrap();

        decune()
            .env("PATH", &fake_path)
            .env("DECUNE_TEST_GH_TOKEN_FILE", &host_token_path)
            .env_remove("SSH_AUTH_SOCK")
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started existing dev container"))
            .stderr(predicate::str::contains("second-secret").not());

        assert_workspace_container_id(&workspace_root, &first_id);
    });
}

#[test]
fn up_detach_refreshes_github_cli_token_when_reusing_running_container() {
    let workspace = support::TempWorkspace::new().unwrap();
    let host_tools = support::TempWorkspace::new().unwrap();
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            r#"
            FROM alpine:3.20
            RUN printf '%s\n' \
              '#!/bin/sh' \
              'set -eu' \
              'if [ "$1" = auth ] && [ "$2" = login ]; then' \
              '  test "${GH_CONFIG_DIR:-}" = /run/decune/gh' \
              '  mkdir -p "$GH_CONFIG_DIR"' \
              '  test -r /run/decune/secrets/github-token' \
              '  if sh -c "printf bad >> /run/decune/secrets/github-token" 2>/dev/null; then exit 92; fi' \
              '  cat > "$GH_CONFIG_DIR/token"' \
              '  exit 0' \
              'fi' \
              'echo "unexpected fake gh command: $*" >&2' \
              'exit 91' \
              >/usr/local/bin/gh \
              && chmod +x /usr/local/bin/gh
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "build": {
                "dockerfile": "Dockerfile"
              },
              "workspaceMount": "source=${localWorkspaceFolder},target=/workspace,type=bind",
              "workspaceFolder": "/workspace",
              "postStartCommand": "test \"${GH_CONFIG_DIR:-}\" = /run/decune/gh && grep -qx \"$(cat /workspace/expected-token)\" \"$GH_CONFIG_DIR/token\""
            }
            "#,
        )
        .unwrap();
    write_global_host_config("github_cli = true");
    workspace
        .write_file("expected-token", "first-secret\n")
        .unwrap();
    let host_token_path = host_tools.write_file("token", "first-secret\n").unwrap();
    let fake_path = fake_gh_token_file_path(&host_tools);
    let workspace_root = workspace.path().canonicalize().unwrap();
    with_clean_workspace_containers_and_images(&workspace_root, || {
        decune()
            .env("PATH", &fake_path)
            .env("DECUNE_TEST_GH_TOKEN_FILE", &host_token_path)
            .env_remove("SSH_AUTH_SOCK")
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"))
            .stderr(predicate::str::contains("first-secret").not());

        let first_id = inspect_single_workspace_container(&workspace_root)
            .must()
            .id
            .must_msg("workspace container should include an id");

        fs::write(&host_token_path, "second-secret\n").unwrap();
        workspace
            .write_file("expected-token", "second-secret\n")
            .unwrap();

        decune()
            .env("PATH", &fake_path)
            .env("DECUNE_TEST_GH_TOKEN_FILE", &host_token_path)
            .env_remove("SSH_AUTH_SOCK")
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Reusing running dev container"))
            .stderr(predicate::str::contains("second-secret").not());

        assert_workspace_container_id(&workspace_root, &first_id);
        assert_running_container_has_no_github_token(&workspace_root);
    });
}

#[test]
fn github_cli_authentication_state_does_not_change_container_or_feature_lock() {
    let workspace = support::TempWorkspace::new().must();
    workspace.copy_fixture_dir("compose/features").must();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"{"image":"alpine:3.20","features":{"./features/local-marker":{}}}"#,
        )
        .must();
    workspace.write_file(
        ".devcontainer/features/local-marker/install.sh",
        "set -eu\nprintf '%s\\n' '#!/bin/sh' 'test \"$1:$2\" = auth:login && cat > \"$GH_CONFIG_DIR/token\"' > /usr/local/bin/gh\nchmod +x /usr/local/bin/gh\n",
    ).must();
    let tools = support::TempWorkspace::new().must();
    let fake_path = fake_gh_token_path(&tools);
    let log = tools.path().join("calls");
    let lock_file = workspace.path().join(".decune/features.lock.toml");
    write_global_host_config("github_cli = true");
    with_clean_workspace_containers_and_images(workspace.path(), || {
        let up = |authenticated| {
            let mut command = decune();
            command.env("DECUNE_TEST_GH_CALLS", &log);
            if authenticated {
                command.env("PATH", &fake_path);
            }
            command
                .args(["up", "--detach"])
                .arg(workspace.path())
                .assert()
                .success()
                .stderr(predicate::str::contains("Adding GitHub CLI Feature").not())
                .stderr(predicate::str::contains("github-test-secret").not());
        };
        up(false);
        let id = workspace_container_id(workspace.path());
        let lock_before = fs::read(&lock_file).ok();
        up(true);
        assert_workspace_container_id(workspace.path(), &id);
        assert_eq!(fs::read(&lock_file).ok(), lock_before);
        assert_eq!(fs::read_to_string(log).must(), "token\n");
        assert_running_container_has_no_github_token(workspace.path());
    });
}

#[test]
fn github_cli_permission_refusal_does_not_query_host_or_change_state() {
    let workspace = support::TempWorkspace::new().must();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"{"image":"alpine:3.20"}"#,
        )
        .must();
    let tools = support::TempWorkspace::new().must();
    let fake_path = fake_gh_token_path(&tools);
    let state_home = tools.create_dir("state").must();
    let calls = tools.path().join("calls");
    let id = workspace_id(workspace.path());
    let state_path = state_home.join("decune").join(id).join("state.toml");
    write_global_host_config("github_cli = true");
    with_clean_workspace_containers(workspace.path(), || {
        let up = || {
            let mut command = decune();
            command
                .env("PATH", &fake_path)
                .env("DECUNE_TEST_GH_CALLS", &calls)
                .env("XDG_STATE_HOME", &state_home)
                .args(["up", "--detach"])
                .arg(workspace.path());
            command
        };
        up().assert().success();
        let saved = fs::read_to_string(&state_path).must();
        assert!(saved.contains("[host]"));
        assert!(!calls.exists());
        workspace
            .write_file(".decune/config.toml", "version = 1\nhost = false\n")
            .must();
        up().assert()
            .failure()
            .stderr(predicate::str::contains("decune rebuild"));
        assert_eq!(fs::read_to_string(&state_path).must(), saved);
        assert!(!calls.exists());
        let mut unknown: toml::Value = toml::from_str(&saved).must();
        unknown.as_table_mut().must().remove("host");
        fs::write(&state_path, toml::to_string(&unknown).must()).must();
        up().assert()
            .failure()
            .stderr(predicate::str::contains("decune rebuild"));
        decune()
            .env("XDG_STATE_HOME", &state_home)
            .args(["down"])
            .arg(workspace.path())
            .assert()
            .success();
        decune()
            .env("XDG_STATE_HOME", &state_home)
            .args(["remove", "--no-confirm"])
            .arg(workspace.path())
            .assert()
            .success();
    });
}

#[test]
fn github_cli_session_survives_parallel_leave_and_recovers_after_process_crash() {
    use std::{
        io::Write as _,
        process::Stdio,
        time::{Duration, Instant},
    };

    let workspace = support::TempWorkspace::new().must();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"{
      "build":{"dockerfile":"Dockerfile"},
      "workspaceMount":"source=${localWorkspaceFolder},target=/workspace,type=bind",
      "workspaceFolder":"/workspace",
      "shutdownAction":"none"
    }"#,
        )
        .must();
    workspace.write_file(
        ".devcontainer/Dockerfile",
        "FROM alpine:3.20\nRUN printf '%s\\n' '#!/bin/sh' 'test \"$1:$2\" = auth:login && cat > \"$GH_CONFIG_DIR/token\"' > /usr/local/bin/gh && chmod +x /usr/local/bin/gh\n",
    ).must();
    let tools = support::TempWorkspace::new().must();
    let fake_path = fake_gh_token_path(&tools);
    let calls = tools.path().join("calls");
    write_global_host_config("github_cli = true");
    with_clean_workspace_containers_and_images(workspace.path(), || {
        let mut first = decune_process();
        let mut first = first
            .env("PATH", &fake_path)
            .env("DECUNE_TEST_GH_CALLS", &calls)
            .args(["up", "--no-auto-forward"])
            .arg(workspace.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .must();
        let started = Instant::now();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            first
                .stdin
                .as_mut()
                .must()
                .write_all(b"touch /workspace/attached\n")
                .must();
            while !workspace.path().join("attached").is_file() {
                assert!(first.try_wait().must().is_none());
                assert!(started.elapsed() < Duration::from_secs(75));
                std::thread::sleep(Duration::from_millis(25));
            }
            decune()
                .env("PATH", &fake_path)
                .env("DECUNE_TEST_GH_CALLS", &calls)
                .args(["up", "--no-auto-forward"])
                .arg(workspace.path())
                .write_stdin("test -s \"$GH_CONFIG_DIR/token\"; exit $?\n")
                .assert()
                .success()
                .stderr(predicate::str::contains("github-test-secret").not());
            assert_eq!(fs::read_to_string(&calls).must(), "token\n");
            exec_single_workspace_container(
                workspace.path(),
                ["test", "-s", "/run/decune/gh/token"],
            )
            .must();
        }));
        first.kill().must();
        first.wait().must();
        if let Err(error) = result {
            std::panic::resume_unwind(error);
        }

        decune()
            .env("PATH", &fake_path)
            .env("DECUNE_TEST_GH_CALLS", &calls)
            .args(["up", "--detach"])
            .arg(workspace.path())
            .assert()
            .success()
            .stderr(predicate::str::contains("github-test-secret").not());
        assert_eq!(fs::read_to_string(&calls).must(), "token\ntoken\n");
        assert_running_container_has_no_github_token(workspace.path());
    });
}

#[test]
fn failed_detached_lifecycle_scrubs_github_cli_credentials() {
    let workspace = support::TempWorkspace::new().must();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"{
      "build":{"dockerfile":"Dockerfile"},
      "postStartCommand":"cat \"$GH_CONFIG_DIR/token\" >&2 && exit 23"
    }"#,
        )
        .must();
    workspace.write_file(
        ".devcontainer/Dockerfile",
        "FROM alpine:3.20\nRUN printf '%s\\n' '#!/bin/sh' 'test \"$1:$2\" = auth:login && cat > \"$GH_CONFIG_DIR/token\"' > /usr/local/bin/gh && chmod +x /usr/local/bin/gh\n",
    ).must();
    let tools = support::TempWorkspace::new().must();
    let fake_path = fake_gh_token_path(&tools);
    write_global_host_config("github_cli = true");
    with_clean_workspace_containers_and_images(workspace.path(), || {
        decune()
            .env("PATH", &fake_path)
            .args(["up", "--detach"])
            .arg(workspace.path())
            .assert()
            .failure()
            .stderr(predicate::str::contains("exit code 23"))
            .stderr(predicate::str::contains("github-test-secret").not());
        assert_running_container_has_no_github_token(workspace.path());
    });
}

#[test]
fn project_host_false_preserves_global_shell_without_querying_gh() {
    let workspace = support::TempWorkspace::new().must();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"{
      "build":{"dockerfile":"Dockerfile"},
      "shutdownAction":"none"
    }"#,
        )
        .must();
    workspace.write_file(
        ".devcontainer/Dockerfile",
        "FROM alpine:3.20\nRUN printf '%s\\n' '#!/bin/sh' 'echo custom-shell' >/usr/local/bin/custom-shell && chmod +x /usr/local/bin/custom-shell && cp /bin/true /usr/local/bin/gh\n",
    ).must();
    workspace
        .write_file(".decune/config.toml", "version = 1\nhost = false\n")
        .must();
    let tools = support::TempWorkspace::new().must();
    let fake_path = fake_gh_token_path(&tools);
    let calls = tools.path().join("calls");
    write_global_host_config(
        "github_cli = true\n[session]\nshell = \"/usr/local/bin/custom-shell\"",
    );
    with_clean_workspace_containers_and_images(workspace.path(), || {
        decune()
            .env("PATH", &fake_path)
            .env("DECUNE_TEST_GH_CALLS", &calls)
            .args(["up", "--no-auto-forward"])
            .arg(workspace.path())
            .assert()
            .success()
            .stdout("custom-shell\n");
        assert!(!calls.exists());
        let inspect = inspect_single_workspace_container(workspace.path()).must();
        assert!(!inspect_has_mount_target(
            &inspect,
            "/run/decune/secrets/github-token"
        ));
    });
}

#[test]
fn credential_boundary_clears_residual_tokens_before_starting_without_host_access() {
    let workspace = credential_boundary_workspace();
    let home = support::TempWorkspace::new().must();
    let runtime = format!("decune/{}", workspace_id(workspace.path()));
    for name in ["secrets/github-token", "gh-token/token"] {
        home.write_file(format!("{runtime}/{name}"), "residual-marker")
            .must();
    }
    with_clean_workspace_containers(workspace.path(), || {
        decune()
            .env("XDG_RUNTIME_DIR", home.path())
            .args(["up", "--detach"])
            .arg(workspace.path())
            .assert()
            .success();
        exec_single_workspace_container(workspace.path(), ["sh", "-c", "test ! -s /run/decune/secrets/github-token && test ! -s /run/decune/gh-token/token"]).must();
    });
}

fn open_workspace_shell(root: &Path, exec: bool) -> std::process::Child {
    use std::{
        io::Write as _,
        process::Stdio,
        time::{Duration, Instant},
    };

    let mut command = decune_process();
    let marker = if exec {
        command.arg("exec").arg(root).args(["--", "sh"]);
        "exec-ready"
    } else {
        command.args(["up", "--no-auto-forward"]).arg(root);
        "up-ready"
    };
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .must();
    writeln!(child.stdin.as_mut().must(), "touch /workspace/{marker}").must();
    let started = Instant::now();
    while !root.join(marker).exists() {
        assert!(child.try_wait().must().is_none());
        assert!(started.elapsed() < Duration::from_secs(75));
        std::thread::sleep(Duration::from_millis(25));
    }
    child
}

fn credential_boundary_workspace() -> support::TempWorkspace {
    let workspace = support::TempWorkspace::new().must();
    workspace
        .write_file(
            ".devcontainer.json",
            r#"{
      "image":"alpine:3.20",
      "workspaceMount":"source=${localWorkspaceFolder},target=/workspace,type=bind",
      "workspaceFolder":"/workspace"
    }"#,
        )
        .must();
    workspace
}

#[test]
fn credential_boundary_rebuild_cannot_reuse_live_git_https_daemon() {
    let workspace = credential_boundary_workspace();
    write_global_host_config(r#"git_https = "read-only""#);
    with_clean_workspace_containers(workspace.path(), || {
        let mut attached = open_workspace_shell(workspace.path(), false);
        let id = workspace_containers(workspace.path()).must()[0].id.clone();
        workspace
            .write_file(
                ".decune/config.toml",
                "version = 1\nhost = false\n[session]\ncontainer_cli = false\n",
            )
            .must();
        decune()
            .args(["rebuild", "--detach"])
            .arg(workspace.path())
            .assert()
            .failure()
            .stderr(predicate::str::contains("active decune up session"));
        assert_eq!(workspace_containers(workspace.path()).must()[0].id, id);
        exec_single_workspace_container(workspace.path(), ["test", "-x", "/run/decune/decune"])
            .must();
        decune()
            .args(["remove", "--no-confirm"])
            .arg(workspace.path())
            .assert()
            .failure()
            .stderr(predicate::str::contains("active decune up session"));
        assert_eq!(workspace_containers(workspace.path()).must()[0].id, id);
        assert!(attached.wait().must().success());
    });
}

#[test]
fn credential_boundary_last_exec_honors_attached_shutdown() {
    let workspace = credential_boundary_workspace();
    write_global_host_config("github_cli = true");
    with_clean_workspace_containers(workspace.path(), || {
        let mut attached = open_workspace_shell(workspace.path(), false);
        let mut exec = open_workspace_shell(workspace.path(), true);
        assert!(attached.wait().must().success());
        assert_eq!(
            workspace_containers(workspace.path()).must()[0]
                .state
                .as_deref(),
            Some("running")
        );
        assert!(exec.wait().must().success());
        assert_eq!(
            workspace_containers(workspace.path()).must()[0]
                .state
                .as_deref(),
            Some("exited")
        );
    });
}

#[test]
fn credential_boundary_recovers_shutdown_after_last_exec_dies() {
    let workspace = credential_boundary_workspace();
    write_global_host_config("github_cli = true");
    with_clean_workspace_containers(workspace.path(), || {
        let mut attached = open_workspace_shell(workspace.path(), false);
        let mut exec = open_workspace_shell(workspace.path(), true);
        assert!(attached.wait().must().success());
        exec.kill().must();
        exec.wait().must();
        decune()
            .arg("exec")
            .arg(workspace.path())
            .args(["--", "touch", "/workspace/unexpected"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("deferred shutdown"));
        assert!(!workspace.path().join("unexpected").exists());
        assert_eq!(
            workspace_containers(workspace.path()).must()[0]
                .state
                .as_deref(),
            Some("exited")
        );
    });
}
