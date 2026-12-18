use anyhow::{Context, Result, ensure};

mod attach;
mod build;
mod exec_context;
mod exec_target;
pub(crate) mod existing;
mod forwarding;
mod lifecycle;
mod metadata;
mod mounts;
mod plan;
mod shell;
mod start;
mod types;
mod uid_gid;

use crate::{
    config::resolved::{ResolvedDevcontainerSource, ResolvedShutdownAction},
    docker::{client::DockerClient, container::stop_container, user::resolve_remote_user},
    host::{
        container_cli::reconcile_container_cli_symlink,
        credentials::{GithubCliJoin, GithubCliRelease, GithubCliSession, lock_workspace},
    },
    runtime::compose_cli::{ComposeLifecyclePlan, ComposeStopOptions, DockerComposeCli},
    state,
    workspace::Workspace,
};
use attach::attach_shell;
use exec_context::exec_context_for_up;
use forwarding::{start_forwarding_for_up, stop_forwarding, warn_about_detached_forwarding};
use lifecycle::{
    HostDaemonGuard, HostDaemonSessionMode, prepare_up_lifecycle, report_up_success,
    run_attach_lifecycle_for_up, run_container_start_lifecycle_for_up, start_host_daemon_for_up,
};
use start::{Startup, ensure_container_started};

pub(in crate::up) use mounts::{
    WorkspaceLocationValidation, resolve_workspace_location, static_mount_variable_context,
    workspace_mount_plan_from_resolved,
};
pub(crate) use mounts::{mount_hash_inputs, mount_variable_context};
pub(crate) use plan::{
    build_preliminary_up_plan_with_forwarding_resolution,
    build_read_only_up_plan_with_forwarding_resolution,
};
pub(crate) use shell::clamp_exit_code;
pub(crate) use types::{
    ExistingContainerDecision, ForwardingResolution, MountResolution, UpBuildOptions,
    UpConfigOptions, UpContainerSummary, UpMountSummary, UpOptions, UpOutcome, UpPlan,
    UpPlanResolution, UpReuseOptions, WorkspaceLocation,
};
pub(in crate::up) use uid_gid::static_uid_gid_sync_hash_input;

const SHUTDOWN_STOP_TIMEOUT_SECONDS: i32 = 10;

pub(crate) async fn run_detached_up(options: UpOptions) -> Result<UpOutcome> {
    let start_time = std::time::Instant::now();
    let workspace = Workspace::resolve(&options.workspace)?;
    let _workspace_lock = lock_workspace(workspace.root()).await?;
    let started = match Box::pin(ensure_container_started(
        workspace,
        options,
        ForwardingResolution::IgnoreDetached,
    ))
    .await?
    {
        Startup::Current(started) => started,
        Startup::Recorded(recorded) => return Ok(recorded.outcome),
    };
    warn_about_detached_forwarding(&started.plan);
    let session = UpSession::start(
        &started.client,
        &started.workspace,
        &started.plan,
        &started.outcome,
        HostDaemonSessionMode::Detached,
    )
    .await?;
    let result = async {
        reconcile_container_cli_symlink(
            started.client.cli(),
            &started.outcome.container_name,
            started.plan.config.session.container_cli,
        )
        .await;
        let lifecycle = prepare_up_lifecycle(&started, session.github.as_ref()).await?;
        run_container_start_lifecycle_for_up(&started, &lifecycle).await?;
        let exec_context = exec_context_for_up(&started, &lifecycle).await?;
        mark_started_workspace_used(&started, exec_context)
    }
    .await;
    finish_up(result, session.finish().await)?;
    report_up_success(&started, start_time.elapsed());
    Ok(started.outcome)
}

pub(crate) async fn run_attached_up(options: UpOptions) -> Result<i32> {
    let start_time = std::time::Instant::now();
    let workspace = Workspace::resolve(&options.workspace)?;
    let workspace_lock = lock_workspace(workspace.root()).await?;
    let started = match Box::pin(ensure_container_started(
        workspace.clone(),
        options,
        ForwardingResolution::Resolve,
    ))
    .await?
    {
        Startup::Current(started) => started,
        Startup::Recorded(recorded) => {
            return recorded.attach(workspace_lock).await.map(clamp_exit_code);
        }
    };
    let session = UpSession::start(
        &started.client,
        &started.workspace,
        &started.plan,
        &started.outcome,
        HostDaemonSessionMode::Attached,
    )
    .await?;
    let setup = async {
        reconcile_container_cli_symlink(
            started.client.cli(),
            &started.outcome.container_name,
            started.plan.config.session.container_cli,
        )
        .await;
        let lifecycle = prepare_up_lifecycle(&started, session.github.as_ref()).await?;
        run_container_start_lifecycle_for_up(&started, &lifecycle).await?;
        let forwarding = start_forwarding_for_up(&started).await?;
        Ok((lifecycle, forwarding))
    }
    .await;
    let (lifecycle, forwarding) = match setup {
        Ok(prepared) => prepared,
        Err(error) => {
            return finish_up(Err(error), session.finish().await).map(|(code, _)| code);
        }
    };
    let ready = async {
        run_attach_lifecycle_for_up(&lifecycle).await?;
        let exec_context = exec_context_for_up(&started, &lifecycle).await?;
        mark_started_workspace_used(&started, exec_context)
    }
    .await;
    drop(workspace_lock);
    let attach_result = match ready {
        Ok(()) => {
            report_up_success(&started, start_time.elapsed());
            attach_shell(
                &started.client,
                &started.workspace,
                &started.plan,
                &started.outcome.container_name,
                session.github.as_ref(),
            )
            .await
        }
        Err(error) => Err(error),
    };
    stop_forwarding(forwarding).await;
    let _workspace_lock = lock_workspace(started.workspace.root()).await?;
    let attach_result = attach_result.and_then(|code| {
        if let Some(github) = &session.github
            && started.plan.config.devcontainer.shutdown_action != ResolvedShutdownAction::None
        {
            github.request_shutdown(&started.outcome.container_id)?;
        }
        Ok(code)
    });
    let (exit_code, release) = finish_up(attach_result, session.finish().await)?;
    if !matches!(release, GithubCliRelease::Shared) {
        apply_shutdown_action_after_attached_up(&started).await?;
        if let GithubCliRelease::DeferredShutdown(pending) = release {
            pending.complete()?;
        }
    }
    Ok(shell::clamp_exit_code(exit_code))
}

struct UpSession<'a> {
    client: &'a DockerClient,
    runtime_dir: &'a std::path::Path,
    container: &'a str,
    daemon: HostDaemonGuard,
    github: Option<GithubCliSession>,
}

impl<'a> UpSession<'a> {
    async fn start(
        client: &'a DockerClient,
        workspace: &'a Workspace,
        plan: &UpPlan,
        outcome: &'a UpOutcome,
        mode: HostDaemonSessionMode,
    ) -> Result<Self> {
        let target = exec_target::resolve_up_exec_target(plan, &outcome.container_name).await?;
        let user = resolve_remote_user(
            client,
            &target.id,
            &plan.effective_users,
            &plan.uid_gid_sync_plan,
        )
        .await?;
        let runtime_dir = workspace.paths().runtime_dir();
        let container = &outcome.container_id;
        let github = if plan.config.host.github_cli {
            Some(GithubCliSession::start(client, runtime_dir, container, &user).await?)
        } else {
            None
        };
        match start_host_daemon_for_up(workspace, plan, &user, mode).await {
            Ok(daemon) => Ok(Self {
                client,
                runtime_dir,
                container,
                daemon,
                github,
            }),
            Err(error) => {
                let cleanup = finish_github_session(client, runtime_dir, container, github).await;
                finish_up(Err(error), cleanup).map(|(session, _)| session)
            }
        }
    }

    async fn finish(self) -> Result<GithubCliRelease> {
        let stopped = self.daemon.stop().await;
        let cleanup =
            finish_github_session(self.client, self.runtime_dir, self.container, self.github).await;
        finish_up(stopped, cleanup).map(|((), release)| release)
    }
}

async fn finish_github_session(
    client: &DockerClient,
    runtime_dir: &std::path::Path,
    container: &str,
    github: Option<GithubCliSession>,
) -> Result<GithubCliRelease> {
    let Some(github) = github else {
        return Ok(GithubCliRelease::Idle);
    };
    github.finish(client, runtime_dir, container).await
}

pub async fn join_github_session(
    client: &DockerClient,
    workspace: &Workspace,
    container: &str,
) -> Result<Option<GithubCliSession>> {
    match GithubCliSession::join_active(client, workspace.paths().runtime_dir(), container).await? {
        GithubCliJoin::Inactive => Ok(None),
        GithubCliJoin::Active(session) => Ok(Some(session)),
        GithubCliJoin::DeferredShutdown(pending) => {
            apply_deferred_shutdown(client, workspace, container).await?;
            pending.complete()?;
            anyhow::bail!(
                "Completed deferred shutdown for container {container}. Run decune up to start it again."
            )
        }
    }
}

pub(crate) async fn finish_joined_session(
    client: &DockerClient,
    workspace: &Workspace,
    container: &str,
    github: Option<GithubCliSession>,
) -> Result<()> {
    let Some(session) = github else {
        return Ok(());
    };
    let _workspace_lock = lock_workspace(workspace.root()).await?;
    if let GithubCliRelease::DeferredShutdown(pending) = session
        .finish(client, workspace.paths().runtime_dir(), container)
        .await?
    {
        apply_deferred_shutdown(client, workspace, container).await?;
        pending.complete()?;
    }
    Ok(())
}

async fn apply_deferred_shutdown(
    client: &DockerClient,
    workspace: &Workspace,
    container: &str,
) -> Result<()> {
    let state = state::load_state_file(workspace.paths().state_dir())?
        .context("Missing workspace state for deferred shutdown")?;
    let context = state
        .exec_context
        .context("Missing exec context for deferred shutdown")?;
    ensure!(
        state::container_ids_match(&state.container_id, container)
            && state::container_ids_match(&context.container_id, container),
        "The container changed before deferred shutdown"
    );
    match context.shutdown_action {
        None | Some(ResolvedShutdownAction::None) => Ok(()),
        Some(ResolvedShutdownAction::StopCompose) if state.compose_project_name.is_some() => {
            crate::down::stop_compose_project_containers(
                client,
                state.compose_project_name.as_slice(),
                None,
            )
            .await?;
            Ok(())
        }
        Some(ResolvedShutdownAction::StopContainer | ResolvedShutdownAction::StopCompose) => {
            stop_container(client, container, SHUTDOWN_STOP_TIMEOUT_SECONDS).await
        }
    }
}

pub(crate) fn finish_up<T, C>(result: Result<T>, cleanup: Result<C>) -> Result<(T, C)> {
    match (result, cleanup) {
        (Ok(value), Ok(cleanup)) => Ok((value, cleanup)),
        (Err(error), Ok(_)) | (Ok(_), Err(error)) => Err(error),
        (Err(error), Err(cleanup)) => {
            Err(error.context(format!("Session cleanup also failed: {cleanup:#}")))
        }
    }
}

/// Records that the workspace is ready to use, together with the exec context that
/// `decune exec` reuses, in one atomic state write.
fn mark_started_workspace_used(
    started: &start::StartedUpContainer,
    exec_context: state::ExecContextState,
) -> Result<()> {
    let mut state = started.state.borrow_mut();
    state.exec_context = Some(exec_context);
    state::mark_state_used(started.workspace.paths().state_dir(), &mut state)
}

async fn apply_shutdown_action_after_attached_up(
    started: &start::StartedUpContainer,
) -> Result<()> {
    match started.plan.config.devcontainer.shutdown_action {
        ResolvedShutdownAction::None => Ok(()),
        ResolvedShutdownAction::StopContainer => {
            stop_primary_container_after_attached_up(started).await
        }
        ResolvedShutdownAction::StopCompose => {
            let Some(compose_project) = &started.plan.compose_project else {
                return stop_primary_container_after_attached_up(started).await;
            };
            let Some(ResolvedDevcontainerSource::Compose(_)) =
                &started.plan.config.devcontainer.source
            else {
                return stop_primary_container_after_attached_up(started).await;
            };
            let lifecycle =
                ComposeLifecyclePlan::down(compose_project.command_plan_with_generated_override());
            DockerComposeCli::default()
                .stop(
                    &lifecycle.project,
                    ComposeStopOptions {
                        timeout_seconds: None,
                    },
                    &lifecycle.services,
                )
                .await
        }
    }
}

async fn stop_primary_container_after_attached_up(
    started: &start::StartedUpContainer,
) -> Result<()> {
    stop_container(
        &started.client,
        &started.outcome.container_id,
        SHUTDOWN_STOP_TIMEOUT_SECONDS,
    )
    .await
}

#[cfg(test)]
mod test_support;

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, fs};

    use anyhow::Context;

    use super::{
        UpOptions, UpReuseOptions,
        plan::build_up_plan,
        run_attached_up, run_detached_up,
        test_support::{test_workspace, write_devcontainer},
    };
    use crate::{
        config::ConfigLayer,
        docker::{
            client::DockerClient,
            container::{remove_container, stop_container},
            exec::{ExecCommandSpec, exec_capture},
            image::remove_image,
        },
    };

    #[test]
    fn up_detach_does_not_run_post_attach() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        runtime.block_on(async {
            let workspace = test_workspace("docker-up-detach-no-post-attach");
            write_devcontainer(
                &workspace,
                r#"
                {
                  "image": "alpine:3.20",
                  "postStartCommand": "printf post-start >/tmp/decune-post-start",
                  "postAttachCommand": "printf post-attach >/tmp/decune-post-attach"
                }
                "#,
            );
            let plan = build_up_plan(&workspace, None, ConfigLayer::default()).unwrap();
            let container_name = plan.resources.container_name.clone();
            let client = DockerClient::connect_from_env();

            let result: anyhow::Result<()> = async {
                remove_container(&client, &container_name, true, true).await?;

                run_detached_up(UpOptions {
                    workspace: workspace.root().to_path_buf(),
                    config_path: None,
                    cli_layer: ConfigLayer::default(),
                    config: crate::up::UpConfigOptions::default(),
                    build: crate::up::UpBuildOptions::default(),
                    reuse: crate::up::UpReuseOptions::default(),
                })
                .await?;

                let output = exec_capture(
                    &client,
                    &container_name,
                    &ExecCommandSpec {
                        command: vec![
                            "/bin/sh".to_owned(),
                            "-c".to_owned(),
                            "test -f /tmp/decune-post-start && test ! -e /tmp/decune-post-attach && cat /tmp/decune-post-start".to_owned(),
                        ],
                        user: None,
                        working_dir: None,
                        env: BTreeMap::new(),
            redactions: Vec::new(),
                        tty: false,
                    },
                )
                .await?;
                assert_eq!(String::from_utf8(output.stdout).unwrap(), "post-start");

                Ok(())
            }
            .await;

            let cleanup = remove_container(&client, &container_name, true, true).await;
            result.and(cleanup).unwrap();
        });
    }
    #[test]
    fn up_attached_runs_post_attach_before_shell() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        runtime.block_on(async {
            let workspace = test_workspace("docker-up-attached-post-attach-before-shell");
            fs::create_dir_all(workspace.root().join(".devcontainer")).unwrap();
            fs::write(
                workspace.root().join(".devcontainer/Dockerfile"),
                r"
                FROM alpine:3.20
                RUN printf '%s\n' \
                  '#!/bin/sh' \
                  'test -f /tmp/decune-post-attach-before-shell || exit 9' \
                  'exit 0' \
                  >/usr/local/bin/decune-shell-check \
                  && chmod +x /usr/local/bin/decune-shell-check
                ",
            )
            .unwrap();
            write_devcontainer(
                &workspace,
                r#"
                {
                  "build": {
                    "dockerfile": "Dockerfile"
                  },
                  "postAttachCommand": "printf ready >/tmp/decune-post-attach-before-shell"
                }
                "#,
            );
            fs::create_dir_all(workspace.root().join(".decune")).unwrap();
            fs::write(
                workspace.root().join(".decune/config.toml"),
                r#"
    version = 1
    [session]
    shell = "/usr/local/bin/decune-shell-check"
    "#,
            )
            .unwrap();
            let plan = build_up_plan(&workspace, None, ConfigLayer::default()).unwrap();
            let container_name = plan.resources.container_name.clone();
            let image = plan.image.clone();
            let client = DockerClient::connect_from_env();

            let result: anyhow::Result<()> = async {
                remove_container(&client, &container_name, true, true).await?;
                remove_image(&client, &image, true).await?;

                let exit_code = run_attached_up(UpOptions {
                    workspace: workspace.root().to_path_buf(),
                    config_path: None,
                    cli_layer: ConfigLayer::default(),
                    config: crate::up::UpConfigOptions::default(),
                    build: crate::up::UpBuildOptions::default(),
                    reuse: crate::up::UpReuseOptions::default(),
                })
                .await?;
                assert_eq!(exit_code, 0);

                Ok(())
            }
            .await;

            let container_cleanup = remove_container(&client, &container_name, true, true).await;
            let image_cleanup = remove_image(&client, &image, true).await;
            result.and(container_cleanup).and(image_cleanup).unwrap();
        });
    }
    #[test]
    fn up_attached_runs_post_attach_each_attach_before_shutdown() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        runtime.block_on(async {
            let workspace = test_workspace("docker-up-attached-post-attach-each-attach");
            fs::create_dir_all(workspace.root().join(".devcontainer")).unwrap();
            fs::write(
                workspace.root().join(".devcontainer/Dockerfile"),
                r"
                FROM alpine:3.20
                RUN printf '%s\n' '#!/bin/sh' 'exit 0' >/usr/local/bin/decune-exit-0 \
                  && chmod +x /usr/local/bin/decune-exit-0
                ",
            )
            .unwrap();
            write_devcontainer(
                &workspace,
                r#"
                {
                  "build": {
                    "dockerfile": "Dockerfile"
                  },
                  "postAttachCommand": "count_file=.decune-post-attach-count; count=0; if [ -f \"$count_file\" ]; then count=$(cat \"$count_file\"); fi; count=$((count + 1)); printf '%s' \"$count\" >\"$count_file\""
                }
                "#,
            );
            fs::create_dir_all(workspace.root().join(".decune")).unwrap();
            fs::write(
                workspace.root().join(".decune/config.toml"),
                r#"
    version = 1
    [session]
    shell = "/usr/local/bin/decune-exit-0"
    "#,
            )
            .unwrap();
            let plan = build_up_plan(&workspace, None, ConfigLayer::default()).unwrap();
            let container_name = plan.resources.container_name.clone();
            let image = plan.image.clone();
            let client = DockerClient::connect_from_env();

            let result: anyhow::Result<()> = async {
                remove_container(&client, &container_name, true, true).await?;
                remove_image(&client, &image, true).await?;

                for _ in 0..2 {
                    let exit_code = run_attached_up(UpOptions {
                        workspace: workspace.root().to_path_buf(),
                        config_path: None,
                    cli_layer: ConfigLayer::default(),
                    config: crate::up::UpConfigOptions::default(),
                    build: crate::up::UpBuildOptions::default(),
                    reuse: crate::up::UpReuseOptions::default(),
                    })
                    .await?;
                    assert_eq!(exit_code, 0);
                }

                assert_eq!(
                    fs::read_to_string(workspace.root().join(".decune-post-attach-count"))
                        .unwrap(),
                    "2"
                );

                Ok(())
            }
            .await;

            let container_cleanup = remove_container(&client, &container_name, true, true).await;
            let image_cleanup = remove_image(&client, &image, true).await;
            result.and(container_cleanup).and(image_cleanup).unwrap();
        });
    }
    #[test]
    fn up_running_attached_runs_post_attach_each_attach_when_shutdown_action_none() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        runtime.block_on(async {
            let workspace = test_workspace("docker-up-running-post-attach-each-attach");
            fs::create_dir_all(workspace.root().join(".devcontainer")).unwrap();
            fs::write(
                workspace.root().join(".devcontainer/Dockerfile"),
                r"
                FROM alpine:3.20
                RUN printf '%s\n' '#!/bin/sh' 'exit 0' >/usr/local/bin/decune-exit-0 \
                  && chmod +x /usr/local/bin/decune-exit-0
                ",
            )
            .unwrap();
            write_devcontainer(
                &workspace,
                r#"
                {
                  "build": {
                    "dockerfile": "Dockerfile"
                  },
                  "postAttachCommand": "count=0; if [ -f /tmp/decune-post-attach-count ]; then count=$(cat /tmp/decune-post-attach-count); fi; count=$((count + 1)); printf '%s' \"$count\" >/tmp/decune-post-attach-count",
                  "shutdownAction": "none"
                }
                "#,
            );
            fs::create_dir_all(workspace.root().join(".decune")).unwrap();
            fs::write(
                workspace.root().join(".decune/config.toml"),
                r#"
    version = 1
    [session]
    shell = "/usr/local/bin/decune-exit-0"
    "#,
            )
            .unwrap();
            let plan = build_up_plan(&workspace, None, ConfigLayer::default()).unwrap();
            let container_name = plan.resources.container_name.clone();
            let image = plan.image.clone();
            let client = DockerClient::connect_from_env();

            let result: anyhow::Result<()> = async {
                remove_container(&client, &container_name, true, true).await?;
                remove_image(&client, &image, true).await?;

                for _ in 0..2 {
                    let exit_code = run_attached_up(UpOptions {
                        workspace: workspace.root().to_path_buf(),
                        config_path: None,
                    cli_layer: ConfigLayer::default(),
                    config: crate::up::UpConfigOptions::default(),
                    build: crate::up::UpBuildOptions::default(),
                    reuse: crate::up::UpReuseOptions::default(),
                    })
                    .await?;
                    assert_eq!(exit_code, 0);
                }

                let output = exec_capture(
                    &client,
                    &container_name,
                    &ExecCommandSpec {
                        command: vec![
                            "/bin/sh".to_owned(),
                            "-c".to_owned(),
                            "cat /tmp/decune-post-attach-count".to_owned(),
                        ],
                        user: None,
                        working_dir: None,
                        env: BTreeMap::new(),
            redactions: Vec::new(),
                        tty: false,
                    },
                )
                .await?;
                assert_eq!(String::from_utf8(output.stdout).unwrap(), "2");

                Ok(())
            }
            .await;

            let container_cleanup = remove_container(&client, &container_name, true, true).await;
            let image_cleanup = remove_image(&client, &image, true).await;
            result.and(container_cleanup).and(image_cleanup).unwrap();
        });
    }
    #[test]
    fn up_attached_stopped_runs_start_attach_shell() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        runtime.block_on(async {
            let workspace = test_workspace("docker-up-stopped-attached-lifecycle");
            fs::create_dir_all(workspace.root().join(".devcontainer")).unwrap();
            fs::write(
                workspace.root().join(".devcontainer/Dockerfile"),
                r#"
                FROM alpine:3.20
                RUN printf '%s\n' \
                  '#!/bin/sh' \
                  'test "$(cat /tmp/decune-stopped-attach-matrix)" = "ssa" || exit 9' \
                  'exit 0' \
                  >/usr/local/bin/decune-shell-check \
                  && chmod +x /usr/local/bin/decune-shell-check
                "#,
            )
            .unwrap();
            write_devcontainer(
                &workspace,
                r#"
                {
                  "build": {
                    "dockerfile": "Dockerfile"
                  },
                  "postStartCommand": "printf s >>/tmp/decune-stopped-attach-matrix",
                  "postAttachCommand": "printf a >>/tmp/decune-stopped-attach-matrix"
                }
                "#,
            );
            fs::create_dir_all(workspace.root().join(".decune")).unwrap();
            fs::write(
                workspace.root().join(".decune/config.toml"),
                r#"
    version = 1
    [session]
    shell = "/usr/local/bin/decune-shell-check"
    "#,
            )
            .unwrap();
            let plan = build_up_plan(&workspace, None, ConfigLayer::default()).unwrap();
            let container_name = plan.resources.container_name.clone();
            let image = plan.image.clone();
            let client = DockerClient::connect_from_env();

            let result: anyhow::Result<()> = async {
                remove_container(&client, &container_name, true, true).await?;
                remove_image(&client, &image, true).await?;

                run_detached_up(UpOptions {
                    workspace: workspace.root().to_path_buf(),
                    config_path: None,
                    cli_layer: ConfigLayer::default(),
                    config: crate::up::UpConfigOptions::default(),
                    build: crate::up::UpBuildOptions::default(),
                    reuse: crate::up::UpReuseOptions::default(),
                })
                .await?;
                stop_container(&client, &container_name, 10).await?;

                let exit_code = run_attached_up(UpOptions {
                    workspace: workspace.root().to_path_buf(),
                    config_path: None,
                    cli_layer: ConfigLayer::default(),
                    config: crate::up::UpConfigOptions::default(),
                    build: crate::up::UpBuildOptions::default(),
                    reuse: crate::up::UpReuseOptions::default(),
                })
                .await?;
                assert_eq!(exit_code, 0);

                Ok(())
            }
            .await;

            let container_cleanup = remove_container(&client, &container_name, true, true).await;
            let image_cleanup = remove_image(&client, &image, true).await;
            result.and(container_cleanup).and(image_cleanup).unwrap();
        });
    }
    #[test]
    fn rebuild_attached_recreates_runs_post_attach_before_shell() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        runtime.block_on(async {
            let workspace = test_workspace("docker-rebuild-attached-post-attach");
            fs::create_dir_all(workspace.root().join(".devcontainer")).unwrap();
            fs::write(
                workspace.root().join(".devcontainer/Dockerfile"),
                r"
                FROM alpine:3.20
                RUN printf '%s\n' \
                  '#!/bin/sh' \
                  'test -f /tmp/decune-rebuild-post-attach-before-shell || exit 9' \
                  'exit 0' \
                  >/usr/local/bin/decune-shell-check \
                  && chmod +x /usr/local/bin/decune-shell-check
                ",
            )
            .unwrap();
            write_devcontainer(
                &workspace,
                r#"
                {
                  "build": {
                    "dockerfile": "Dockerfile"
                  },
                  "postAttachCommand": "printf ready >/tmp/decune-rebuild-post-attach-before-shell"
                }
                "#,
            );
            fs::create_dir_all(workspace.root().join(".decune")).unwrap();
            fs::write(
                workspace.root().join(".decune/config.toml"),
                r#"
    version = 1
    [session]
    shell = "/usr/local/bin/decune-shell-check"
    "#,
            )
            .unwrap();
            let plan = build_up_plan(&workspace, None, ConfigLayer::default()).unwrap();
            let container_name = plan.resources.container_name.clone();
            let image = plan.image.clone();
            let client = DockerClient::connect_from_env();

            let result: anyhow::Result<()> = async {
                remove_container(&client, &container_name, true, true).await?;
                remove_image(&client, &image, true).await?;

                let first = run_detached_up(UpOptions {
                    workspace: workspace.root().to_path_buf(),
                    config_path: None,
                    cli_layer: ConfigLayer::default(),
                    config: crate::up::UpConfigOptions::default(),
                    build: crate::up::UpBuildOptions::default(),
                    reuse: crate::up::UpReuseOptions::default(),
                })
                .await?;
                assert!(!first.reused);

                let exit_code = run_attached_up(UpOptions {
                    workspace: workspace.root().to_path_buf(),
                    config_path: None,
                    cli_layer: ConfigLayer::default(),
                    config: crate::up::UpConfigOptions::default(),
                    build: crate::up::UpBuildOptions::default(),
                    reuse: UpReuseOptions { rebuild: true },
                })
                .await?;
                assert_eq!(exit_code, 0);

                let inspect = client.cli().inspect_container(&container_name).await?;
                let rebuilt_container_id = inspect
                    .id
                    .context("Docker inspect response did not include container id")?;
                assert_ne!(first.container_id, rebuilt_container_id);

                Ok(())
            }
            .await;

            let container_cleanup = remove_container(&client, &container_name, true, true).await;
            let image_cleanup = remove_image(&client, &image, true).await;
            result.and(container_cleanup).and(image_cleanup).unwrap();
        });
    }
}
