use crate::harness::*;

#[test]
fn rebuild_recreates_container_and_preserves_managed_volume() {
    let env = CliTestEnv::new();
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
    let volume_name = format!("decune-rebuild-test-{}", workspace_id(&workspace_root));

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
        cleanup_workspace_volumes(&workspace_root).unwrap();
        create_managed_volume(&workspace_root, &volume_name).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        env.decune()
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

        env.decune()
            .args(["rebuild", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(
                "Removed existing dev container for rebuild",
            ))
            .stderr(predicate::str::contains("Started dev container"));

        runtime.block_on(async {
            let containers = workspace_containers(&workspace_root).unwrap();
            assert_eq!(containers.len(), 1);
            assert_ne!(containers[0].id.as_deref(), Some(first_id.as_str()));
            assert!(
                containers[0]
                    .state
                    .as_ref()
                    .is_some_and(|state| state == "running")
            );

            let volumes = workspace_volumes(&workspace_root).unwrap();
            assert_eq!(volumes, vec![volume_name.clone()]);
        });

        let second_id = runtime.block_on(async {
            let containers = workspace_containers(&workspace_root).unwrap();
            containers[0].id.clone().unwrap()
        });

        env.decune()
            .args(["up", "--detach", "--rebuild"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(
                "Removed existing dev container for rebuild",
            ))
            .stderr(predicate::str::contains("Started dev container"));

        runtime.block_on(async {
            let containers = workspace_containers(&workspace_root).unwrap();
            assert_eq!(containers.len(), 1);
            assert_ne!(containers[0].id.as_deref(), Some(second_id.as_str()));

            let volumes = workspace_volumes(&workspace_root).unwrap();
            assert_eq!(volumes, vec![volume_name.clone()]);
        });
    });

    runtime.block_on(async {
        let container_cleanup = cleanup_workspace_containers(&workspace_root);
        let volume_cleanup = cleanup_workspace_volumes(&workspace_root);
        container_cleanup.and(volume_cleanup).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn rebuild_no_cache_reruns_dockerfile_build_steps() {
    let env = CliTestEnv::new();
    let workspace = support::TempWorkspace::new().unwrap();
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
            RUN head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n' > /build-token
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
        env.decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"));

        let first_token = runtime
            .block_on(async {
                exec_single_workspace_container(&workspace_root, ["cat", "/build-token"])
            })
            .unwrap();

        env.decune()
            .args(["rebuild", "--detach", "--no-cache"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(
                "Removed existing dev container for rebuild",
            ))
            .stderr(predicate::str::contains("Started dev container"));

        let second_token = runtime
            .block_on(async {
                exec_single_workspace_container(&workspace_root, ["cat", "/build-token"])
            })
            .unwrap();

        assert_ne!(first_token, second_token);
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
