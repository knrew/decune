use crate::harness::*;

#[test]
fn up_detach_copies_host_git_user_config_when_https_is_off() {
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
              'if [ "$1" = config ] && [ "$2" = --global ]; then' \
              '  case "$3" in' \
              '    user.name|user.email)' \
              '      mkdir -p "$HOME"' \
              '      printf "%s=%s\n" "$3" "$4" >> "$HOME/.gitconfig"' \
              '      exit 0' \
              '      ;;' \
              '  esac' \
              'fi' \
              'echo "unexpected fake container git command: $*" >&2' \
              'exit 91' \
              >/usr/local/bin/git \
              && chmod +x /usr/local/bin/git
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
              "postStartCommand": "test \"$(id -un)\" = decune && grep -qx 'user.name=Octo User' \"$HOME/.gitconfig\" && grep -qx 'user.email=octo@example.test' \"$HOME/.gitconfig\""
            }
            "#,
        )
        .unwrap();
    write_global_host_config("git_user = true");
    let fake_path = fake_git_path(&host_tools, "cli/fake-bin/git-global-user.sh");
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
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"));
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
fn up_detach_copies_host_git_user_config_when_helper_setup_fails() {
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
              'if [ "$1" = config ] && [ "$2" = --global ]; then' \
              '  case "$3 $4" in' \
              '    "--unset-all credential.helper")' \
              '      exit 0' \
              '      ;;' \
              '    "--add credential.helper")' \
              '      echo "helper setup blocked" >&2' \
              '      exit 87' \
              '      ;;' \
              '  esac' \
              '  case "$3" in' \
              '    user.name|user.email)' \
              '      mkdir -p "$HOME"' \
              '      printf "%s=%s\n" "$3" "$4" >> "$HOME/.gitconfig"' \
              '      exit 0' \
              '      ;;' \
              '  esac' \
              'fi' \
              'echo "unexpected fake container git command: $*" >&2' \
              'exit 91' \
              >/usr/local/bin/git \
              && chmod +x /usr/local/bin/git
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
              "postStartCommand": "test \"$(id -un)\" = decune && grep -qx 'user.name=Octo User' \"$HOME/.gitconfig\" && grep -qx 'user.email=octo@example.test' \"$HOME/.gitconfig\""
            }
            "#,
        )
        .unwrap();
    write_global_host_config("git_user = true\ngit_https = \"read-write\"");
    let fake_path = fake_git_path(&host_tools, "cli/fake-bin/git-global-user.sh");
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
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"))
            .stderr(predicate::str::contains(
                "Git credential forwarding is unavailable",
            ));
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
fn up_detach_does_not_copy_host_gitconfig_when_git_user_is_enabled() {
    let workspace = support::TempWorkspace::new().unwrap();
    let host_home = support::TempWorkspace::new().unwrap();
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            format!(
                r"
            FROM alpine:3.20
            RUN addgroup -g {gid} decunegrp \
              && adduser -D -u {uid} -G decunegrp -h /home/decune decune
            ",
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
              "postStartCommand": "test \"$(id -un)\" = decune && test ! -e \"$HOME/.gitconfig\""
            }
            "#,
        )
        .unwrap();
    write_global_host_config("git_user = true");
    host_home
        .write_file(
            ".gitconfig",
            "[credential]\n  helper = store\n[decune]\n  token = global-secret\n",
        )
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    with_clean_workspace_containers_and_images(&workspace_root, || {
        decune()
            .env("HOME", host_home.path())
            .env("GIT_CONFIG_GLOBAL", host_home.path().join(".gitconfig"))
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"))
            .stderr(predicate::str::contains("global-secret").not());

        assert_global_secret_not_exposed(&workspace_root);
    });
}

fn assert_global_secret_not_exposed(workspace_root: &Path) {
    let inspect = inspect_single_workspace_container(workspace_root).must();
    let config = inspect.config.unwrap_or_default();
    let env = config.env.unwrap_or_default();
    assert!(env.iter().all(|entry| !entry.contains("global-secret")));
    let labels = config.labels.unwrap_or_default();
    assert!(
        labels
            .values()
            .all(|value| !value.contains("global-secret"))
    );
}

#[test]
fn up_detach_does_not_expose_host_gitconfig_when_remote_user_uid_differs_from_host_uid() {
    let workspace = support::TempWorkspace::new().unwrap();
    let host_home = support::TempWorkspace::new().unwrap();
    let remote_user_id = if current_uid() == 20001 { 20002 } else { 20001 };
    let remote_group_id = if current_gid() == 20001 { 20002 } else { 20001 };
    let attacker_user_id = if current_uid() == 20003 { 20004 } else { 20003 };
    let attacker_group_id = if current_gid() == 20003 { 20004 } else { 20003 };
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            format!(
                r"
            FROM ubuntu:24.04
            RUN groupadd -g {remote_group_id} decunegrp \
              && useradd -m -u {remote_user_id} -g decunegrp decune \
              && groupadd -g {attacker_group_id} attackergrp \
              && useradd -m -u {attacker_user_id} -g attackergrp attacker \
              && echo 'attacker:decune-test' | chpasswd
            ",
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
              "postStartCommand": "test \"$(id -un)\" = decune && test ! -e \"$HOME/.gitconfig\" && if printf 'decune-test\n' | su attacker -s /bin/sh -c \"test -r /run/decune/host-gitconfig && grep -q 'global-secret' /run/decune/host-gitconfig\"; then echo 'attacker read host gitconfig' >&2; exit 23; fi"
            }
            "#,
        )
        .unwrap();
    write_global_host_config("git_user = true");
    host_home
        .write_file(
            ".gitconfig",
            "[credential]\n  helper = store\n[decune]\n  token = global-secret\n",
        )
        .unwrap();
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
            .env("HOME", host_home.path())
            .env("GIT_CONFIG_GLOBAL", host_home.path().join(".gitconfig"))
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"))
            .stderr(predicate::str::contains("attacker read host gitconfig").not())
            .stderr(predicate::str::contains("global-secret").not());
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
fn up_detach_preserves_the_gitconfig_selected_as_a_dotfile() {
    let workspace = support::TempWorkspace::new().must();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"{
          "image":"alpine:3.20",
          "postStartCommand":"grep -q 'source = dotfiles' \"$HOME/.gitconfig\""
        }"#,
        )
        .must();
    workspace
        .write_file("dotfiles/gitconfig", "[decune]\n  source = dotfiles\n")
        .must();
    workspace
        .write_file(
            ".decune/config.toml",
            "version = 1\n[dotfiles]\n\".gitconfig\" = { source = \"./dotfiles/gitconfig\" }\n",
        )
        .must();
    let host = support::TempWorkspace::new().must();
    let config = host
        .write_file(".gitconfig", "[decune]\n  source = host\n")
        .must();
    with_clean_workspace_containers(workspace.path(), || {
        decune()
            .env("GIT_CONFIG_GLOBAL", config)
            .args(["up", "--detach"])
            .arg(workspace.path())
            .assert()
            .success();
    });
}
