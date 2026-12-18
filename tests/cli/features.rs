use crate::harness::*;

fn local_user_feature_workspace() -> support::TempWorkspace {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.copy_fixture_dir("compose/features").unwrap();
    workspace
        .write_file(
            ".devcontainer/features/local-marker/install.sh",
            "set -eu\naddgroup -g 20001 newdev\nadduser -u 20001 -G newdev -D newdev\n",
        )
        .unwrap();
    workspace
}

#[test]
fn up_reuses_feature_created_numeric_user() {
    let workspace = local_user_feature_workspace();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"{
                "image": "alpine:3.20",
                "remoteUser": "20001:20001",
                "containerEnv": {"USER_HOME": "${remoteUserHome}"},
                "features": {"./features/local-marker": {}}
            }"#,
        )
        .unwrap();
    with_clean_workspace_containers_and_images(workspace.path(), || {
        assert_reuse_with_missing_image_id(workspace.path());
    });
}

#[rstest::rstest]
#[case::remote_user("remoteUser")]
#[case::container_user("containerUser")]
fn up_uses_recorded_config_when_new_feature_creates_new_user(#[case] user_key: &str) {
    let workspace = local_user_feature_workspace();
    let config = ".devcontainer/devcontainer.json";
    workspace
        .write_file(config, r#"{"image":"alpine:3.20"}"#)
        .unwrap();
    with_clean_workspace_containers_and_images(workspace.path(), || {
        let up = || {
            decune()
                .args(["up", "--detach", "--no-global-config"])
                .arg(workspace.path())
                .assert()
        };
        up().success();
        let id = inspect_single_workspace_container(workspace.path())
            .unwrap()
            .id
            .unwrap();
        workspace
            .write_file(
                config,
                serde_json::json!({
                    "image": "alpine:3.20",
                    (user_key): "newdev",
                    "features": {"./features/local-marker": {}}
                })
                .to_string(),
            )
            .unwrap();
        up().success()
            .stderr(predicate::str::contains(
                "Warning: Dev container configuration changed",
            ))
            .stderr(predicate::str::contains("Building Docker image").not());
        assert_eq!(
            inspect_single_workspace_container(workspace.path())
                .unwrap()
                .id
                .unwrap(),
            id
        );
        decune()
            .arg("down")
            .arg(workspace.path())
            .assert()
            .success();
        up().failure().stderr(predicate::str::contains(
            "Run decune rebuild to recreate it.",
        ));
        assert_container_is_not_running(&id);
    });
}

#[test]
fn up_reuses_feature_container_when_dockerfile_metadata_selects_the_remote_user() {
    let workspace = local_user_feature_workspace();
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            r#"FROM alpine:3.20
LABEL devcontainer.metadata='{"remoteUser":"root"}'
"#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"{
                "build": {"dockerfile": "Dockerfile"},
                "containerUser": "newdev",
                "features": {"./features/local-marker": {}},
                "postStartCommand": "test \"$(id -un)\" = root"
            }"#,
        )
        .unwrap();
    with_clean_workspace_containers_and_images(workspace.path(), || {
        let up = || {
            decune()
                .args(["up", "--detach", "--no-global-config"])
                .arg(workspace.path())
                .assert()
        };
        up().success();
        up().success()
            .stderr(predicate::str::contains("Reusing running dev container"))
            .stderr(predicate::str::contains("Building Docker image").not())
            .stderr(predicate::str::contains("configuration changed").not());
    });
}

#[test]
fn up_uses_recorded_config_when_both_image_references_are_missing() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.copy_fixture_dir("compose/features").unwrap();
    let config = ".devcontainer/devcontainer.json";
    let settings = serde_json::json!({
        "image": "alpine:3.20",
        "remoteUser": "root",
        "features": {"./features/local-marker": {}}
    });
    workspace.write_file(config, settings.to_string()).unwrap();
    with_clean_workspace_containers_and_images(workspace.path(), || {
        decune()
            .args(["up", "--detach", "--no-global-config"])
            .arg(workspace.path())
            .assert()
            .success();
        let first = inspect_single_workspace_container(workspace.path()).unwrap();
        let tag = first.config.unwrap().image.unwrap();
        assert_ne!(tag, "alpine:3.20");
        let mut settings = settings;
        settings["containerEnv"] = serde_json::json!({"CHANGED":"1"});
        workspace.write_file(config, settings.to_string()).unwrap();
        let tools = support::TempWorkspace::new().unwrap();
        decune()
            .args(["up", "--detach", "--no-global-config"])
            .arg(workspace.path())
            .env(
                "PATH",
                fake_docker_path(&tools, "cli/fake-bin/docker-missing-image-id.sh"),
            )
            .env("DECUNE_TEST_MISSING_IMAGE_ID", first.image.unwrap())
            .env("DECUNE_TEST_MISSING_IMAGE_TAG", tag)
            .assert()
            .success()
            .stderr(predicate::str::contains(
                "Warning: Dev container configuration changed",
            ))
            .stderr(predicate::str::contains("Building Docker image").not());
        let current = inspect_single_workspace_container(workspace.path()).unwrap();
        assert_eq!(current.id.unwrap(), first.id.unwrap());
        assert_eq!(current.state.unwrap().running, Some(true));
    });
}

#[rstest::rstest]
#[case::root("root")]
#[case::numeric("20001:20001")]
fn up_reuses_feature_container_with_missing_image_id(#[case] user: &str) {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.copy_fixture_dir("compose/features").unwrap();
    let base = format!("{}:base", workspace_image_repository(workspace.path()));
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            serde_json::json!({
                "image": base,
                "remoteUser": user,
                "features": {"./features/local-marker": {}}
            })
            .to_string(),
        )
        .unwrap();
    with_clean_workspace_containers_and_images(workspace.path(), || {
        create_nonroot_image_with_devcontainer_metadata_label_and_cmd(&base, "{}", vec!["true"])
            .unwrap();
        assert_reuse_with_missing_image_id(workspace.path());
    });
}

#[test]
fn up_detach_applies_local_feature_layer_and_container_env() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .create_dir(".devcontainer/features/env-tool")
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "build": {
                "dockerfile": "Dockerfile"
              },
              "features": {
                "./features/env-tool": {
                  "value": "from-option"
                }
              },
              "remoteUser": "remoteuser",
              "postStartCommand": "test \"${FROM_FEATURE:-}\" = yes && test -f /usr/local/share/decune-feature-installed"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            r"
            FROM alpine:3.20
            RUN adduser -D -u 1001 remoteuser
            USER root
            ",
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/env-tool/devcontainer-feature.json",
            r#"
            {
              "id": "env-tool",
              "version": "1.0.0",
              "name": "Env Tool",
              "options": {
                "value": {
                  "type": "string",
                  "default": "default"
                },
                "default-value": {
                  "type": "string",
                  "default": "from-default"
                }
              },
              "containerEnv": {
                "FROM_FEATURE": "yes",
                "PATH": "/opt/env-tool/bin:${PATH}"
              }
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/env-tool/install.sh",
            r#"
            set -eu
            test "${VALUE:-}" = "from-option"
            test "${DEFAULT_VALUE:-}" = "from-default"
            test "${FROM_FEATURE:-}" = yes
            case "$PATH" in *'${PATH}'*) exit 51;; esac
            case ":$PATH:" in *:/opt/env-tool/bin:*) ;; *) exit 52;; esac
            case ":$PATH:" in *:/bin:*) ;; *) exit 53;; esac
            test "${_CONTAINER_USER:-}" = root
            test "${_REMOTE_USER:-}" = remoteuser
            test "${_CONTAINER_USER_HOME:-}" = /root
            test "${_REMOTE_USER_HOME:-}" = /home/remoteuser
            mkdir -p /usr/local/share
            echo installed > /usr/local/share/decune-feature-installed
            "#,
        )
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    with_clean_workspace_containers_and_images(&workspace_root, || {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Building Docker image"))
            .stderr(predicate::str::contains("Started dev container"));

        assert_local_feature_layer_container_env(&workspace_root);
    });
}

#[rstest::rstest]
#[case::default("{}", "true")]
#[case::explicit_false("{ enabled = false }", "false")]
#[case::removed("false", "removed")]
fn local_feature_enabled_option_and_removal(#[case] config_value: &str, #[case] expected: &str) {
    let workspace = support::TempWorkspace::new().must();
    workspace
        .copy_fixture_dir("cli/workspaces/features/enabled-option")
        .must();
    workspace
        .write_file(
            ".decune/config.toml",
            format!("version = 1\n[features]\n\"./features/./enabled-option\" = {config_value}\n"),
        )
        .must();
    with_clean_workspace_containers_and_images(workspace.path(), || {
        decune()
            .args(["up", "--detach"])
            .arg(workspace.path())
            .assert()
            .success();
        decune()
            .arg("exec")
            .arg(workspace.path())
            .args([
                "--",
                "sh",
                "-c",
                "if test -f /installed-feature-enabled; then cat /installed-feature-enabled; else echo removed; fi",
            ])
            .assert()
            .success()
            .stdout(format!("{expected}\n"));
    });
}

fn assert_local_feature_layer_container_env(workspace_root: &Path) {
    let inspect = inspect_single_workspace_container(workspace_root).must();
    let config = inspect.config.unwrap_or_default();
    let env = config.env.unwrap_or_default();
    assert!(env.iter().any(|entry| entry == "FROM_FEATURE=yes"));
    let path = env
        .iter()
        .find_map(|entry| entry.strip_prefix("PATH="))
        .must_msg("container env should include PATH from Feature image");
    assert!(path.contains("/opt/env-tool/bin"), "{path}");
    assert!(path.contains("/bin"), "{path}");
    assert!(!path.contains("${PATH}"), "{path}");
    assert!(
        config
            .image
            .as_deref()
            .is_some_and(|image| image.starts_with("decune/"))
    );
}

#[test]
fn up_detach_uses_dockerfile_metadata_user_for_feature_install_env() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .create_dir(".devcontainer/features/metadata-user-tool")
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "build": {
                "dockerfile": "Dockerfile"
              },
              "features": {
                "./features/metadata-user-tool": {}
              },
              "postStartCommand": "test -f /usr/local/share/decune-metadata-user-feature-installed"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            r#"
            FROM alpine:3.20
            RUN adduser -D -u 1002 -h /home/metadatauser metadatauser
            LABEL devcontainer.metadata="{\"remoteUser\":\"metadatauser\",\"containerUser\":\"metadatauser\",\"updateRemoteUserUID\":false}"
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/metadata-user-tool/devcontainer-feature.json",
            r#"
            {
              "id": "metadata-user-tool",
              "version": "1.0.0",
              "name": "Metadata User Tool"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/metadata-user-tool/install.sh",
            r#"
            set -eu
            test "${_CONTAINER_USER:-}" = metadatauser
            test "${_REMOTE_USER:-}" = metadatauser
            test "${_CONTAINER_USER_HOME:-}" = /home/metadatauser
            test "${_REMOTE_USER_HOME:-}" = /home/metadatauser
            mkdir -p /usr/local/share
            echo installed > /usr/local/share/decune-metadata-user-feature-installed
            "#,
        )
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    with_clean_workspace_containers_and_images(&workspace_root, || {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"));
    });
}

#[test]
fn up_detach_rejects_feature_metadata_remote_user() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .create_dir(".devcontainer/features/user-tool")
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "features": {
                "./features/user-tool": {}
              }
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/user-tool/devcontainer-feature.json",
            r#"
            {
              "id": "user-tool",
              "version": "1.0.0",
              "name": "User Tool",
              "remoteUser": "featureuser"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/user-tool/install.sh",
            r"
            set -eu
            ",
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
            .failure()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("remoteUser"));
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
fn up_detach_rejects_feature_metadata_missing_name() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .create_dir(".devcontainer/features/name-tool")
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "features": {
                "./features/name-tool": {}
              }
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/name-tool/devcontainer-feature.json",
            r#"
            {
              "id": "name-tool",
              "version": "1.0.0"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/name-tool/install.sh",
            r"
            set -eu
            ",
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
            .failure()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(
                "Feature metadata must specify name",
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
fn up_detach_preserves_base_image_user_after_feature_layer() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .create_dir(".devcontainer/features/root-tool")
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "build": {
                "dockerfile": "Dockerfile"
              },
              "features": {
                "./features/root-tool": {}
              },
              "postStartCommand": "test \"$(id -un)\" = devuser && test -f /usr/local/share/decune-root-tool"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            r"
            FROM alpine:3.20
            RUN adduser -D -u 1001 devuser
            USER devuser
            ",
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/root-tool/devcontainer-feature.json",
            r#"
            {
              "id": "root-tool",
              "version": "1.0.0",
              "name": "Root Tool"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/root-tool/install.sh",
            r#"
            set -eu
            test "$(id -un)" = root
            mkdir -p /usr/local/share
            echo installed > /usr/local/share/decune-root-tool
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
fn up_detach_isolates_feature_option_env_between_features() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .create_dir(".devcontainer/features/alpha")
        .unwrap();
    workspace.create_dir(".devcontainer/features/beta").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "features": {
                "./features/alpha": {
                  "version": "from-alpha"
                },
                "./features/beta": {}
              },
              "postStartCommand": "test -f /usr/local/share/decune-alpha && test -f /usr/local/share/decune-beta"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/alpha/devcontainer-feature.json",
            r#"
            {
              "id": "alpha",
              "version": "1.0.0",
              "name": "Alpha",
              "options": {
                "version": {
                  "type": "string",
                  "default": "default"
                }
              }
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/alpha/install.sh",
            r#"
            set -eu
            test "${VERSION:-}" = "from-alpha"
            mkdir -p /usr/local/share
            echo installed > /usr/local/share/decune-alpha
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/beta/devcontainer-feature.json",
            r#"
            {
              "id": "beta",
              "version": "1.0.0",
              "name": "Beta"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/beta/install.sh",
            r#"
            set -eu
            test -z "${VERSION+x}"
            mkdir -p /usr/local/share
            echo installed > /usr/local/share/decune-beta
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
fn up_detach_reuses_existing_container_without_reapplying_feature_metadata_label() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .create_dir(".devcontainer/features/lifecycle-tool")
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "features": {
                "./features/lifecycle-tool": {}
              }
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/lifecycle-tool/devcontainer-feature.json",
            r#"
            {
              "id": "lifecycle-tool",
              "version": "1.0.0",
              "name": "Lifecycle Tool",
              "postStartCommand": "echo feature-post-start >> /tmp/decune-feature-lifecycle"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/lifecycle-tool/install.sh",
            r"
            set -eu
            mkdir -p /usr/local/share
            echo installed > /usr/local/share/decune-lifecycle-tool
            ",
        )
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();

    with_clean_workspace_containers_and_images(&workspace_root, || {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"));

        assert_feature_image_metadata_labels(&workspace_root);

        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Reusing running dev container"));
    });
}

fn assert_feature_image_metadata_labels(workspace_root: &Path) {
    let inspect = inspect_single_workspace_container(workspace_root).must();
    let container_labels = inspect
        .config
        .as_ref()
        .and_then(|config| config.labels.as_ref())
        .must_msg("container labels should exist");
    let container_config_hash = container_labels
        .get("decune.config_hash")
        .must_msg("container should include decune config hash label")
        .clone();
    let image = inspect
        .config
        .as_ref()
        .and_then(|config| config.image.clone())
        .must_msg("container image should exist");
    let image = inspect_image(&image).must();
    let labels = image.config.and_then(|config| config.labels);
    assert!(
        !labels
            .as_ref()
            .is_some_and(|labels| labels.contains_key("devcontainer.metadata")),
        "final Feature image must not store decune-applied Feature metadata in devcontainer.metadata"
    );
    assert_eq!(
        labels
            .as_ref()
            .and_then(|labels| labels.get("decune.config_hash")),
        Some(&container_config_hash),
        "final Feature image label must match the container config hash"
    );
}

#[test]
fn up_detach_runs_feature_lifecycle_before_user_lifecycle() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .create_dir(".devcontainer/features/alpha")
        .unwrap();
    workspace.create_dir(".devcontainer/features/beta").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "features": {
                "./features/alpha": {},
                "./features/beta": {}
              },
              "postStartCommand": "printf 'user\n' >> /tmp/decune-lifecycle-order && test \"$(cat /tmp/decune-lifecycle-order)\" = \"alpha\nbeta\nuser\""
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/alpha/devcontainer-feature.json",
            r#"
            {
              "id": "alpha",
              "version": "1.0.0",
              "name": "Alpha",
              "postStartCommand": "printf 'alpha\n' >> /tmp/decune-lifecycle-order"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(".devcontainer/features/alpha/install.sh", "set -eu\n")
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/beta/devcontainer-feature.json",
            r#"
            {
              "id": "beta",
              "version": "1.0.0",
              "name": "Beta",
              "postStartCommand": "printf 'beta\n' >> /tmp/decune-lifecycle-order"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(".devcontainer/features/beta/install.sh", "set -eu\n")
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
fn up_detach_runs_feature_entrypoint_before_lifecycle() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .create_dir(".devcontainer/features/entrypoint-tool")
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "features": {
                "./features/entrypoint-tool": {}
              },
              "postStartCommand": "test -f /tmp/decune-feature-entrypoint"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/entrypoint-tool/devcontainer-feature.json",
            r#"
            {
              "id": "entrypoint-tool",
              "version": "1.0.0",
              "name": "Entrypoint Tool",
              "entrypoint": "touch /tmp/decune-feature-entrypoint"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/entrypoint-tool/install.sh",
            "set -eu\n",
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
fn up_detach_runs_feature_entrypoint_as_nonroot_image_user() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .create_dir(".devcontainer/features/entrypoint-tool")
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "build": {
                "dockerfile": "Dockerfile"
              },
              "features": {
                "./features/entrypoint-tool": {}
              },
              "postStartCommand": "test \"$(id -un)\" = app && test -f /tmp/decune-feature-entrypoint"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            r"
            FROM alpine:3.20
            RUN adduser -D -u 20001 app
            USER app
            ",
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/entrypoint-tool/devcontainer-feature.json",
            r#"
            {
              "id": "entrypoint-tool",
              "version": "1.0.0",
              "name": "Entrypoint Tool",
              "entrypoint": "touch /tmp/decune-feature-entrypoint"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/entrypoint-tool/install.sh",
            "set -eu\n",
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
fn up_detach_runs_feature_entrypoint_when_override_command_is_false() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .create_dir(".devcontainer/features/entrypoint-tool")
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "build": {
                "dockerfile": "Dockerfile"
              },
              "overrideCommand": false,
              "features": {
                "./features/entrypoint-tool": {}
              },
              "postStartCommand": "test -f /tmp/decune-feature-entrypoint && test -f /tmp/decune-image-command"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            r#"
            FROM alpine:3.20
            CMD ["/bin/sh", "-c", "touch /tmp/decune-image-command && trap 'exit 0' TERM; while sleep 1 & wait $!; do :; done"]
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/entrypoint-tool/devcontainer-feature.json",
            r#"
            {
              "id": "entrypoint-tool",
              "version": "1.0.0",
              "name": "Entrypoint Tool",
              "entrypoint": "touch /tmp/decune-feature-entrypoint"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/entrypoint-tool/install.sh",
            "set -eu\n",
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
fn up_detach_runs_feature_entrypoints_in_install_order() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .create_dir(".devcontainer/features/alpha")
        .unwrap();
    workspace.create_dir(".devcontainer/features/beta").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "features": {
                "./features/beta": {},
                "./features/alpha": {}
              },
              "postStartCommand": "actual=$(cat /tmp/decune-feature-entrypoint-order); expected=$(printf '%s\\n%s' alpha beta); test \"$actual\" = \"$expected\""
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/alpha/devcontainer-feature.json",
            r#"
            {
              "id": "alpha",
              "version": "1.0.0",
              "name": "Alpha",
              "entrypoint": "printf '%s\\n' alpha >> /tmp/decune-feature-entrypoint-order"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(".devcontainer/features/alpha/install.sh", "set -eu\n")
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/beta/devcontainer-feature.json",
            r#"
            {
              "id": "beta",
              "version": "1.0.0",
              "name": "Beta",
              "entrypoint": "printf '%s\\n' beta >> /tmp/decune-feature-entrypoint-order"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(".devcontainer/features/beta/install.sh", "set -eu\n")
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
fn up_detach_waits_for_slow_feature_entrypoint_without_timing_out() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .create_dir(".devcontainer/features/entrypoint-tool")
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "features": {
                "./features/entrypoint-tool": {}
              },
              "postStartCommand": "test -f /tmp/decune-slow-feature-entrypoint"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/entrypoint-tool/devcontainer-feature.json",
            r#"
            {
              "id": "entrypoint-tool",
              "version": "1.0.0",
              "name": "Entrypoint Tool",
              "entrypoint": "sleep 31; touch /tmp/decune-slow-feature-entrypoint"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/entrypoint-tool/install.sh",
            "set -eu\n",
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
fn up_detach_fails_when_feature_entrypoint_exits_non_zero() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .create_dir(".devcontainer/features/entrypoint-tool")
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "features": {
                "./features/entrypoint-tool": {}
              }
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/entrypoint-tool/devcontainer-feature.json",
            r#"
            {
              "id": "entrypoint-tool",
              "version": "1.0.0",
              "name": "Entrypoint Tool",
              "entrypoint": "echo decune-entrypoint-failed >&2; exit 23"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/entrypoint-tool/install.sh",
            "set -eu\n",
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
            .failure()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Container exited during startup"))
            .stderr(predicate::str::contains("Started dev container").not());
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
fn up_detach_fails_when_feature_entrypoint_exits_non_zero_after_delay() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .create_dir(".devcontainer/features/entrypoint-tool")
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "features": {
                "./features/entrypoint-tool": {}
              }
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/entrypoint-tool/devcontainer-feature.json",
            r#"
            {
              "id": "entrypoint-tool",
              "version": "1.0.0",
              "name": "Entrypoint Tool",
              "entrypoint": "sleep 1; echo decune-entrypoint-failed >&2; exit 23"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/features/entrypoint-tool/install.sh",
            "set -eu\n",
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
            .failure()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Container exited during startup"))
            .stderr(predicate::str::contains("exit code 23"))
            .stderr(predicate::str::contains("Started dev container").not());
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
#[ignore = "requires public OCI registry access"]
fn up_detach_starts_container_with_public_devcontainer_feature() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "features": {
                "ghcr.io/devcontainers/features/common-utils:2": {
                  "installZsh": false,
                  "upgradePackages": false
                }
              },
              "postStartCommand": "test -d /usr/local/share/devcontainer-features"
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
