use crate::harness::*;

#[test]
fn up_detach_reuses_container_only_for_the_same_ssh_agent_socket() {
    let workspace = support::TempWorkspace::new().unwrap();
    let socket_workspace = support::TempWorkspace::new().unwrap();
    workspace.create_dir(".devcontainer").unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"
            {
              "image": "alpine:3.20",
              "postStartCommand": "test \"${SSH_AUTH_SOCK:-}\" = /run/decune/ssh-agent.sock && test -S /run/decune/ssh-agent.sock"
            }
            "#,
        )
        .unwrap();
    write_global_host_config(r#"ssh_agent = "auto""#);
    let socket_path = socket_workspace.path().join("agent.sock");
    let _listener = UnixListener::bind(&socket_path).unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let other_socket = socket_workspace.path().join("other.sock");
    let _other_listener = UnixListener::bind(&other_socket).unwrap();

    with_clean_workspace_containers(&workspace_root, || {
        let up = |socket: &Path, message: &'static str| {
            decune()
                .env("SSH_AUTH_SOCK", socket)
                .args(["up", "--detach"])
                .arg(&workspace_root)
                .assert()
                .success()
                .stdout(predicate::str::is_empty())
                .stderr(predicate::str::contains(message));

            let inspect = inspect_single_workspace_container(&workspace_root).unwrap();
            assert!(inspect_has_env(
                &inspect,
                "SSH_AUTH_SOCK=/run/decune/ssh-agent.sock"
            ));
            inspect.id.unwrap()
        };
        let id = up(&socket_path, "Started dev container");
        assert_eq!(up(&socket_path, "Reusing running dev container"), id);
        decune()
            .env("SSH_AUTH_SOCK", &other_socket)
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .failure()
            .stderr(predicate::str::contains("decune rebuild"));
        assert_eq!(
            inspect_single_workspace_container(&workspace_root)
                .unwrap()
                .id,
            Some(id)
        );
    });
}

#[test]
fn up_detach_requires_rebuild_when_ssh_agent_socket_becomes_unavailable() {
    let workspace = support::TempWorkspace::new().unwrap();
    let socket_workspace = support::TempWorkspace::new().unwrap();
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
    write_global_host_config(r#"ssh_agent = "auto""#);
    let socket_path = socket_workspace.path().join("agent.sock");
    let _listener = UnixListener::bind(&socket_path).unwrap();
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
            .env("SSH_AUTH_SOCK", &socket_path)
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started dev container"));

        let first_id = runtime.block_on(async {
            let inspect = inspect_single_workspace_container(&workspace_root).unwrap();
            assert!(inspect_has_env(
                &inspect,
                "SSH_AUTH_SOCK=/run/decune/ssh-agent.sock"
            ));
            assert!(inspect_has_mount_target(
                &inspect,
                "/run/decune/ssh-agent.sock"
            ));
            inspect.id.unwrap()
        });

        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .assert()
            .failure()
            .stderr(predicate::str::contains("decune rebuild"));
        decune()
            .args(["rebuild", "--detach"])
            .arg(&workspace_root)
            .assert()
            .success();
        runtime.block_on(async {
            let inspect = inspect_single_workspace_container(&workspace_root).unwrap();
            assert_ne!(inspect.id.as_deref(), Some(first_id.as_str()));
            assert!(!inspect_has_env(
                &inspect,
                "SSH_AUTH_SOCK=/run/decune/ssh-agent.sock"
            ));
            assert!(!inspect_has_mount_target(
                &inspect,
                "/run/decune/ssh-agent.sock"
            ));
        });
    });

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}
