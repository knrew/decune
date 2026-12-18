use crate::harness::*;

#[test]
fn up_skips_invalid_global_config_only_when_disabled() {
    let config_home = support::TempWorkspace::new().unwrap();
    let global = config_home
        .write_file("decune/config.toml", "version = [")
        .unwrap();
    for (args, project) in [
        (&["--no-global-config"][..], "version = 1\n"),
        (&[][..], "version = 1\nuse_global_config = false\n"),
    ] {
        let workspace = support::TempWorkspace::new().unwrap();
        workspace
            .write_file(
                ".devcontainer/devcontainer.json",
                r#"{"image":"alpine:3.20"}"#,
            )
            .unwrap();
        let up = || {
            let mut command = decune();
            command
                .env("XDG_CONFIG_HOME", config_home.path())
                .args(["up", "--detach"]);
            command
        };
        with_clean_workspace_containers(workspace.path(), || {
            up().arg(workspace.path())
                .assert()
                .failure()
                .stderr(predicate::str::contains(global.to_str().unwrap()));

            workspace
                .write_file(".decune/config.toml", project)
                .unwrap();
            up().args(args)
                .arg(workspace.path())
                .assert()
                .success()
                .stderr(predicate::str::contains("Started dev container"));
        });
    }
}

#[test]
fn up_detach_publishes_app_port() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "appPort": ["8080"]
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

        runtime.block_on(async {
            let inspect = inspect_single_workspace_container(&workspace_root).unwrap();
            let ports = inspect
                .network_settings
                .and_then(|settings| settings.ports)
                .unwrap_or_default();
            let bindings = ports
                .get("8080/tcp")
                .and_then(|bindings| bindings.as_ref())
                .expect("expected appPort to publish 8080/tcp");
            let binding = bindings
                .first()
                .expect("expected at least one published appPort binding");

            assert!(
                binding
                    .host_port
                    .as_deref()
                    .is_some_and(|port| !port.is_empty())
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
fn up_detach_applies_project_read_only_bind_mount() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace.create_dir(".decune").unwrap();
    workspace.create_dir("host-cache").unwrap();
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

[mounts]
"/mnt/decune-cache" = { bind = "host-cache" }
"#,
        )
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let expected_source = workspace_root.join("host-cache").canonicalize().unwrap();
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

        runtime.block_on(async {
            let inspect = inspect_single_workspace_container(&workspace_root).unwrap();
            let host_config = inspect
                .host_config
                .expect("container host config should exist");
            let mounts = host_config.mounts.unwrap_or_default();
            let mount = mounts
                .iter()
                .find(|mount| mount.target.as_deref() == Some("/mnt/decune-cache"))
                .expect("expected configured bind mount");

            assert_eq!(mount.source.as_deref(), expected_source.to_str());
            assert_eq!(mount.read_only, Some(true));
        });
    });

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[rstest::rstest]
#[case::global_replaces_metadata(false)]
#[case::project_removes_global_and_metadata(true)]
fn up_merges_mount_layers_before_creating_bind_sources(#[case] remove: bool) {
    let workspace = support::TempWorkspace::new().must();
    let config_home = support::TempWorkspace::new().must();
    workspace
        .copy_fixture_dir("cli/workspaces/mounts/layered")
        .must();
    config_home
        .write_fixture_file(
            "decune/config.toml",
            "cli/workspaces/mounts/layered/global.toml",
        )
        .must();
    if remove {
        workspace
            .write_file(
                ".decune/config.toml",
                "version = 1\n[mounts]\n\"/cache/.\" = false\n",
            )
            .must();
    }
    with_clean_workspace_containers_and_images(workspace.path(), || {
        decune()
            .args(["up", "--detach"])
            .arg(workspace.path())
            .env("XDG_CONFIG_HOME", config_home.path())
            .assert()
            .success();

        let inspect = inspect_single_workspace_container(workspace.path()).must();
        let mounts = inspect.host_config.must().mounts.unwrap_or_default();
        let cache = mounts
            .iter()
            .find(|mount| mount.target.as_deref() == Some("/cache"));
        assert!(!workspace.path().join("metadata-cache").exists());
        assert_eq!(workspace.path().join("global-cache").is_dir(), !remove);
        if remove {
            assert!(cache.is_none());
        } else {
            let cache = cache.must();
            assert_eq!(cache.read_only, Some(true));
            let expected = workspace.path().join("global-cache").canonicalize().must();
            assert_eq!(cache.source.as_deref(), expected.to_str());
        }
    });
}

#[test]
fn up_detach_rejects_workspace_mount_without_workspace_folder() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "workspaceMount": "source=${localWorkspaceFolder},target=/workspace,type=bind"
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
                "workspaceFolder is required when workspaceMount is specified",
            ));
    });

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn up_detach_uses_explicit_workspace_folder_with_workspace_mount() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace.create_dir("app").unwrap();
    workspace
        .write_file("app/marker.txt", "workspace\n")
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "workspaceMount": "source=${localWorkspaceFolder},target=/workspace,type=bind",
              "workspaceFolder": "/workspace/app",
              "postStartCommand": "test \"$(pwd)\" = \"/workspace/app\" && test -f marker.txt"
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

        runtime.block_on(async {
            let inspect = inspect_single_workspace_container(&workspace_root).unwrap();
            let host_config = inspect
                .host_config
                .expect("container host config should exist");
            let mounts = host_config.mounts.unwrap_or_default();
            let workspace_mount = mounts
                .iter()
                .find(|mount| mount.target.as_deref() == Some("/workspace"))
                .expect("expected workspace mount");

            assert_eq!(workspace_mount.source.as_deref(), workspace_root.to_str());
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
fn up_detach_rejects_workspace_folder_outside_workspace_mount_target() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "workspaceMount": "source=${localWorkspaceFolder},target=/workspace,type=bind",
              "workspaceFolder": "/other"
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
                "workspaceFolder must be under the workspaceMount target",
            ));
    });

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn up_detach_resolves_remote_user_home_workspace_mount_target_before_validation() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace.write_file("marker.txt", "workspace\n").unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let image_tag = format!(
        "decune-test/remote-user-home-workspace-mount-{}:latest",
        workspace_id(&workspace_root)
    );
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            format!(
                r#"
                {{
                  "image": "{image_tag}",
                  "remoteUser": "node",
                  "workspaceMount": "source=${{localWorkspaceFolder}},target=${{remoteUserHome}}/src,type=bind",
                  "workspaceFolder": "/usr/local/share/node/src",
                  "postStartCommand": "test \"$(pwd)\" = \"/usr/local/share/node/src\" && test -f marker.txt"
                }}
                "#
            ),
        )
        .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
        remove_image_if_exists(&image_tag).unwrap();
        create_image_with_nonstandard_home_user(&workspace_root, &image_tag).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"));

        runtime.block_on(async {
            let inspect = inspect_single_workspace_container(&workspace_root).unwrap();
            let host_config = inspect
                .host_config
                .expect("container host config should exist");
            let mounts = host_config.mounts.unwrap_or_default();

            assert!(
                mounts
                    .iter()
                    .any(|mount| mount.target.as_deref() == Some("/usr/local/share/node/src")),
                "expected workspace mount target to use the actual remote user home"
            );
            assert!(
                mounts
                    .iter()
                    .all(|mount| mount.target.as_deref() != Some("/root/src")),
                "workspaceMount target must not use preliminary root home"
            );
        });
    });

    runtime.block_on(async {
        let container_cleanup = cleanup_workspace_containers(&workspace_root);
        let image_cleanup = remove_image_if_exists(&image_tag);
        container_cleanup.and(image_cleanup).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn up_detach_resolves_remote_user_home_workspace_folder_at_runtime() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace.write_file("marker.txt", "workspace\n").unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let image_tag = format!(
        "decune-test/remote-user-home-workspace-folder-{}:latest",
        workspace_id(&workspace_root)
    );
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            format!(
                r#"
                {{
                  "image": "{image_tag}",
                  "remoteUser": "node",
                  "workspaceMount": "source=${{localWorkspaceFolder}},target=${{remoteUserHome}}/src,type=bind",
                  "workspaceFolder": "${{remoteUserHome}}/src",
                  "postStartCommand": "test \"$(pwd)\" = \"/usr/local/share/node/src\" && test -f marker.txt"
                }}
                "#
            ),
        )
        .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
        remove_image_if_exists(&image_tag).unwrap();
        create_image_with_nonstandard_home_user(&workspace_root, &image_tag).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"));

        runtime.block_on(async {
            let inspect = inspect_single_workspace_container(&workspace_root).unwrap();
            let host_config = inspect
                .host_config
                .expect("container host config should exist");
            let mounts = host_config.mounts.unwrap_or_default();

            assert!(
                mounts
                    .iter()
                    .any(|mount| mount.target.as_deref() == Some("/usr/local/share/node/src")),
                "expected workspace mount target to use the actual remote user home"
            );
            assert!(
                mounts
                    .iter()
                    .all(|mount| mount.target.as_deref() != Some("/root/src")),
                "workspaceFolder must not force the workspace mount to preliminary root home"
            );
        });
    });

    runtime.block_on(async {
        let container_cleanup = cleanup_workspace_containers(&workspace_root);
        let image_cleanup = remove_image_if_exists(&image_tag);
        container_cleanup.and(image_cleanup).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn up_detach_resolves_remote_user_home_mount_target() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace.create_dir("host-cache").unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let image_tag = format!(
        "decune-test/remote-user-home-mount-{}:latest",
        workspace_id(&workspace_root)
    );
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            format!(
                r#"
                {{
                  "image": "{image_tag}",
                  "remoteUser": "node",
                  "mounts": [
                    "source=${{localWorkspaceFolder}}/host-cache,target=${{remoteUserHome}}/.cache,type=bind"
                  ]
                }}
                "#
            ),
        )
        .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
        remove_image_if_exists(&image_tag).unwrap();
        create_image_with_nonstandard_home_user(&workspace_root, &image_tag).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"));

        runtime.block_on(async {
            let inspect = inspect_single_workspace_container(&workspace_root).unwrap();
            let host_config = inspect
                .host_config
                .expect("container host config should exist");
            let mounts = host_config.mounts.unwrap_or_default();

            assert!(
                mounts
                    .iter()
                    .any(|mount| mount.target.as_deref() == Some("/usr/local/share/node/.cache")),
                "expected mount target to use the actual remote user home"
            );
            assert!(
                mounts
                    .iter()
                    .all(|mount| mount.target.as_deref() != Some("/home/node/.cache")),
                "remoteUserHome must not be guessed from the user name"
            );
        });
    });

    runtime.block_on(async {
        let container_cleanup = cleanup_workspace_containers(&workspace_root);
        let image_cleanup = remove_image_if_exists(&image_tag);
        container_cleanup.and(image_cleanup).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn up_detach_resolves_remote_user_home_mount_target_for_dockerfile() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace.create_dir("host-cache").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "build": {
                "dockerfile": "Dockerfile"
              },
              "remoteUser": "node",
              "mounts": [
                "source=${localWorkspaceFolder}/host-cache,target=${remoteUserHome}/.cache,type=bind"
              ]
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".devcontainer/Dockerfile",
            r"
            FROM alpine:3.20
            RUN adduser -D -h /usr/local/share/node node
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
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"));

        runtime.block_on(async {
            let inspect = inspect_single_workspace_container(&workspace_root).unwrap();
            let host_config = inspect
                .host_config
                .expect("container host config should exist");
            let mounts = host_config.mounts.unwrap_or_default();

            assert!(
                mounts
                    .iter()
                    .any(|mount| mount.target.as_deref() == Some("/usr/local/share/node/.cache")),
                "expected mount target to use the actual remote user home"
            );
            assert!(
                mounts
                    .iter()
                    .all(|mount| mount.target.as_deref() != Some("/home/node/.cache")),
                "remoteUserHome must not be guessed from the user name"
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
fn up_detach_resolves_bind_mount_after_initialize_command() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace.create_dir(".decune").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "initializeCommand": "mkdir -p host-cache"
            }
            "#,
        )
        .unwrap();
    workspace
        .write_file(
            ".decune/config.toml",
            r#"
version = 1

[mounts]
"/mnt/decune-cache" = { bind = "host-cache" }
"#,
        )
        .unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let expected_source = workspace_root.join("host-cache");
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

        runtime.block_on(async {
            let inspect = inspect_single_workspace_container(&workspace_root).unwrap();
            let host_config = inspect
                .host_config
                .expect("container host config should exist");
            let mounts = host_config.mounts.unwrap_or_default();
            let mount = mounts
                .iter()
                .find(|mount| mount.target.as_deref() == Some("/mnt/decune-cache"))
                .expect("expected initialized bind mount");

            assert_eq!(
                mount.source.as_deref(),
                Some(expected_source.canonicalize().unwrap().to_str().unwrap())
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

struct VolumeCleanup<const N: usize>([String; N]);

impl<const N: usize> Drop for VolumeCleanup<N> {
    fn drop(&mut self) {
        for name in &self.0 {
            _ = docker_status(["volume", "rm", "--force", name]);
        }
    }
}

#[test]
fn up_manages_new_named_volume_through_rebuild_and_remove() {
    let workspace = support::TempWorkspace::new().must();
    let project = r#"work,"quoted""#;
    let root = workspace.create_dir(project).must().canonicalize().must();
    let id = workspace_id(&root);
    let volumes = VolumeCleanup([format!("decune-cache-{id}")]);
    let [name] = &volumes.0;
    workspace
        .write_file(
            format!("{project}/.devcontainer/devcontainer.json"),
            serde_json::json!({
                "image": "alpine:3.20",
                "mounts": [format!("type=volume,source={name},target=/cache")],
            })
            .to_string(),
        )
        .must();

    with_clean_workspace_containers(&root, || {
        decune()
            .args(["up", "--detach"])
            .arg(&root)
            .assert()
            .success();
        decune()
            .arg("status")
            .arg(&root)
            .assert()
            .success()
            .stdout(predicate::str::contains("Volumes: 1"));
        let labels =
            docker_output(["volume", "inspect", "--format", "{{json .Labels}}", name]).must();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&labels).must(),
            serde_json::json!({
                "decune.managed": "true",
                "decune.workspace_id": id,
                "decune.workspace": root,
            })
        );

        exec_single_workspace_container(&root, ["touch", "/cache/marker"]).must();
        decune().arg("down").arg(&root).assert().success();
        decune()
            .args(["rebuild", "--detach"])
            .arg(&root)
            .assert()
            .success();
        exec_single_workspace_container(&root, ["test", "-f", "/cache/marker"]).must();
        decune()
            .args(["remove", "--no-confirm"])
            .arg(&root)
            .assert()
            .success();
        let remaining = docker_output([
            "volume",
            "ls",
            "--quiet",
            "--filter",
            &format!("name=^{name}$"),
        ])
        .must();
        assert_eq!(remaining, "");
    });
}

#[test]
fn up_manages_named_volumes_from_dockerfile_workspace_config_and_feature() {
    let workspace = support::TempWorkspace::new().must();
    let root = workspace.path().canonicalize().must();
    let id = workspace_id(&root);
    let volumes = VolumeCleanup(
        ["config", "feature", "image", "workspace"].map(|key| format!("decune-{id}-{key}")),
    );
    for file in [
        ".devcontainer/devcontainer.json",
        ".devcontainer/Dockerfile",
        ".devcontainer/features/cache/devcontainer-feature.json",
        ".decune/config.toml",
    ] {
        workspace
            .write_fixture_template(
                file,
                format!("cli/workspaces/mounts/named-volumes/{file}"),
                &[("__ID__", &id)],
            )
            .must();
    }
    workspace
        .write_file(".devcontainer/features/cache/install.sh", "exit 0\n")
        .must();

    with_clean_workspace_containers_and_images(&root, || {
        decune()
            .args(["up", "--detach"])
            .arg(&root)
            .assert()
            .success();
        let mut managed = workspace_volumes(&root).must();
        managed.sort();
        assert_eq!(managed, volumes.0);
        exec_single_workspace_container(&root, ["test", "!", "-e", "/image/seed"]).must();
        cleanup_workspace_containers(&root).must();
        assert!(workspace_containers(&root).must().is_empty());

        let cache = workspace
            .write_file(format!("cache/decune/{id}/marker"), "")
            .must();
        let clean = decune()
            .env("XDG_CACHE_HOME", root.join("cache"))
            .args(["clean", "--json", "--no-confirm"])
            .assert()
            .success();
        let report: serde_json::Value = serde_json::from_slice(&clean.get_output().stdout).must();
        assert_eq!(report["targets"][0]["workspace_id"], id);
        assert_eq!(report["targets"][0]["reason"], "managed_resource");
        assert!(cache.exists());

        decune()
            .args(["remove", "--workspace-id", &id, "--no-confirm"])
            .assert()
            .success();
        assert_eq!(workspace_volumes(&root).must(), Vec::<String>::new());
    });
}

#[test]
fn up_preserves_existing_volume_ownership_and_skips_anonymous_volumes() {
    let workspace = support::TempWorkspace::new().must();
    let root = workspace.path().canonicalize().must();
    let other = workspace.create_dir("other").must().canonicalize().must();
    let id = workspace_id(&root);
    let volumes = VolumeCleanup([format!("external-{id}"), format!("other-{id}")]);
    let [external, owned] = &volumes.0;
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            serde_json::json!({
                "image": "alpine:3.20",
                "mounts": [
                    format!("type=volume,source={external},target=/shared"),
                    format!("type=volume,source={owned},target=/other"),
                    "type=volume,target=/anon"
                ]
            })
            .to_string(),
        )
        .must();

    docker_status(["volume", "create", external]).must();
    create_managed_volume(&other, owned).must();
    let labels = || {
        docker_output([
            "volume",
            "inspect",
            "--format",
            "{{json .Labels}}",
            external,
            owned,
        ])
        .must()
    };
    let original = labels();
    with_clean_workspace_containers(&root, || {
        decune()
            .args(["up", "--detach"])
            .arg(&root)
            .assert()
            .success();
        assert_eq!(workspace_volumes(&root).must(), Vec::<String>::new());
        decune()
            .args(["remove", "--no-confirm"])
            .arg(&root)
            .assert()
            .success();
        assert_eq!(workspace_volumes(&other).must(), [owned.as_str()]);
        assert_eq!(labels(), original);
    });
}

#[test]
fn up_rejects_user_volume_labels() {
    let workspace = support::TempWorkspace::new().must();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"{"image":"alpine:3.20","mounts":["type=volume,target=/cache,volume-label=decune.managed=true"]}"#,
        )
        .must();
    decune()
        .args(["up", "--detach"])
        .arg(workspace.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "Unsupported mount option: volume-label",
        ));
}
