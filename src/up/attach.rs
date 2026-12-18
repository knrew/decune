use anyhow::{Context, Result};

use crate::{
    config::variables::expand_remote_env_tracked,
    docker::{
        client::DockerClient,
        container::inspect_container_env,
        exec::{ExecCommandSpec, exec_capture_output, resolve_exec_env, run_attached_exec_stdio},
        user::resolve_remote_user,
    },
    exec::ExecEnvironment,
    host::credentials::GithubCliSession,
    terminal::StdioTerminals,
    up::{
        exec_target::{UpExecTarget, resolve_up_exec_target},
        mounts::mount_variable_context,
        shell::{first_successful_shell_candidate, shell_command_candidates},
        types::UpPlan,
    },
    workspace::Workspace,
};

pub(in crate::up) async fn attach_shell(
    client: &DockerClient,
    workspace: &Workspace,
    plan: &UpPlan,
    container_name: &str,
    github: Option<&GithubCliSession>,
) -> Result<i64> {
    let target = resolve_up_exec_target(plan, container_name).await?;
    let remote_user = resolve_remote_user(
        client,
        &target.id,
        &plan.effective_users,
        &plan.uid_gid_sync_plan,
    )
    .await?;
    let container_env = inspect_container_env(client, &target.id).await?;
    let remote_env_variables = mount_variable_context(
        workspace,
        &plan.workspace_folder,
        remote_user.user.clone(),
        remote_user.home.clone(),
    )
    .with_container_env(container_env, &plan.sensitive_container_env);
    let remote_env =
        expand_remote_env_tracked(&plan.config.devcontainer.remote_env, &remote_env_variables)
            .with_context(|| format!("Failed to expand remoteEnv for container: {}", target.id))?;
    let mut remote_env_redactions = remote_env.sensitive.redaction_values();
    remote_env_redactions.extend(github.and_then(GithubCliSession::token_for_redaction));
    let mut probe_redactions = plan.sensitive_container_env.redaction_values();
    probe_redactions.extend(remote_env_redactions.iter().cloned());
    let remote_env = remote_env.values;
    let env = resolve_exec_env(
        client,
        &target.id,
        &remote_user.user,
        remote_user.shell.as_deref(),
        &remote_env,
        plan.config.devcontainer.user_env_probe,
        &probe_redactions,
    )
    .await?;
    run_shell(
        client,
        &target,
        plan.config.session.shell.as_deref(),
        remote_user.shell.as_deref(),
        remote_user.user,
        plan.workspace_folder.clone(),
        ExecEnvironment {
            env,
            redactions: remote_env_redactions,
        },
    )
    .await
}

pub(super) async fn run_shell(
    client: &DockerClient,
    target: &UpExecTarget,
    config_shell: Option<&str>,
    login_shell: Option<&str>,
    user: String,
    working_dir: String,
    environment: ExecEnvironment,
) -> Result<i64> {
    let command = if let Some(shell) = config_shell
        .map(str::trim)
        .filter(|shell| !shell.is_empty())
    {
        shell.to_owned()
    } else {
        let candidates = shell_command_candidates(None, login_shell);
        first_successful_shell_candidate(candidates, |command| {
            let container_id = target.id.clone();
            let env = environment.env.clone();
            let redactions = environment.redactions.clone();
            let user = user.clone();

            async move {
                let output = exec_capture_output(
                    client,
                    &container_id,
                    &ExecCommandSpec {
                        command: vec![
                            "/bin/sh".to_owned(),
                            "-lc".to_owned(),
                            "command -v \"$1\" >/dev/null 2>&1".to_owned(),
                            "decune-shell-probe".to_owned(),
                            command.clone(),
                        ],
                        user: Some(user),
                        working_dir: None,
                        env,
                        redactions,
                        tty: false,
                    },
                )
                .await?;

                if output.exit_code == 0 {
                    Ok(command)
                } else {
                    anyhow::bail!("shell command was not found")
                }
            }
        })
        .await
        .with_context(|| {
            format!(
                "Failed to select an attached shell in container: {}",
                target.display_name
            )
        })?
    };
    let spec = ExecCommandSpec {
        command: vec![command],
        user: Some(user),
        working_dir: Some(working_dir),
        env: environment.env,
        redactions: environment.redactions,
        tty: StdioTerminals::detect().allocates_shell_tty(),
    };

    run_attached_exec_stdio(client, &target.id, &spec).await
}
