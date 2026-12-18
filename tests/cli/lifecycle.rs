use crate::harness::*;

#[test]
fn up_detach_creates_and_reuses_image_container() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20"
            }
            "#,
        )
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"));

        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Reusing running dev container"));

        runtime.block_on(async {
            let containers = workspace_containers(&workspace_root).unwrap();
            assert_eq!(containers.len(), 1);
            assert!(
                containers[0]
                    .state
                    .as_ref()
                    .is_some_and(|state| state == "running")
            );
        });
    });

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn up_detach_warns_on_reuse_when_local_env_container_env_changes() {
    let workspace = support::TempWorkspace::new().unwrap();
    let container_tools_dir = fake_container_tools_bundle(&workspace);
    workspace
        .copy_fixture_dir("cli/workspaces/lifecycle/local-env-container-env")
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let state_home = workspace.path().join("state");
    let workspace_id = workspace_id(&workspace_root);
    let state_file = state_home.join(format!("decune/{workspace_id}/state.toml"));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let run_with_tokens = |command: &str, decune_config_token: &str, devcontainer_token: &str| {
        decune()
            .args([command, "--detach"])
            .arg(&workspace_root)
            .env("DECUNE_TEST_NPM_TOKEN", decune_config_token)
            .env("DECUNE_TEST_DEVCONTAINER_TOKEN", devcontainer_token)
            .env("DECUNE_CONTAINER_TOOLS_DIR", &container_tools_dir)
            .env("XDG_STATE_HOME", &state_home)
            .assert()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(decune_config_token).not())
            .stderr(predicate::str::contains(devcontainer_token).not())
    };

    with_clean_workspace_containers(&workspace_root, || {
        run_with_tokens("up", "npm-first", "devcontainer-first")
            .success()
            .stderr(predicate::str::contains("Started dev container"));

        let first = runtime
            .block_on(async { inspect_single_workspace_container(&workspace_root) })
            .unwrap();
        let first_id = first.id.clone().unwrap();
        let first_hash = container_config_hash(&first);
        assert!(inspect_has_env(&first, "NPM_TOKEN=npm-first"));
        assert!(inspect_has_env(
            &first,
            "DEVCONTAINER_TOKEN=devcontainer-first"
        ));
        assert_secrets_are_not_persisted(&first, &state_file, &["npm-first", "devcontainer-first"]);

        run_with_tokens("up", "npm-first", "devcontainer-first")
            .success()
            .stderr(predicate::str::contains("Reusing running dev container"));

        for (decune_config_token, devcontainer_token) in [
            ("npm-first", "devcontainer-second"),
            ("npm-second", "devcontainer-first"),
        ] {
            run_with_tokens("up", decune_config_token, devcontainer_token)
                .success()
                .stderr(predicate::str::contains(
                    "Warning: Dev container configuration changed",
                ))
                .stderr(predicate::str::contains("Run decune rebuild"));

            let unchanged = runtime
                .block_on(async { inspect_single_workspace_container(&workspace_root) })
                .unwrap();
            assert_eq!(unchanged.id.as_deref(), Some(first_id.as_str()));
            assert!(inspect_has_env(&unchanged, "NPM_TOKEN=npm-first"));
            assert!(inspect_has_env(
                &unchanged,
                "DEVCONTAINER_TOKEN=devcontainer-first"
            ));
        }

        run_with_tokens("rebuild", "npm-second", "devcontainer-second")
            .success()
            .stderr(predicate::str::contains(
                "Removed existing dev container for rebuild",
            ))
            .stderr(predicate::str::contains("Started dev container"));

        let second = runtime
            .block_on(async { inspect_single_workspace_container(&workspace_root) })
            .unwrap();
        assert_ne!(second.id.as_deref(), Some(first_id.as_str()));
        assert_ne!(container_config_hash(&second), first_hash);
        assert!(inspect_has_env(&second, "NPM_TOKEN=npm-second"));
        assert!(inspect_has_env(
            &second,
            "DEVCONTAINER_TOKEN=devcontainer-second"
        ));
        assert_secrets_are_not_persisted(
            &second,
            &state_file,
            &[
                "npm-first",
                "npm-second",
                "devcontainer-first",
                "devcontainer-second",
            ],
        );
    });
}

fn container_config_hash(inspect: &ContainerInspectResponse) -> String {
    inspect
        .config
        .as_ref()
        .unwrap()
        .labels
        .as_ref()
        .unwrap()
        .get("decune.config_hash")
        .unwrap()
        .clone()
}

fn assert_secrets_are_not_persisted(
    inspect: &ContainerInspectResponse,
    state_file: &Path,
    secrets: &[&str],
) {
    let labels = inspect.config.as_ref().unwrap().labels.as_ref().unwrap();
    let state = fs::read_to_string(state_file).unwrap();

    for secret in secrets {
        assert!(
            labels.values().all(|value| !value.contains(secret)),
            "container labels leaked {secret}"
        );
        assert!(!state.contains(secret), "state file leaked {secret}");
    }
}

#[test]
fn up_detach_rejects_missing_state_for_existing_container_lifecycle() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "onCreateCommand": "printf x >> /tmp/decune-on-create-count"
            }
            "#,
        )
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let path_roots = tempfile::tempdir().unwrap();
    let state_home = path_roots.path().join("state");
    let state_file = state_home
        .join("decune")
        .join(workspace_id(&workspace_root))
        .join("state.toml");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .env("XDG_STATE_HOME", &state_home)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"));

        let first_state = fs::read_to_string(&state_file).unwrap();
        assert!(first_state.contains("container_id = "));
        assert!(first_state.contains("on_create_completed = true"));
        fs::remove_file(&state_file).unwrap();

        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .env("XDG_STATE_HOME", &state_home)
            .assert()
            .failure()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(
                "Cannot safely reuse existing dev container without matching lifecycle state",
            ));

        let on_create_count = runtime
            .block_on(async {
                exec_single_workspace_container(
                    &workspace_root,
                    ["cat", "/tmp/decune-on-create-count"],
                )
            })
            .unwrap();
        assert_eq!(on_create_count, "x");
    });

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn up_detach_rejects_missing_state_for_stopped_container_without_starting_it() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "onCreateCommand": "printf x >> /tmp/decune-on-create-count"
            }
            "#,
        )
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let path_roots = tempfile::tempdir().unwrap();
    let state_home = path_roots.path().join("state");
    let state_file = state_home
        .join("decune")
        .join(workspace_id(&workspace_root))
        .join("state.toml");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .env("XDG_STATE_HOME", &state_home)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"));

        decune()
            .arg("down")
            .arg(&workspace_root)
            .env("XDG_STATE_HOME", &state_home)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Stopped dev container"));

        fs::remove_file(&state_file).unwrap();

        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .env("XDG_STATE_HOME", &state_home)
            .assert()
            .failure()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(
                "Cannot safely reuse existing dev container without matching lifecycle state",
            ));

        let inspect = runtime
            .block_on(async { inspect_single_workspace_container(&workspace_root) })
            .unwrap();
        assert_eq!(inspect.state.and_then(|state| state.running), Some(false));
    });

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn up_detach_rejects_corrupt_state_for_stopped_container_without_starting_it() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20"
            }
            "#,
        )
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let path_roots = tempfile::tempdir().unwrap();
    let state_home = path_roots.path().join("state");
    let state_file = state_home
        .join("decune")
        .join(workspace_id(&workspace_root))
        .join("state.toml");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .env("XDG_STATE_HOME", &state_home)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"));

        decune()
            .arg("down")
            .arg(&workspace_root)
            .env("XDG_STATE_HOME", &state_home)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Stopped dev container"));

        fs::write(&state_file, "version = [").unwrap();

        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .env("XDG_STATE_HOME", &state_home)
            .assert()
            .failure()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Invalid decune state file"))
            .stderr(predicate::str::contains(state_file.display().to_string()));

        let inspect = runtime
            .block_on(async { inspect_single_workspace_container(&workspace_root) })
            .unwrap();
        assert_eq!(inspect.state.and_then(|state| state.running), Some(false));
    });

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn up_detach_persists_initial_lifecycle_state_before_on_create() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "onCreateCommand": "printf on-create >> /tmp/decune-lifecycle-order; exit 7",
              "updateContentCommand": "printf update-content >> /tmp/decune-lifecycle-order",
              "postCreateCommand": "printf post-create >> /tmp/decune-lifecycle-order"
            }
            "#,
        )
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let path_roots = tempfile::tempdir().unwrap();
    let state_home = path_roots.path().join("state");
    let state_file = state_home
        .join("decune")
        .join(workspace_id(&workspace_root))
        .join("state.toml");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .env("XDG_STATE_HOME", &state_home)
            .assert()
            .failure()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(
                "Lifecycle stage onCreateCommand failed",
            ));

        let failed_state = fs::read_to_string(&state_file).unwrap();
        assert!(failed_state.contains("on_create_completed = false"));
        assert!(failed_state.contains("update_content_completed = false"));
        assert!(failed_state.contains("post_create_completed = false"));
    });

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn up_detach_resumes_pending_creation_lifecycle_when_reusing_running_container() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "onCreateCommand": "printf on-create >> /tmp/decune-lifecycle-order",
              "updateContentCommand": "test ! -f fail-update-content && printf update-content >> /tmp/decune-lifecycle-order",
              "postCreateCommand": "printf post-create >> /tmp/decune-lifecycle-order",
              "postStartCommand": "printf post-start >> /tmp/decune-lifecycle-order"
            }
            "#,
        )
        .unwrap();
    workspace.write_file("fail-update-content", "").unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let path_roots = tempfile::tempdir().unwrap();
    let state_home = path_roots.path().join("state");
    let state_file = state_home
        .join("decune")
        .join(workspace_id(&workspace_root))
        .join("state.toml");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .env("XDG_STATE_HOME", &state_home)
            .assert()
            .failure()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(
                "Lifecycle stage updateContentCommand failed",
            ));

        let failed_state = fs::read_to_string(&state_file).unwrap();
        assert!(failed_state.contains("on_create_completed = true"));
        assert!(failed_state.contains("update_content_completed = false"));
        assert!(failed_state.contains("post_create_completed = false"));

        fs::remove_file(workspace_root.join("fail-update-content")).unwrap();

        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .env("XDG_STATE_HOME", &state_home)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Reusing running dev container"));

        let completed_state = fs::read_to_string(&state_file).unwrap();
        assert!(completed_state.contains("on_create_completed = true"));
        assert!(completed_state.contains("update_content_completed = true"));
        assert!(completed_state.contains("post_create_completed = true"));

        let lifecycle_order = runtime
            .block_on(async {
                exec_single_workspace_container(
                    &workspace_root,
                    ["cat", "/tmp/decune-lifecycle-order"],
                )
            })
            .unwrap();
        assert_eq!(
            lifecycle_order,
            "on-createupdate-contentpost-createpost-start"
        );
    });

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn up_detach_retries_failed_after_hook_without_rerunning_completed_creation_command() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "onCreateCommand": "printf on-create >> /tmp/decune-lifecycle-order",
              "updateContentCommand": "printf update-content >> /tmp/decune-lifecycle-order",
              "postCreateCommand": "printf post-create >> /tmp/decune-lifecycle-order",
              "postStartCommand": "printf post-start >> /tmp/decune-lifecycle-order"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".decune/config.toml",
            r#"
            version = 1

            [[hooks.after_on_create]]
            command = "test ! -f fail-after-on-create && printf after-on-create >> /tmp/decune-lifecycle-order"
            where = "container"
            "#,
        )
        .unwrap();
    workspace.write_file("fail-after-on-create", "").unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let path_roots = tempfile::tempdir().unwrap();
    let state_home = path_roots.path().join("state");
    let state_file = state_home
        .join("decune")
        .join(workspace_id(&workspace_root))
        .join("state.toml");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .env("XDG_STATE_HOME", &state_home)
            .assert()
            .failure()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(
                "Lifecycle stage after_on_create failed",
            ));

        let failed_state = fs::read_to_string(&state_file).unwrap();
        assert!(failed_state.contains("on_create_completed = true"));
        assert!(failed_state.contains("after_on_create_completed = false"));
        assert!(failed_state.contains("update_content_completed = false"));
        assert!(failed_state.contains("post_create_completed = false"));

        fs::remove_file(workspace_root.join("fail-after-on-create")).unwrap();

        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .env("XDG_STATE_HOME", &state_home)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Reusing running dev container"));

        let completed_state = fs::read_to_string(&state_file).unwrap();
        assert!(completed_state.contains("on_create_completed = true"));
        assert!(completed_state.contains("after_on_create_completed = true"));
        assert!(completed_state.contains("update_content_completed = true"));
        assert!(completed_state.contains("post_create_completed = true"));

        let lifecycle_order = runtime
            .block_on(async {
                exec_single_workspace_container(
                    &workspace_root,
                    ["cat", "/tmp/decune-lifecycle-order"],
                )
            })
            .unwrap();
        assert_eq!(
            lifecycle_order,
            "on-createafter-on-createupdate-contentpost-createpost-start"
        );
    });

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn up_detach_runs_initialize_when_reusing_running_container() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "initializeCommand": "printf x >> .decune-initialize-count"
            }
            "#,
        )
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let initialize_count_path = workspace_root.join(".decune-initialize-count");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"));

        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Reusing running dev container"));

        assert_eq!(fs::read_to_string(&initialize_count_path).unwrap(), "xx");
    });

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn up_detach_runs_initialize_when_starting_stopped_container() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "initializeCommand": "printf x >> .decune-initialize-count"
            }
            "#,
        )
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let initialize_count_path = workspace_root.join(".decune-initialize-count");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"));

        decune()
            .arg("down")
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Stopped dev container"));

        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started existing dev container"));

        assert_eq!(fs::read_to_string(&initialize_count_path).unwrap(), "xx");
    });

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn up_detach_does_not_report_started_when_lifecycle_fails() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "postStartCommand": "exit 7"
            }
            "#,
        )
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .failure()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(
                "Lifecycle stage postStartCommand failed",
            ))
            .stderr(predicate::str::contains("Started dev container").not());
    });

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn up_attaches_configured_shell_and_returns_shell_exit_code() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            r"
            FROM alpine:3.20
            RUN printf '#!/bin/sh\nexit 7\n' >/usr/local/bin/decune-exit-7 \
              && chmod +x /usr/local/bin/decune-exit-7
            ",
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
    workspace
        .write_file(
            ".decune/config.toml",
            r#"
            version = 1
            [session]
            shell = "/usr/local/bin/decune-exit-7"
            "#,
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
            .arg("up")
            .arg(&workspace_root)
            .assert()
            .code(7)
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"))
            .stderr(predicate::str::contains("Shell attach is not implemented").not());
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
fn up_attached_shell_receives_user_env_probe() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            r#"
            FROM alpine:3.20
            RUN printf '%s\n' \
              '#!/bin/sh' \
              'export DECUNE_PROBED_FOR_ATTACH=from-login-shell' \
              'exec /bin/sh "$@"' \
              >/usr/local/bin/decune-probe-shell \
              && chmod +x /usr/local/bin/decune-probe-shell \
              && adduser -D -s /usr/local/bin/decune-probe-shell decune \
              && printf '%s\n' \
              '#!/bin/sh' \
              'test "$DECUNE_PROBED_FOR_ATTACH" = "from-login-shell" || exit 9' \
              'test "$DECUNE_REMOTE_ENV_FOR_ATTACH" = "from-remote-env" || exit 10' \
              'exit 0' \
              >/usr/local/bin/decune-shell-check \
              && chmod +x /usr/local/bin/decune-shell-check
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
              "userEnvProbe": "loginShell",
              "remoteEnv": {
                "DECUNE_REMOTE_ENV_FOR_ATTACH": "from-remote-env"
              }
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".decune/config.toml",
            r#"
            version = 1
            [session]
            shell = "/usr/local/bin/decune-shell-check"
            "#,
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
            .arg("up")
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
fn up_detach_applies_decune_config_environment_to_container_lifecycle_and_hook() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .copy_fixture_dir("cli/workspaces/lifecycle/decune-config-environment")
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    with_clean_workspace_containers_and_images(&workspace_root, || {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"));

        let output = runtime
            .block_on(async {
                exec_single_workspace_container(
                    &workspace_root,
                    ["cat", "/tmp/decune-container-env-expansion"],
                )
            })
            .unwrap();
        assert_eq!(output, "/usr/bin:/bin:/extra|fallback|remote|/usr/bin:/bin");
        let hook_output = runtime
            .block_on(async {
                exec_single_workspace_container(
                    &workspace_root,
                    ["cat", "/tmp/decune-hook-remote-env"],
                )
            })
            .unwrap();
        assert_eq!(hook_output, "remote");
        let arguments =
            exec_single_workspace_container(&workspace_root, ["cat", "/tmp/decune-hook-args"])
                .unwrap();
        assert_eq!(arguments, "<z><two words><a>");

        let inspect = runtime
            .block_on(async { inspect_single_workspace_container(&workspace_root) })
            .unwrap();
        assert!(inspect_has_env(&inspect, "PATH=/usr/bin:/bin"));
        assert!(inspect_has_env(&inspect, "DEVCONTAINER_ONLY=kept"));
        assert!(inspect_has_env(&inspect, "DECUNE_CONFIG_ONLY=container"));
        assert!(!inspect_has_env(&inspect, "DECUNE_REMOTE_ONLY=remote"));
    });
}

#[test]
fn up_detach_expands_decune_config_remote_env_from_actual_container_env() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .copy_fixture_dir("cli/workspaces/lifecycle/decune-config-remote-env-from-image-env")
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
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"));

        let output = runtime
            .block_on(async {
                exec_single_workspace_container(
                    &workspace_root,
                    ["cat", "/tmp/decune-actual-container-env-expansion"],
                )
            })
            .unwrap();
        assert_eq!(
            output,
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/image-extra|from-image"
        );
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
fn up_detach_reexpands_and_redacts_decune_config_remote_env() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .copy_fixture_dir("cli/workspaces/lifecycle/decune-config-remote-env")
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let state_home = workspace.path().join("state");
    let state_file = state_home
        .join("decune")
        .join(workspace_id(&workspace_root))
        .join("state.toml");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    with_clean_workspace_containers(&workspace_root, || {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .env("DECUNE_TEST_REMOTE_SECRET", "first-secret")
            .env("XDG_STATE_HOME", &state_home)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"))
            .stderr(predicate::str::contains("first-secret").not());

        let first = runtime
            .block_on(async {
                exec_single_workspace_container(
                    &workspace_root,
                    ["cat", "/tmp/decune-remote-secret"],
                )
            })
            .unwrap();
        assert_eq!(first, "first-secret");
        assert!(
            !fs::read_to_string(&state_file)
                .unwrap()
                .contains("first-secret")
        );

        decune()
            .arg("down")
            .arg(&workspace_root)
            .env("XDG_STATE_HOME", &state_home)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Stopped dev container"));

        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .env("DECUNE_TEST_REMOTE_SECRET", "second-secret")
            .env("XDG_STATE_HOME", &state_home)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started existing dev container"))
            .stderr(predicate::str::contains("second-secret").not());

        let second = runtime
            .block_on(async {
                exec_single_workspace_container(
                    &workspace_root,
                    ["cat", "/tmp/decune-remote-secret"],
                )
            })
            .unwrap();
        assert_eq!(second, "second-secret");
        let inspect = runtime
            .block_on(async { inspect_single_workspace_container(&workspace_root) })
            .unwrap();
        assert!(!inspect_has_env(
            &inspect,
            "DECUNE_REMOTE_SECRET=second-secret"
        ));
        let state = fs::read_to_string(&state_file).unwrap();
        assert!(!state.contains("first-secret"));
        assert!(!state.contains("second-secret"));

        decune()
            .arg("down")
            .arg(&workspace_root)
            .env("XDG_STATE_HOME", &state_home)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Stopped dev container"));

        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .env("DECUNE_TEST_REMOTE_SECRET", "redaction-secret")
            .env("XDG_STATE_HOME", &state_home)
            .assert()
            .failure()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("[REDACTED]"))
            .stderr(predicate::str::contains("redaction-secret").not());
    });
}

#[rstest::rstest]
#[case::plain("")]
#[case::trailing_carriage_return("\r")]
fn up_detach_redacts_remote_env_in_post_create_failure(#[case] suffix: &str) {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .write_fixture_file(
            ".decune/config.toml",
            "cli/workspaces/lifecycle/decune-config-remote-env/.decune/config.toml",
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"{
                "image": "alpine:3.20",
                "userEnvProbe": "none",
                "postCreateCommand": "printf '%s' \"$DECUNE_REMOTE_SECRET\" >&2; exit 17"
            }"#,
        )
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();

    with_clean_workspace_containers(&workspace_root, || {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .env(
                "DECUNE_TEST_REMOTE_SECRET",
                format!("post-create-secret{suffix}"),
            )
            .assert()
            .failure()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(
                "Lifecycle stage postCreateCommand failed",
            ))
            .stderr(predicate::str::contains("exit code 17"))
            .stderr(predicate::str::contains("stderr tail: `[REDACTED]`"))
            .stderr(predicate::str::contains("post-create-secret").not());
    });
}

#[test]
fn up_detach_redacts_remote_env_derived_from_sensitive_container_env() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .copy_fixture_dir(
            "cli/workspaces/lifecycle/decune-config-remote-env-from-sensitive-container-env",
        )
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();

    with_clean_workspace_containers(&workspace_root, || {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .env("DECUNE_TEST_CONTAINER_SECRET", "redaction-secret")
            .assert()
            .failure()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("[REDACTED]"))
            .stderr(predicate::str::contains("redaction-secret").not());
    });
}

#[test]
fn up_detach_redacts_sensitive_container_env_in_lifecycle_failure() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .copy_fixture_dir("cli/workspaces/lifecycle/sensitive-container-env-lifecycle-output")
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();

    with_clean_workspace_containers(&workspace_root, || {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .env("DECUNE_TEST_CONFIG_SECRET", "config-redaction-secret")
            .env(
                "DECUNE_TEST_DEVCONTAINER_SECRET",
                "devcontainer-redaction-secret",
            )
            .assert()
            .failure()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(
                "Lifecycle stage postStartCommand failed",
            ))
            .stderr(predicate::str::contains("exit code 17"))
            .stderr(predicate::str::contains("[REDACTED]"))
            .stderr(predicate::str::contains("config-redaction-secret").not())
            .stderr(predicate::str::contains("devcontainer-redaction-secret").not());
    });
}

#[test]
fn up_attached_expands_decune_config_remote_env_from_actual_container_env() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .copy_fixture_dir("cli/workspaces/lifecycle/decune-config-attached-remote-env")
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
            .arg("up")
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"));

        let output = runtime
            .block_on(async {
                exec_single_workspace_container(
                    &workspace_root,
                    ["cat", "/tmp/decune-attached-container-env-expansion"],
                )
            })
            .unwrap();
        assert_eq!(
            output,
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/attach-extra|from-image"
        );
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
fn up_attached_defaults_to_stopping_image_container_after_shell_exit() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            r"
            FROM alpine:3.20
            RUN printf '%s\n' \
              '#!/bin/sh' \
              'printf ok > attached-shutdown-marker' \
              'exit 0' \
              >/usr/local/bin/decune-record-attached-shutdown \
              && chmod +x /usr/local/bin/decune-record-attached-shutdown
            ",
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
              "userEnvProbe": "none"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".decune/config.toml",
            r#"
            version = 1
            [session]
            shell = "/usr/local/bin/decune-record-attached-shutdown"
            "#,
        )
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let marker = workspace_root.join("attached-shutdown-marker");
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
            .arg("up")
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"));

        assert_eq!(fs::read_to_string(&marker).unwrap(), "ok");
        let inspect = runtime
            .block_on(async { inspect_single_workspace_container(&workspace_root) })
            .unwrap();
        assert_eq!(inspect.state.and_then(|state| state.running), Some(false));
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
fn up_detach_rejects_devcontainer_container_env_self_reference() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "containerEnv": {
                "PATH": "${containerEnv:PATH}:/extra"
              }
            }
            "#,
        )
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();

    with_clean_workspace_containers(&workspace_root, || {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .failure()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(
                "Container environment value must not reference containerEnv",
            ))
            .stderr(predicate::str::contains("devcontainer.json containerEnv"));
    });
}

#[test]
fn up_detach_rejects_decune_config_container_env_self_reference() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .copy_fixture_dir("cli/workspaces/lifecycle/decune-config-container-env-self-reference")
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .failure()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(
                "Container environment value must not reference containerEnv",
            ))
            .stderr(predicate::str::contains("decune config [container_env]"));
    });

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn up_detach_warns_and_continues_when_user_env_probe_fails() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            r"
            FROM alpine:3.20
            RUN adduser -D -s /bin/false decune
            ",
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
              "remoteEnv": {
                "DECUNE_REMOTE_ENV_AFTER_FAILED_PROBE": "ok"
              },
              "postStartCommand": "test \"$DECUNE_REMOTE_ENV_AFTER_FAILED_PROBE\" = \"ok\" && printf ok >/tmp/decune-probe-fallback"
            }
            "#,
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
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(
                "Warning: User environment probe failed",
            ))
            .stderr(predicate::str::contains("Started dev container"));

        let output = runtime
            .block_on(async {
                exec_single_workspace_container(
                    &workspace_root,
                    ["cat", "/tmp/decune-probe-fallback"],
                )
            })
            .unwrap();
        assert_eq!(output, "ok");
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

// The shared fixture's remote user has a login shell that prints the `env` listing (which
// holds `DECUNE_PROBE_MARKER`) to stdout, then writes a fixed line, the whole
// `DECUNE_PROBE_SECRET` value, its `${localEnv:...}` part alone, and the value of
// `DECUNE_PROBE_UNREFERENCED_SECRET`, which remoteEnv does not reference, to stderr and
// exits 23.
const USER_ENV_PROBE_FAILURE_FIXTURE: &str =
    "cli/workspaces/lifecycle/user-env-probe-failure-output";
const PROBE_LOCAL_SECRET: &str = "probe-local-secret-value";
const PROBE_UNREFERENCED_SECRET: &str = "probe-unreferenced-secret-value";

fn assert_user_env_probe_warning_omits_stdout_and_secrets(stderr: &str) {
    assert!(
        stderr.contains("Warning: User environment probe failed"),
        "missing probe warning: {stderr}"
    );
    assert!(
        stderr.contains("exit code 23"),
        "missing exit code: {stderr}"
    );
    assert!(
        stderr.contains("decune-probe-startup-failed"),
        "missing stderr tail: {stderr}"
    );
    assert!(
        !stderr.contains("probe-stdout-marker"),
        "probe stdout leaked: {stderr}"
    );
    assert!(
        !stderr.contains(PROBE_LOCAL_SECRET),
        "secret leaked: {stderr}"
    );
    assert!(
        !stderr.contains(PROBE_UNREFERENCED_SECRET),
        "secret not referenced by remoteEnv leaked: {stderr}"
    );
}

// The `up --detach` warning for a failed userEnvProbe leaves out the probe stdout and hides
// secret-sensitive values in the stderr tail.
#[rstest::rstest]
#[case::plain("")]
#[case::trailing_carriage_return("\r")]
fn up_detach_user_env_probe_failure_warning_omits_stdout_and_redacts_secrets(#[case] suffix: &str) {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .copy_fixture_dir(USER_ENV_PROBE_FAILURE_FIXTURE)
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();

    with_clean_workspace_containers_and_images(&workspace_root, || {
        let assert = decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .env("DECUNE_TEST_PROBE_SECRET", PROBE_LOCAL_SECRET)
            .env(
                "DECUNE_TEST_PROBE_UNREFERENCED_SECRET",
                format!("{PROBE_UNREFERENCED_SECRET}{suffix}"),
            )
            .assert()
            .success()
            .stdout(predicate::str::is_empty());

        let stderr = String::from_utf8_lossy(&assert.get_output().stderr);
        assert_user_env_probe_warning_omits_stdout_and_secrets(&stderr);
    });
}

// The warning for the userEnvProbe that attached `up` runs before attaching the shell also
// hides secret-sensitive containerEnv values, including one that remoteEnv does not reference.
// The fixture's decune config selects a shell that exits 0 at once. Without it, attached
// `up` would pick the failing login shell, whose stderr reaches the terminal without
// passing through decune.
#[test]
fn up_attached_user_env_probe_failure_warning_omits_stdout_and_redacts_secrets() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .copy_fixture_dir(USER_ENV_PROBE_FAILURE_FIXTURE)
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();

    with_clean_workspace_containers_and_images(&workspace_root, || {
        let assert = decune()
            .arg("up")
            .arg(&workspace_root)
            .env("DECUNE_TEST_PROBE_SECRET", PROBE_LOCAL_SECRET)
            .env(
                "DECUNE_TEST_PROBE_UNREFERENCED_SECRET",
                PROBE_UNREFERENCED_SECRET,
            )
            .assert()
            .success()
            .stdout(predicate::str::is_empty());

        let stderr = String::from_utf8_lossy(&assert.get_output().stderr);
        assert_user_env_probe_warning_omits_stdout_and_secrets(&stderr);
    });
}

#[test]
fn up_detach_applies_probe_env_to_remote_process_not_container_env() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            r#"
            FROM alpine:3.20
            RUN printf '%s\n' \
              '#!/bin/sh' \
              'export DECUNE_PROBED_REMOTE_ONLY=from-probe' \
              'exec /bin/sh "$@"' \
              >/usr/local/bin/decune-probe-shell \
              && chmod +x /usr/local/bin/decune-probe-shell \
              && adduser -D -s /usr/local/bin/decune-probe-shell decune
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
              "userEnvProbe": "loginShell",
              "postStartCommand": "test \"$DECUNE_PROBED_REMOTE_ONLY\" = \"from-probe\" && printf '%s' \"$DECUNE_PROBED_REMOTE_ONLY\" >/tmp/decune-probe-remote-only"
            }
            "#,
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
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"));

        let output = runtime
            .block_on(async {
                exec_single_workspace_container(
                    &workspace_root,
                    ["cat", "/tmp/decune-probe-remote-only"],
                )
            })
            .unwrap();
        assert_eq!(output, "from-probe");

        let inspect = runtime
            .block_on(async { inspect_single_workspace_container(&workspace_root) })
            .unwrap();
        assert!(!inspect_has_env(
            &inspect,
            "DECUNE_PROBED_REMOTE_ONLY=from-probe"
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
fn up_config_shell_failure_does_not_fallback() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".decune/config.toml",
            r#"
            version = 1
            [session]
            shell = "/usr/local/bin/decune-missing-shell"
            "#,
        )
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .arg("up")
            .arg(&workspace_root)
            .assert()
            .code(127)
            .stdout(predicate::str::contains(
                "/usr/local/bin/decune-missing-shell",
            ))
            .stderr(predicate::str::contains("Started dev container"));
    });

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn up_detach_warns_on_changed_create_config_without_replacing_container() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20"
            }
            "#,
        )
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"));

        let first_id = runtime.block_on(async {
            let containers = workspace_containers(&workspace_root).unwrap();
            assert_eq!(containers.len(), 1);
            containers[0].id.clone().unwrap()
        });

        workspace
            .write_file(
                ".devcontainer/devcontainer.json",
                r#"
                {
                  "image": "alpine:3.20",
                  "containerEnv": {
                    "DECUNE_CHANGED_CONFIG": "1"
                  }
                }
                "#,
            )
            .unwrap();

        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(
                "Warning: Dev container configuration changed",
            ))
            .stderr(predicate::str::contains("Run decune rebuild"));

        runtime.block_on(async {
            let containers = workspace_containers(&workspace_root).unwrap();
            assert_eq!(containers.len(), 1);
            assert_eq!(containers[0].id.as_deref(), Some(first_id.as_str()));
            assert!(
                containers[0]
                    .state
                    .as_ref()
                    .is_some_and(|state| state == "running")
            );
        });
    });

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn up_detach_uses_explicit_config_and_applies_create_settings() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer/explicit").unwrap();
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
            ".devcontainer/explicit/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "containerEnv": {
                "DECUNE_EXPLICIT_CONFIG": "enabled"
              },
              "runArgs": [
                "--add-host", "decune.example:127.0.0.1",
                "--dns", "1.1.1.1"
              ]
            }
            "#,
        )
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .args([
                "up",
                "--detach",
                "--config",
                ".devcontainer/explicit/devcontainer.json",
            ])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"));

        runtime.block_on(async {
            let inspect = inspect_single_workspace_container(&workspace_root).unwrap();
            let config = inspect.config.expect("container config should exist");
            let host_config = inspect
                .host_config
                .expect("container host config should exist");
            let env = config.env.unwrap_or_default();

            assert!(
                env.iter()
                    .any(|entry| entry == "DECUNE_EXPLICIT_CONFIG=enabled")
            );
            assert!(
                host_config
                    .extra_hosts
                    .unwrap_or_default()
                    .iter()
                    .any(|entry| entry == "decune.example:127.0.0.1")
            );
            assert!(
                host_config
                    .dns
                    .unwrap_or_default()
                    .iter()
                    .any(|entry| entry == "1.1.1.1")
            );
        });
    });

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}
