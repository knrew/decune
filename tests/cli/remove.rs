use crate::harness::*;

const VOLUME_WARNING: &str =
    "Removing a named volume deletes all its data, including any data written by other workspaces.";

fn assert_volume_warning_after(preview: &str, last_entry: &str) {
    let (list, rest) = preview.split_once(VOLUME_WARNING).must_msg(preview);
    assert!(list.contains(last_entry), "{preview}");
    assert!(!rest.contains(VOLUME_WARNING), "{preview}");
}

#[test]
fn down_and_remove_manage_image_container() {
    let workspace = support::TempWorkspace::new().unwrap();
    let container_tools_dir = fake_container_tools_bundle(&workspace);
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
            .env("DECUNE_CONTAINER_TOOLS_DIR", &container_tools_dir)
            .assert()
            .success();

        decune()
            .arg("down")
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Stopped dev container"));

        runtime.block_on(async {
            let containers = workspace_containers(&workspace_root).unwrap();
            assert_eq!(containers.len(), 1);
            assert_container_is_not_running(containers[0].id.as_deref().unwrap());
        });

        let stopped_id = runtime.block_on(async {
            let containers = workspace_containers(&workspace_root).unwrap();
            containers[0].id.clone().unwrap()
        });

        decune()
            .args(["up", "--detach"])
            .arg(&workspace_root)
            .env("DECUNE_CONTAINER_TOOLS_DIR", &container_tools_dir)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Started existing dev container"));

        runtime.block_on(async {
            let containers = workspace_containers(&workspace_root).unwrap();
            assert_eq!(containers.len(), 1);
            assert_eq!(containers[0].id.as_deref(), Some(stopped_id.as_str()));
            assert!(
                containers[0]
                    .state
                    .as_ref()
                    .is_some_and(|state| state == "running")
            );
        });

        decune()
            .args(["rm", "--no-confirm"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Removed dev container resources"));

        runtime.block_on(async {
            let containers = workspace_containers(&workspace_root).unwrap();
            assert!(containers.is_empty());
        });

        decune()
            .arg("down")
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(
                "No dev container found for this workspace",
            ));

        decune()
            .args(["remove", "--no-confirm"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Removed dev container resources"));
    });

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

fn isolated_decune(temp: &support::TempWorkspace) -> TestCommand {
    let mut command = decune();
    command
        .env("XDG_STATE_HOME", temp.path().join("state"))
        .env("XDG_RUNTIME_DIR", temp.path().join("runtime"))
        .env("XDG_CONFIG_HOME", temp.path().join("config"))
        .env("XDG_CACHE_HOME", temp.path().join("cache"));
    command
}

#[test]
fn down_and_rm_by_workspace_id_after_deleting_the_workspace() {
    let workspace = support::TempWorkspace::new().unwrap();
    workspace
        .write_file(
            ".devcontainer/devcontainer.json",
            r#"{"image":"alpine:3.20"}"#,
        )
        .unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let temp = support::TempWorkspace::new().unwrap();
    temp.write_file("config/decune/config.toml", "version = 1\n")
        .unwrap();
    with_clean_workspace_containers_and_images(&root, || {
        isolated_decune(&temp)
            .args(["up", "--detach"])
            .env(
                "DECUNE_CONTAINER_TOOLS_DIR",
                fake_container_tools_bundle(&temp),
            )
            .arg(&root)
            .assert()
            .success();
        drop(workspace);
        assert!(!root.exists());

        let summary = isolated_decune(&temp).arg("status").assert().success();
        let output = std::str::from_utf8(&summary.get_output().stdout).unwrap();
        let id = output
            .lines()
            .find(|row| row.contains(root.to_str().unwrap()))
            .and_then(|row| row.split_whitespace().next())
            .unwrap();
        assert_eq!(id, workspace_id(&root));
        let state_dir = temp.path().join("state/decune").join(id);
        let runtime_dir = temp.path().join("runtime/decune").join(id);
        fs::create_dir_all(&runtime_dir).unwrap();

        isolated_decune(&temp)
            .args(["down", "--workspace-id", id])
            .assert()
            .success();
        let containers = workspace_containers(&root).unwrap();
        assert_eq!(containers.len(), 1);
        assert_container_is_not_running(containers[0].id.as_deref().unwrap());
        assert!(state_dir.join("state.toml").exists());

        isolated_decune(&temp)
            .args(["remove", "--workspace-id", id])
            .assert()
            .failure()
            .stderr(predicate::str::contains("--no-confirm"));
        assert_eq!(workspace_containers(&root).unwrap().len(), 1);
        assert!(state_dir.exists());

        isolated_decune(&temp)
            .args(["rm", "--workspace-id", id, "--no-confirm"])
            .assert()
            .success();
        assert!(workspace_containers(&root).unwrap().is_empty());
        assert!(!state_dir.exists());
        assert!(!runtime_dir.exists());
        assert!(!root.exists());
    });
}

#[test]
fn workspace_id_targets_only_the_matching_compose_project_without_state() {
    let temp = support::TempWorkspace::new().unwrap();
    let fake_path = fake_docker_path(&temp, "cli/remove/owned-resources-and-images.sh");
    let log = temp.path().join("docker.log");
    let other = temp
        .write_file("runtime/decune/aaaaaaaaaaaa/marker", "keep")
        .unwrap();
    let run = |args: &[&str]| {
        let result = isolated_decune(&temp)
            .env("PATH", &fake_path)
            .env("DECUNE_FAKE_COMMAND_LOG", &log)
            .args(args)
            .args(["--workspace-id", "bbbbbbbbbbbb"])
            .assert()
            .success();
        (fs::read_to_string(&log).unwrap(), result)
    };

    let (stopped, _) = run(&["down", "--timeout", "7"]);
    assert!(stopped.contains("stop --time 7 compose-primary-id"));
    assert!(stopped.contains("stop --time 7 compose-sidecar-id"));
    assert!(!stopped.contains("rm "));

    let (removed, result) = run(&["rm", "--images", "--no-confirm"]);
    result
        .stderr(predicate::str::contains(
            "Keeping Docker volume compose-volume: cannot verify whether it is external",
        ))
        .stderr(predicate::str::contains(
            "Keeping Docker volume shared-volume: cannot verify whether it is external",
        ));
    assert!(!removed.contains("volume rm"), "{removed}");
    for action in [
        "rm --force --volumes compose-primary-id",
        "rm --force --volumes compose-sidecar-id",
        "network rm compose-network",
        "image rm --no-prune --force decune/compose-one-bbbbbbbbbbbb:hash2",
    ] {
        assert!(removed.contains(action), "{removed}");
    }
    for action in removed
        .lines()
        .filter(|line| line.starts_with("stop ") || line.contains("rm "))
    {
        assert!(!action.contains("standalone"), "{action}");
    }
    assert!(other.exists());
}

#[rstest::rstest]
#[case::missing_compose_file(r#"{"dockerComposeFile":"compose.yaml","service":"app"}"#, true)]
#[case::invalid_devcontainer("{", true)]
#[case::no_compose_project("{", false)]
fn remove_keeps_managed_volume_only_for_known_project_when_planning_fails(
    #[case] config: &str,
    #[case] has_project: bool,
) {
    let temp = support::TempWorkspace::new().unwrap();
    temp.write_file(".devcontainer/devcontainer.json", config)
        .unwrap();
    let root = temp.path().canonicalize().unwrap();
    let id = workspace_id(&root);
    if has_project {
        temp.write_fixture_template(
            format!("state/decune/{id}/state.toml"),
            "cli/remove/state-only.toml",
            &[
                ("__WORKSPACE__", root.to_str().unwrap()),
                ("__PROJECT__", &format!("decune-test-{id}")),
            ],
        )
        .unwrap();
    }

    let volume = format!("decune-remove-volume-{id}");
    create_managed_volume(&root, &volume).unwrap();
    let result = isolated_decune(&temp)
        .args(["remove", "--no-confirm"])
        .arg(&root)
        .assert();
    let remaining = workspace_volumes(&root).unwrap();
    cleanup_workspace_volumes(&root).unwrap();

    let result = result.success().stderr(predicate::str::contains(
        "Docker Compose lifecycle planning failed",
    ));
    if has_project {
        assert_eq!(remaining, [volume.as_str()]);
        result.stderr(predicate::str::contains(format!(
            "Keeping Docker volume {volume}: cannot verify whether it is external"
        )));
    } else {
        assert!(remaining.is_empty(), "{remaining:?}");
    }
}

fn create_container_with_volume_mounts(
    temp: &support::TempWorkspace,
    image: &str,
    user_volume: &str,
    foreign: &str,
) {
    let root = temp.path().canonicalize().must();
    let id = workspace_id(&root);
    let source = temp.create_dir("private-bind-source").must();
    temp.write_file("image/Dockerfile", "FROM alpine:3.20\nVOLUME /image\n")
        .must();
    docker_status(["build", "-t", image, root.join("image").to_str().must()]).must();
    docker_status([
        "create",
        "--name",
        image,
        "--label",
        "decune.managed=true",
        "--label",
        &format!("decune.workspace_id={id}"),
        "--volume",
        &format!("{user_volume}:/one"),
        "--volume",
        &format!("{user_volume}:/two"),
        "--mount",
        &format!("type=volume,source={foreign},target=/other"),
        "--mount",
        &format!(
            "type=volume,target=/anonymous,volume-label=decune.managed=true,volume-label=decune.workspace_id={id},volume-label=decune.workspace={}",
            root.display()
        ),
        "--mount",
        &format!("type=bind,source={},target=/bind", source.display()),
        image,
        "true",
    ])
    .must();
}

#[rstest::rstest]
#[case::path(false)]
#[case::workspace_id(true)]
fn remove_reports_only_remaining_named_mounts(#[case] by_id: bool) {
    let temp = support::TempWorkspace::new().must();
    let root = temp.path().canonicalize().must();
    let id = workspace_id(&root);
    let owner = temp.create_dir("owner").must();
    let other_id = workspace_id(&owner);
    let image = format!("decune-remove-{id}");
    let candidate = format!("{image}-candidate");
    let foreign = format!("{image}-other");
    let unrelated = format!("{image}-unrelated");
    let user_volume = format!("{id:0>64}");
    let token = temp
        .create_dir(format!("runtime/decune/{id}.auth"))
        .must()
        .join("github-token");
    write_test_github_token(&token, "secret");
    let mut args = vec!["remove"];
    if by_id {
        args.extend(["--workspace-id", &id]);
    } else {
        args.push(root.to_str().must());
    }
    let result = std::panic::catch_unwind(|| {
        create_managed_volume(&root, &candidate).must();
        create_managed_volume(&owner, &foreign).must();
        docker_status(["volume", "create", &unrelated]).must();
        create_container_with_volume_mounts(&temp, &image, &user_volume, &foreign);
        let volume = AnonymousVolumeHolder::new(&image, "/image");
        let mount = AnonymousVolumeHolder::new(&image, "/anonymous");
        let preview = cancel_remove(
            decune_process()
                .env("XDG_RUNTIME_DIR", temp.path().join("runtime"))
                .env("XDG_STATE_HOME", temp.path().join("state"))
                .args(&args),
        );
        assert_volume_warning_after(&preview, &candidate);
        assert!(preview.contains(&id), "{preview}");
        assert_eq!(fs::read_to_string(token).must(), "secret");
        docker_status(["container", "inspect", &image]).must();
        docker_status(["volume", "inspect", &candidate]).must();
        assert!(!temp.path().join("state/decune/retained-volumes").exists());
        for name in [&user_volume, &foreign] {
            assert!(!preview.contains(name), "{preview}");
        }

        let output = isolated_decune(&temp)
            .args(args)
            .arg("--no-confirm")
            .assert()
            .success();
        let stderr = String::from_utf8_lossy(&output.get_output().stderr);
        assert!(!stderr.contains(VOLUME_WARNING), "{stderr}");
        for (name, reason) in [(&user_volume, "not managed"), (&foreign, other_id.as_str())] {
            let prefix = format!("Keeping Docker volume {name}:");
            assert_eq!(stderr.matches(&prefix).count(), 1, "{stderr}");
            assert!(
                stderr
                    .lines()
                    .any(|line| line.contains(&prefix) && line.contains(reason)),
                "{stderr}"
            );
        }
        assert_eq!(workspace_volumes(&root).must(), [mount.name.as_str()]);
        docker_status([
            "volume",
            "inspect",
            volume.name.as_str(),
            mount.name.as_str(),
            &user_volume,
            &foreign,
            &unrelated,
        ])
        .must();
        for name in [
            volume.name.as_str(),
            mount.name.as_str(),
            &unrelated,
            "private-bind-source",
            "/var/lib/docker/volumes/",
        ] {
            assert!(
                !preview.contains(name) && !stderr.contains(name),
                "{preview}\n{stderr}"
            );
        }
    });
    _ = docker_status(["rm", "--force", "--volumes", &image]);
    _ = docker_status([
        "volume",
        "rm",
        "--force",
        &candidate,
        &user_volume,
        &foreign,
        &unrelated,
    ]);
    _ = docker_status(["image", "rm", "--force", &image]);
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn remove_by_id_retries_in_use_volumes_without_state() {
    let temp = support::TempWorkspace::new().must();
    let root = temp.path().canonicalize().must();
    let id = workspace_id(&root);
    let running = format!("decune-{id}-running");
    let stopped = format!("decune-{id}-stopped");
    let free = format!("decune-{id}-unused");
    let state = temp
        .write_file(format!("state/decune/{id}/marker"), "")
        .must();
    let runtime = temp
        .write_file(format!("runtime/decune/{id}/marker"), "")
        .must();
    let remove = || {
        isolated_decune(&temp)
            .args(["remove", "--workspace-id", &id, "--no-confirm"])
            .assert()
            .success()
    };
    let result = std::panic::catch_unwind(|| {
        for name in [&running, &stopped, &free] {
            create_managed_volume(&root, name).must();
        }
        for name in [&running, &stopped] {
            docker_status([
                "create",
                "--name",
                name,
                "--volume",
                &format!("{name}:/data"),
                "alpine:3.20",
                "sleep",
                "infinity",
            ])
            .must();
        }
        docker_status(["start", &running, &stopped]).must();
        docker_status(["stop", "--time", "0", &stopped]).must();
        let result = remove();
        let warnings = String::from_utf8_lossy(&result.get_output().stderr);
        for name in [&running, &stopped] {
            assert!(
                warnings
                    .lines()
                    .any(|line| line.contains(name) && line.contains("in use")),
                "{warnings}"
            );
        }
        let mut volumes = workspace_volumes(&root).must();
        volumes.sort();
        assert_eq!(volumes, [running.as_str(), stopped.as_str()]);
        assert!(!state.exists());
        assert!(!runtime.exists());
        docker_status(["rm", "--force", &running, &stopped]).must();
        remove();
        assert_eq!(workspace_volumes(&root).must(), Vec::<String>::new());
    });
    _ = docker_status(["rm", "--force", &running, &stopped]);
    cleanup_workspace_volumes(&root).must();
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn workspace_id_matches_a_volume_without_state_or_containers() {
    let temp = support::TempWorkspace::new().unwrap();
    let root = temp.path().join("deleted");
    let id = workspace_id(&root);
    let volume = format!("decune-remove-volume-{id}");
    let run = |args: &[&str]| {
        isolated_decune(&temp)
            .args(args)
            .args(["--workspace-id", &id])
            .assert()
            .success();
    };

    create_managed_volume(&root, &volume).unwrap();
    let result = std::panic::catch_unwind(|| {
        run(&["down"]);
        assert_eq!(workspace_volumes(&root).unwrap(), [volume]);
        run(&["rm", "--no-confirm"]);
        assert_eq!(workspace_volumes(&root).unwrap(), Vec::<String>::new());
    });
    cleanup_workspace_volumes(&root).unwrap();
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn workspace_id_preserves_invalid_state_and_runtime_without_managed_resources() {
    let temp = support::TempWorkspace::new().unwrap();
    let id = "123456abcdef";
    let state = temp
        .write_file(format!("state/decune/{id}/state.toml"), "invalid toml")
        .unwrap();
    let token = temp
        .write_file(format!("runtime/decune/{id}.auth/github-token"), "keep")
        .unwrap();
    let fake_path = fake_docker_path(&temp, "cli/fake-bin/docker-empty-status.sh");

    for args in [&["down"][..], &["rm", "--no-confirm"]] {
        isolated_decune(&temp)
            .args(args)
            .args(["--workspace-id", id])
            .env("PATH", &fake_path)
            .assert()
            .code(1)
            .stderr(predicate::str::contains(
                "Ignoring invalid decune state file",
            ))
            .stderr(predicate::str::contains(
                "No decune-managed workspace environment found",
            ));
        assert_eq!(fs::read_to_string(&state).unwrap(), "invalid toml");
        assert_eq!(fs::read_to_string(&token).unwrap(), "keep");
    }
}

#[test]
fn workspace_id_uses_managed_containers_when_state_is_invalid() {
    let temp = support::TempWorkspace::new().unwrap();
    let id = "aaaaaaaaaaaa";
    let state = temp
        .write_file(format!("state/decune/{id}/state.toml"), "invalid toml")
        .unwrap();
    let fake_path = fake_docker_path(&temp, "cli/remove/owned-resources-and-images.sh");
    let log = temp.path().join("docker.log");
    let run = |args: &[&str]| {
        isolated_decune(&temp)
            .args(args)
            .args(["--workspace-id", id])
            .env("PATH", &fake_path)
            .env("DECUNE_FAKE_COMMAND_LOG", &log)
            .assert()
            .success()
            .stderr(predicate::str::contains(
                "Ignoring invalid decune state file",
            ));
        fs::read_to_string(&log).unwrap()
    };

    let stopped = run(&["down"]);
    assert!(
        stopped.contains("stop --time 10 standalone-id"),
        "{stopped}"
    );
    assert!(!stopped.contains("rm "), "{stopped}");
    assert!(state.exists());
    let removed = run(&["rm", "--no-confirm"]);
    assert!(
        removed.contains("rm --force --volumes standalone-id"),
        "{removed}"
    );
    assert!(!state.exists());
}

#[test]
fn workspace_id_uses_state_without_managed_containers_or_volumes() {
    let temp = support::TempWorkspace::new().unwrap();
    let id = "123456abcdef";
    let state = temp
        .write_fixture_template(
            format!("state/decune/{id}/state.toml"),
            "cli/remove/state-only.toml",
            &[
                ("__WORKSPACE__", "/deleted/state-workspace"),
                ("__PROJECT__", "state-owned"),
            ],
        )
        .unwrap();
    let fake_path = fake_docker_path(&temp, "cli/remove/owned-resources-and-images.sh");
    let log = temp.path().join("docker.log");
    let run = |args: &[&str]| {
        let result = isolated_decune(&temp)
            .args(args)
            .args(["--workspace-id", id])
            .env("PATH", &fake_path)
            .env("DECUNE_FAKE_COMMAND_LOG", &log)
            .assert()
            .success();
        (fs::read_to_string(&log).unwrap(), result)
    };

    let (stopped, _) = run(&["down"]);
    assert!(state.exists());
    assert!(!stopped.contains("stop "), "{stopped}");
    assert!(!stopped.contains("rm "), "{stopped}");
    let (removed, result) = run(&["rm", "--images", "--no-confirm"]);
    result.stderr(predicate::str::contains(
        "Keeping Docker volume state-volume: cannot verify whether it is external",
    ));
    assert!(!removed.contains("volume rm"), "{removed}");
    for action in [
        "network rm state-network",
        "image rm --no-prune --force decune/state-workspace-123456abcdef:statehash",
    ] {
        assert!(removed.contains(action), "{removed}");
    }
    assert!(!state.exists());
}

#[test]
fn unknown_workspace_id_leaves_runtime_data_alone() {
    let temp = support::TempWorkspace::new().unwrap();
    let id = "123456abcdef";
    let token = temp
        .write_file(format!("runtime/decune/{id}.auth/github-token"), "keep")
        .unwrap();
    let fake_path = fake_docker_path(&temp, "cli/fake-bin/docker-empty-status.sh");

    for args in [vec!["down"], vec!["rm", "--no-confirm"]] {
        isolated_decune(&temp)
            .args(args)
            .args(["--workspace-id", id])
            .env("PATH", &fake_path)
            .assert()
            .code(1)
            .stderr(predicate::str::contains(id));
        assert!(token.exists());
    }
}

fn write_test_github_token(path: &Path, contents: &str) {
    use std::os::unix::fs::PermissionsExt as _;

    fs::write(path, contents).must();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).must();
}

#[test]
fn down_removes_github_token_file_and_keeps_secret_directory_without_container() {
    let workspace = support::TempWorkspace::new().unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let path_roots = tempfile::tempdir().unwrap();
    let runtime_home = path_roots.path().join("runtime");
    let workspace_id = workspace_id(&workspace_root);
    let token_dir = runtime_home
        .join("decune")
        .join(format!("{workspace_id}.auth"));
    let token_file = token_dir.join("github-token");
    let marker_file = token_dir.join("marker");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    fs::create_dir_all(&token_dir).unwrap();
    write_test_github_token(&token_file, "github-test-secret\n");
    fs::write(&marker_file, "keep\n").unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .arg("down")
            .arg(&workspace_root)
            .env("XDG_RUNTIME_DIR", &runtime_home)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(
                "No dev container found for this workspace",
            ))
            .stderr(predicate::str::contains("github-test-secret").not());

        assert!(token_dir.is_dir());
        assert!(!token_file.exists());
        assert_eq!(fs::read_to_string(&marker_file).unwrap(), "keep\n");
    });

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn remove_no_confirm_removes_github_token_file_before_docker_access() {
    let workspace = support::TempWorkspace::new().unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let path_roots = tempfile::tempdir().unwrap();
    let runtime_home = path_roots.path().join("runtime");
    let workspace_id = workspace_id(&workspace_root);
    let token_dir = runtime_home
        .join("decune")
        .join(format!("{workspace_id}.auth"));
    let token_file = token_dir.join("github-token");
    let marker_file = token_dir.join("marker");
    let missing_docker_socket = path_roots.path().join("missing-docker.sock");

    fs::create_dir_all(&token_dir).unwrap();
    write_test_github_token(&token_file, "github-test-secret\n");
    fs::write(&marker_file, "keep\n").unwrap();

    decune()
        .args(["remove", "--no-confirm"])
        .arg(&workspace_root)
        .env("XDG_RUNTIME_DIR", &runtime_home)
        .env(
            "DOCKER_HOST",
            format!("unix://{}", missing_docker_socket.display()),
        )
        .assert()
        .failure()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("github-test-secret").not());

    assert!(token_dir.is_dir());
    assert!(!token_file.exists());
    assert_eq!(fs::read_to_string(&marker_file).unwrap(), "keep\n");
}

#[test]
fn remove_without_no_confirm_fails_non_interactive_before_docker_and_state_cleanup() {
    let workspace = support::TempWorkspace::new().unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let path_roots = tempfile::tempdir().unwrap();
    let state_home = path_roots.path().join("state");
    let runtime_home = path_roots.path().join("runtime");
    let workspace_id = workspace_id(&workspace_root);
    let state_dir = state_home.join("decune").join(&workspace_id);
    let runtime_dir = runtime_home.join("decune").join(&workspace_id);
    let token_dir = runtime_dir.with_extension("auth");
    fs::create_dir_all(&runtime_dir).unwrap();
    let token_file = token_dir.join("github-token");
    let missing_docker_socket = path_roots.path().join("missing-docker.sock");

    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(&token_dir).unwrap();
    fs::write(state_dir.join("state.toml"), "version = 1\n").unwrap();
    fs::write(runtime_dir.join("socket"), "").unwrap();
    write_test_github_token(&token_file, "github-test-secret\n");

    decune()
        .arg("remove")
        .arg(&workspace_root)
        .env("XDG_STATE_HOME", &state_home)
        .env("XDG_RUNTIME_DIR", &runtime_home)
        .env(
            "DOCKER_HOST",
            format!("unix://{}", missing_docker_socket.display()),
        )
        .assert()
        .failure()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains(
            "Cannot confirm remove in a non-interactive terminal",
        ))
        .stderr(predicate::str::contains("github-test-secret").not());

    assert!(state_dir.is_dir());
    assert!(runtime_dir.is_dir());
    assert!(token_file.is_file());
}

#[test]
fn remove_without_no_confirm_fails_non_interactive_without_removing_managed_volume() {
    let workspace = support::TempWorkspace::new().unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let workspace_id = workspace_id(&workspace_root);
    let volume_name = format!("decune-remove-non-tty-{workspace_id}");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_volumes(&workspace_root).unwrap();
        create_managed_volume(&workspace_root, &volume_name).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .arg("remove")
            .arg(&workspace_root)
            .assert()
            .failure()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(
                "Cannot confirm remove in a non-interactive terminal",
            ));

        runtime.block_on(async {
            let volumes = workspace_volumes(&workspace_root).unwrap();
            assert_eq!(volumes, vec![volume_name.clone()]);
        });
    });

    runtime.block_on(async {
        cleanup_workspace_volumes(&workspace_root).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn remove_without_no_confirm_fails_non_interactive_without_removing_managed_container() {
    let workspace = support::TempWorkspace::new().unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        runtime.block_on(async {
            create_term_marker_container(&workspace_root).unwrap();
        });

        decune()
            .arg("remove")
            .arg(&workspace_root)
            .assert()
            .failure()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(
                "Cannot confirm remove in a non-interactive terminal",
            ));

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
fn remove_no_confirm_stops_running_container_before_removal() {
    let workspace = support::TempWorkspace::new().unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let marker = workspace_root.join("term-marker");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        runtime.block_on(async {
            create_term_marker_container(&workspace_root).unwrap();
        });

        decune()
            .args(["remove", "--no-confirm"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Removed dev container resources"));

        assert_eq!(fs::read_to_string(&marker).unwrap(), "term\n");

        runtime.block_on(async {
            let containers = workspace_containers(&workspace_root).unwrap();
            assert!(containers.is_empty());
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
fn remove_no_confirm_removes_state_and_runtime_directories() {
    let workspace = support::TempWorkspace::new().unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let path_roots = tempfile::tempdir().unwrap();
    let state_home = path_roots.path().join("state");
    let runtime_home = path_roots.path().join("runtime");
    let workspace_id = workspace_id(&workspace_root);
    let state_dir = state_home.join("decune").join(&workspace_id);
    let runtime_dir = runtime_home.join("decune").join(&workspace_id);
    let port_status_dir = runtime_home
        .join("decune")
        .join(format!("{workspace_id}-ports"));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(&runtime_dir).unwrap();
    fs::create_dir_all(&port_status_dir).unwrap();
    fs::write(state_dir.join("state.toml"), "version = 1\n").unwrap();
    fs::write(runtime_dir.join("socket"), "").unwrap();
    fs::write(port_status_dir.join("forward-status-stale.json"), "{}").unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .args(["remove", "--no-confirm"])
            .arg(&workspace_root)
            .env("XDG_STATE_HOME", &state_home)
            .env("XDG_RUNTIME_DIR", &runtime_home)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Removed dev container resources"));

        assert!(!state_dir.exists());
        assert!(!runtime_dir.exists());
        assert!(!port_status_dir.exists());
    });

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
    });

    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn remove_images_removes_workspace_images_only_when_requested() {
    let workspace = support::TempWorkspace::new().unwrap();
    let workspace_root = workspace.path().canonicalize().unwrap();
    let image_repository = workspace_image_repository(&workspace_root);
    let image_tag = format!("{image_repository}:remove-test");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        cleanup_workspace_containers(&workspace_root).unwrap();
        cleanup_workspace_images(&workspace_root).unwrap();
        create_workspace_image_tag(&workspace_root, "remove-test").unwrap();
    });

    let result = std::panic::catch_unwind(|| {
        decune()
            .args(["remove", "--no-confirm"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Removed dev container resources"));

        runtime.block_on(async {
            let images = workspace_images(&workspace_root).unwrap();
            assert_eq!(images, vec![image_tag.clone()]);
        });

        decune()
            .args(["remove", "--no-confirm", "--images"])
            .arg(&workspace_root)
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("Removed dev container resources"));

        runtime.block_on(async {
            let images = workspace_images(&workspace_root).unwrap();
            assert_eq!(images, Vec::<String>::new());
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
fn remove_all_workspaces_warns_once_for_multiple_volumes_and_skips_retained_volumes() {
    let temp = support::TempWorkspace::new().must();
    let docker = fake_docker_path(&temp, "cli/status/volumes-only.sh");
    let preview = || {
        cancel_remove(
            decune_process()
                .env("PATH", &docker)
                .env("XDG_STATE_HOME", temp.path().join("state"))
                .args(["remove", "--all-workspaces"]),
        )
    };
    let both = preview();
    assert!(both.contains("named volumes to remove: cache"), "{both}");
    assert_volume_warning_after(&both, "named volumes to remove: data");

    for (id, name) in [("aaaaaaaaaaaa", "cache"), ("bbbbbbbbbbbb", "data")] {
        temp.write_file(
            format!("state/decune/retained-volumes/{id}.json"),
            format!(r#"["{name}"]"#),
        )
        .must();
    }
    let retained = preview();
    assert_eq!(
        retained.matches("named volumes to remove: none").count(),
        2,
        "{retained}"
    );
    assert!(!retained.contains(VOLUME_WARNING), "{retained}");
}

#[test]
fn remove_all_workspaces_previews_only_candidates_before_cancellation() {
    let temp = support::TempWorkspace::new().must();
    let log = temp.path().join("docker.log");
    let docker = fake_docker_path(&temp, "cli/remove/owned-resources-and-images.sh");
    let state = temp
        .write_fixture_template(
            "state/decune/bbbbbbbbbbbb/state.toml",
            "cli/remove/state-only.toml",
            &[
                ("__WORKSPACE__", "/work/compose-one"),
                ("__PROJECT__", "compose-owned"),
            ],
        )
        .must();
    let before = fs::read(&state).must();
    let token = temp
        .write_file("runtime/decune/aaaaaaaaaaaa.auth/github-token", "secret")
        .must();
    let preview = cancel_remove(
        decune_process()
            .env("PATH", docker)
            .env("DECUNE_FAKE_COMMAND_LOG", &log)
            .env("XDG_STATE_HOME", temp.path().join("state"))
            .env("XDG_RUNTIME_DIR", temp.path().join("runtime"))
            .args(["remove", "--all-workspaces"]),
    );
    let (first, second) = preview.split_once("bbbbbbbbbbbb").must_msg(&preview);
    assert_volume_warning_after(&preview, "named volumes to remove: none");
    assert!(
        first.contains("aaaaaaaaaaaa") && first.contains("standalone-volume"),
        "{preview}"
    );
    assert!(
        first.contains("volumes=1") && second.contains("volumes=0"),
        "{preview}"
    );
    assert!(
        !preview.contains("shared-volume") && !preview.contains("compose-volume"),
        "{preview}"
    );
    assert_eq!(fs::read(&state).must(), before);
    assert_eq!(fs::read_to_string(token).must(), "secret");
    assert!(!temp.path().join("state/decune/retained-volumes").exists());
    let commands = fs::read_to_string(log).must();
    assert!(
        commands.lines().all(|line| line.starts_with("ps ")
            || line.starts_with("container inspect ")
            || line.starts_with("volume ls ")
            || line.starts_with("volume inspect ")),
        "{commands}"
    );
}

#[test]
fn remove_all_workspaces_no_targets_succeeds_without_confirmation() {
    let temp = support::TempWorkspace::new().unwrap();
    let state_home = temp.path().join("state");
    let runtime_home = temp.path().join("runtime");
    let command_log = temp.path().join("docker.log");
    fs::create_dir_all(&state_home).unwrap();
    fs::create_dir_all(&runtime_home).unwrap();
    let fake_path = fake_docker_path(&temp, "cli/remove/all-workspaces-no-targets.sh");

    decune()
        .env("PATH", &fake_path)
        .env("DECUNE_FAKE_COMMAND_LOG", &command_log)
        .env("XDG_STATE_HOME", &state_home)
        .env("XDG_RUNTIME_DIR", &runtime_home)
        .args(["remove", "--all-workspaces"])
        .assert()
        .success()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains(
            "No decune-managed workspace environments found",
        ));
}

#[test]
fn remove_all_workspaces_ignores_invalid_workspace_id_labels() {
    let temp = support::TempWorkspace::new().unwrap();
    let state_home = temp.path().join("state");
    let runtime_home = temp.path().join("runtime");
    let victim_state_dir = state_home.join("victim");
    let victim_runtime_dir = runtime_home.join("victim");
    let command_log = temp.path().join("docker.log");
    fs::create_dir_all(&victim_state_dir).unwrap();
    fs::create_dir_all(&victim_runtime_dir).unwrap();
    fs::write(victim_state_dir.join("marker"), "keep\n").unwrap();
    fs::write(victim_runtime_dir.join("marker"), "keep\n").unwrap();
    let fake_path = fake_docker_path(&temp, "cli/remove/invalid-workspace-id-labels.sh");

    decune()
        .env("PATH", &fake_path)
        .env("DECUNE_FAKE_COMMAND_LOG", &command_log)
        .env("XDG_STATE_HOME", &state_home)
        .env("XDG_RUNTIME_DIR", &runtime_home)
        .args(["remove", "--all-workspaces", "--no-confirm"])
        .assert()
        .success()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains(
            "No decune-managed workspace environments found",
        ));

    assert_eq!(
        fs::read_to_string(victim_state_dir.join("marker")).unwrap(),
        "keep\n"
    );
    assert_eq!(
        fs::read_to_string(victim_runtime_dir.join("marker")).unwrap(),
        "keep\n"
    );
    let commands = fs::read_to_string(command_log).unwrap();
    assert!(!commands.contains("rm --force --volumes invalid-container"));
    assert!(!commands.contains("volume rm --force invalid-volume"));
}

#[test]
fn remove_all_workspaces_ignores_invalid_state_directory_workspace_ids() {
    let temp = support::TempWorkspace::new().unwrap();
    let state_home = temp.path().join("state");
    let runtime_home = temp.path().join("runtime");
    let invalid_workspace_id = "not-a-workspace";
    let invalid_state_dir = state_home.join("decune").join(invalid_workspace_id);
    let invalid_runtime_dir = runtime_home.join("decune").join(invalid_workspace_id);
    let state_workspace = temp.path().join("state-workspace");
    let command_log = temp.path().join("docker.log");
    fs::create_dir_all(&invalid_state_dir).unwrap();
    fs::create_dir_all(&invalid_runtime_dir).unwrap();
    fs::create_dir_all(&state_workspace).unwrap();
    fs::write(invalid_state_dir.join("marker"), "keep\n").unwrap();
    fs::write(invalid_runtime_dir.join("marker"), "keep\n").unwrap();
    fs::write(
        invalid_state_dir.join("state.toml"),
        format!(
            r#"version = 1
workspace = "{}"
container_id = "state-container"
image = "decune/state-workspace-not-a-workspace:statehash"
config_hash = "statehash"
compose_project_name = "user-owned"
created_at = "unix:1"
last_started_at = "unix:1"
"#,
            state_workspace.display()
        ),
    )
    .unwrap();
    let fake_path = fake_docker_path(&temp, "cli/remove/invalid-state-directory-workspace-ids.sh");

    decune()
        .env("PATH", &fake_path)
        .env("DECUNE_FAKE_COMMAND_LOG", &command_log)
        .env("XDG_STATE_HOME", &state_home)
        .env("XDG_RUNTIME_DIR", &runtime_home)
        .args(["remove", "--all-workspaces", "--no-confirm"])
        .assert()
        .success()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains(
            "No decune-managed workspace environments found",
        ));

    assert_eq!(
        fs::read_to_string(invalid_state_dir.join("marker")).unwrap(),
        "keep\n"
    );
    assert_eq!(
        fs::read_to_string(invalid_runtime_dir.join("marker")).unwrap(),
        "keep\n"
    );
    let commands = fs::read_to_string(command_log).unwrap();
    assert!(!commands.contains("user-owned"), "{commands}");
}

fn remove_all_with_volume_references(temp: &support::TempWorkspace, log: &Path) -> TestCommand {
    let mut command = isolated_decune(temp);
    command
        .env(
            "PATH",
            fake_docker_path(temp, "cli/remove/volume-references.sh"),
        )
        .env("DECUNE_FAKE_COMMAND_LOG", log)
        .args(["remove", "--all-workspaces", "--no-confirm"]);
    command
}

#[test]
fn remove_all_workspaces_releases_target_references_and_reports_volume_errors() {
    let temp = support::TempWorkspace::new().must();
    let log = temp.path().join("docker.log");
    let run = || remove_all_with_volume_references(&temp, &log);
    let success = run()
        .assert()
        .success()
        .stderr(
            predicate::str::contains("Keeping Docker volume busy:")
                .and(predicate::str::contains("in use")),
        )
        .stderr(predicate::str::contains("Removed Docker volume: shared"));
    let stderr = String::from_utf8_lossy(&success.get_output().stderr);
    assert_eq!(
        stderr.matches("Keeping Docker volume busy:").count(),
        1,
        "{stderr}"
    );
    assert!(
        !stderr.contains("Keeping Docker volume shared:"),
        "{stderr}"
    );
    assert!(
        stderr.find("Removed Docker volume: shared").must()
            < stderr.find("Keeping Docker volume busy:").must(),
        "{stderr}"
    );
    let commands = fs::read_to_string(&log).must();
    assert!(commands.contains("volume rm --force shared"), "{commands}");
    for error in [
        "Error response from daemon: remove shared: volume driver not found",
        "Error response from daemon: remove other: volume is in use - [outside]",
        "Error response from daemon: remove shared: volume is in use - [outside]\npermission denied",
    ] {
        fs::write(&log, "").must();
        run()
            .env("DECUNE_FAKE_VOLUME_ERROR", error)
            .assert()
            .code(1)
            .stderr(predicate::str::contains(
                "Failed to remove Docker volume: shared",
            ))
            .stderr(predicate::str::contains(error));
    }
}

#[rstest::rstest]
#[case::unmanaged("null", Some("not managed by decune"))]
#[case::management_removed(
    r#"{"decune.managed":"false","decune.workspace_id":"aaaaaaaaaaaa"}"#,
    Some("not managed by decune")
)]
#[case::other_owner(
    r#"{"decune.managed":"true","decune.workspace_id":"bbbbbbbbbbbb"}"#,
    Some("bbbbbbbbbbbb")
)]
#[case::anonymous(
    r#"{"decune.managed":"true","decune.workspace_id":"aaaaaaaaaaaa","com.docker.volume.anonymous":""}"#,
    None
)]
fn remove_all_workspaces_keeps_replaced_volume(#[case] labels: &str, #[case] reason: Option<&str>) {
    let temp = support::TempWorkspace::new().must();
    let log = temp.path().join("docker.log");
    let result = remove_all_with_volume_references(&temp, &log)
        .env("DECUNE_FAKE_SHARED_LABELS", labels)
        .assert()
        .success();
    let commands = fs::read_to_string(log).must();
    assert!(!commands.contains("volume rm --force shared"), "{commands}");
    let stderr = String::from_utf8_lossy(&result.get_output().stderr);
    if let Some(reason) = reason {
        let kept = stderr
            .lines()
            .find(|line| line.contains("Keeping Docker volume shared:"));
        assert!(kept.is_some_and(|line| line.contains(reason)), "{stderr}");
    } else {
        assert!(!stderr.contains("shared"), "{stderr}");
    }
}

#[rstest::rstest]
#[case::gone("Error: No such volume: shared", 0)]
#[case::unavailable("volume store unavailable", 1)]
fn remove_all_workspaces_handles_volume_inspect_failure(#[case] error: &str, #[case] code: i32) {
    let temp = support::TempWorkspace::new().must();
    let log = temp.path().join("docker.log");
    let result = remove_all_with_volume_references(&temp, &log)
        .env("DECUNE_FAKE_INSPECT_ERROR", error)
        .assert()
        .code(code);
    if code == 0 {
        result.stderr(predicate::str::contains("shared").not());
    } else {
        result
            .stderr(predicate::str::contains("inspect Docker volume: shared"))
            .stderr(predicate::str::contains(error));
    }
    let commands = fs::read_to_string(log).must();
    assert!(!commands.contains("volume rm --force shared"), "{commands}");
}

#[test]
fn remove_all_workspaces_keeps_only_the_busy_projects_state() {
    let temp = support::TempWorkspace::new().must();
    let mut states = Vec::new();
    for (id, project) in [
        ("123456abcdef", "state-owned"),
        ("bbbbbbbbbbbb", "compose-owned"),
    ] {
        states.push(
            temp.write_fixture_template(
                format!("state/decune/{id}/state.toml"),
                "cli/remove/state-only.toml",
                &[
                    ("__WORKSPACE__", "/deleted/workspace"),
                    ("__PROJECT__", project),
                ],
            )
            .must(),
        );
    }
    let runtime = temp
        .write_file("runtime/decune/123456abcdef/marker", "")
        .must();
    isolated_decune(&temp)
        .env(
            "PATH",
            fake_docker_path(&temp, "cli/remove/owned-resources-and-images.sh"),
        )
        .env("DECUNE_FAKE_COMMAND_LOG", temp.path().join("docker.log"))
        .env("DECUNE_FAKE_VOLUME_HOLDER", "1")
        .args(["remove", "--all-workspaces", "--no-confirm"])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "Keeping Docker volume state-volume: volume is in use",
        ));
    assert!(states[0].exists());
    assert!(!states[1].exists());
    assert!(!runtime.exists());
}

#[test]
fn remove_all_workspaces_no_confirm_removes_owned_resources_and_images() {
    let temp = support::TempWorkspace::new().unwrap();
    let state_home = temp.path().join("state");
    let runtime_home = temp.path().join("runtime");
    let command_log = temp.path().join("docker.log");
    let state_workspace = temp.path().join("state-workspace");
    let state_workspace_id = "123456abcdef";
    let state_dir = state_home.join("decune").join(state_workspace_id);
    let runtime_dir = runtime_home.join("decune").join(state_workspace_id);
    fs::create_dir_all(&runtime_dir).unwrap();
    fs::create_dir_all(&state_workspace).unwrap();
    temp.write_fixture_template(
        format!("state/decune/{state_workspace_id}/state.toml"),
        "cli/remove/state-only.toml",
        &[
            ("__WORKSPACE__", state_workspace.to_str().unwrap()),
            ("__PROJECT__", "state-owned"),
        ],
    )
    .unwrap();
    let fake_path = fake_docker_path(&temp, "cli/remove/owned-resources-and-images.sh");

    decune()
        .env("PATH", &fake_path)
        .env("DECUNE_FAKE_COMMAND_LOG", &command_log)
        .env("DECUNE_FAKE_SHARED_NETWORK", "1")
        .env("XDG_STATE_HOME", &state_home)
        .env("XDG_RUNTIME_DIR", &runtime_home)
        .args(["rm", "--all-workspaces", "--no-confirm", "--images"])
        .assert()
        .success()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains(VOLUME_WARNING).not())
        .stderr(predicate::str::contains(
            "Keeping Docker volume compose-volume:",
        ))
        .stderr(predicate::str::contains(
            "Keeping Docker volume shared-volume:",
        ))
        .stderr(predicate::str::contains(
            "Keeping Docker volume state-volume:",
        ))
        .stderr(predicate::str::contains("external"))
        .stderr(predicate::str::contains(
            "Removed all decune-managed workspace environments",
        ));

    let commands = fs::read_to_string(command_log).unwrap();
    assert!(
        commands.contains("rm --force --volumes standalone-id"),
        "{commands}"
    );
    assert!(
        commands.contains("rm --force --volumes compose-primary-id"),
        "{commands}"
    );
    assert!(
        commands.contains("rm --force --volumes compose-sidecar-id"),
        "{commands}"
    );
    assert_eq!(
        commands
            .lines()
            .filter(|line| line.starts_with("volume rm"))
            .collect::<Vec<_>>(),
        ["volume rm --force standalone-volume"]
    );
    assert!(
        commands.contains("network rm compose-network"),
        "{commands}"
    );
    assert!(
        commands.contains("image rm --no-prune --force decune/standalone-one-aaaaaaaaaaaa:hash1"),
        "{commands}"
    );
    assert!(
        commands.contains("image rm --no-prune --force decune/compose-one-bbbbbbbbbbbb:hash2"),
        "{commands}"
    );
    assert!(
        commands
            .contains("image rm --no-prune --force decune/state-workspace-123456abcdef:statehash"),
        "{commands}"
    );
    assert!(!commands.contains("user-owned"), "{commands}");
    assert!(!commands.contains("--rmi"), "{commands}");
    assert!(!state_dir.exists());
    assert!(!runtime_dir.exists());
}

#[test]
fn remove_all_workspaces_keeps_shared_volume_after_network_failure() {
    let temp = support::TempWorkspace::new().unwrap();
    let fake_path = fake_docker_path(&temp, "cli/remove/owned-resources-and-images.sh");
    let log = temp.path().join("docker.log");
    let state = temp
        .write_fixture_template(
            "state/decune/bbbbbbbbbbbb/state.toml",
            "cli/remove/state-only.toml",
            &[
                ("__WORKSPACE__", "/work/compose-one"),
                ("__PROJECT__", "compose-owned"),
            ],
        )
        .unwrap();
    let run = || {
        let mut command = isolated_decune(&temp);
        command
            .env("PATH", &fake_path)
            .env("DECUNE_FAKE_COMMAND_LOG", &log)
            .args(["rm", "--all-workspaces", "--no-confirm"]);
        command
    };
    run()
        .env("DECUNE_FAKE_NETWORK_FAILURE", "1")
        .assert()
        .failure()
        .stderr(predicate::str::contains("Failed to remove Docker network"));
    assert!(state.exists());
    assert!(
        fs::read_to_string(&log)
            .unwrap()
            .contains("rm --force --volumes compose-sidecar-id")
    );
    let retry = run().assert().success();
    let commands = fs::read_to_string(&log).unwrap();
    assert!(
        !commands.contains("volume rm --force shared-volume"),
        "{commands}"
    );
    assert!(
        commands.contains("volume rm --force standalone-volume"),
        "{commands}"
    );
    assert_eq!(
        commands
            .lines()
            .filter(|line| *line == "network rm compose-network")
            .count(),
        2,
        "{commands}"
    );
    retry.stderr(predicate::str::contains(
        "Keeping Docker volume shared-volume:",
    ));
    assert!(!state.exists());
}

#[rstest::rstest]
#[case::success(false, false)]
#[case::network_failure(true, false)]
#[case::previously_retained(false, true)]
fn remove_keeps_shared_volume_when_owner_is_removed_separately(
    #[case] network_failure: bool,
    #[case] previously_retained: bool,
) {
    let temp = support::TempWorkspace::new().unwrap();
    if previously_retained {
        temp.write_file(
            "state/decune/retained-volumes/aaaaaaaaaaaa.json",
            r#"["standalone-volume"]"#,
        )
        .unwrap();
    }
    let fake_path = fake_docker_path(&temp, "cli/remove/owned-resources-and-images.sh");
    let log = temp.path().join("docker.log");
    let remove = |id: &str| {
        let mut command = isolated_decune(&temp);
        command
            .env("PATH", &fake_path)
            .env("DECUNE_FAKE_COMMAND_LOG", &log)
            .args(["remove", "--workspace-id", id, "--no-confirm"]);
        command
    };
    let mut borrower = remove("bbbbbbbbbbbb");
    if network_failure {
        borrower
            .env("DECUNE_FAKE_NETWORK_FAILURE", "1")
            .assert()
            .failure()
            .stderr(predicate::str::contains("Failed to remove Docker network"));
    } else {
        borrower.assert().success();
    }
    let commands = fs::read_to_string(&log).unwrap();
    assert!(commands.contains("rm --force --volumes compose-sidecar-id"));
    assert!(!commands.contains("volume rm"), "{commands}");

    remove("aaaaaaaaaaaa")
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "Keeping Docker volume shared-volume:",
        ));
    let commands = fs::read_to_string(log).unwrap();
    assert!(
        !commands.contains("volume rm --force shared-volume"),
        "{commands}"
    );
    assert_eq!(
        commands.contains("volume rm --force standalone-volume"),
        !previously_retained,
        "{commands}"
    );
}

#[rstest::rstest]
#[case::all(&["--all-workspaces"])]
#[case::borrower(&["--workspace-id", "bbbbbbbbbbbb"])]
fn remove_rejects_invalid_retention_data_before_teardown(#[case] target: &[&str]) {
    let temp = support::TempWorkspace::new().unwrap();
    let fake_path = fake_docker_path(&temp, "cli/remove/owned-resources-and-images.sh");
    let log = temp.path().join("docker.log");
    let record = temp
        .write_file("state/decune/retained-volumes/aaaaaaaaaaaa.json", "[")
        .unwrap();
    isolated_decune(&temp)
        .env("PATH", &fake_path)
        .env("DECUNE_FAKE_COMMAND_LOG", &log)
        .args(["rm", "--no-confirm"])
        .args(target)
        .assert()
        .failure()
        .stderr(predicate::str::contains("Invalid retained volumes file"))
        .stderr(predicate::str::contains(record.to_string_lossy().as_ref()));
    let commands = fs::read_to_string(log).unwrap();
    assert!(!commands.contains("rm "), "{commands}");
    assert!(!commands.contains("stop "), "{commands}");
}
