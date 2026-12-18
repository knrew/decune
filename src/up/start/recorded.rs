use anyhow::{Context, Result, ensure};

use crate::{
    config::resolved::ResolvedDevcontainerSource,
    devcontainer::lifecycle::has_pending_creation_lifecycle,
    docker::{
        client::DockerClient,
        container::ContainerInspect,
        resource::{
            COMPOSE_PROJECT_LABEL, COMPOSE_SERVICE_LABEL, config_hash_from_labels,
            managed_workspace_id_from_container,
        },
    },
    exec::{recorded_exec_environment, warn_config_changed},
    state::{self, ExecContextState, WorkspaceModeSnapshot, WorkspaceState},
    up::{
        UpContainerSummary, UpOptions, UpOutcome, UpPlan,
        attach::run_shell,
        exec_target::UpExecTarget,
        existing::{CONFIG_CHANGED_ERROR, config_changed},
        finish_joined_session, finish_up, join_github_session,
    },
    workspace::Workspace,
};

use super::{Startup, state_compose_project_name, state_sync::workspace_mode_snapshot};

pub(in crate::up) struct RecordedUp {
    client: DockerClient,
    workspace: Workspace,
    context: ExecContextState,
    container: ContainerInspect,
    pub(in crate::up) outcome: UpOutcome,
    pub(in crate::up) github_cli: bool,
}

impl RecordedUp {
    pub(in crate::up) async fn attach(self, workspace_lock: std::fs::File) -> Result<i64> {
        let container_id = self.context.container_id.clone();
        let github = if self.github_cli {
            join_github_session(&self.client, &self.workspace, &container_id).await?
        } else {
            None
        };
        drop(workspace_lock);
        let result = async {
            let environment = recorded_exec_environment(
                &self.client,
                &self.workspace,
                &self.context,
                &self.container,
                github.as_ref(),
            )
            .await?;
            run_shell(
                &self.client,
                &UpExecTarget {
                    id: self.context.container_id,
                    display_name: self.outcome.container_name,
                },
                self.context.shell_override.as_deref(),
                self.context.remote_user_shell.as_deref(),
                self.context.remote_user,
                self.context.workspace_folder,
                environment,
            )
            .await
        }
        .await;
        let cleanup =
            finish_joined_session(&self.client, &self.workspace, &container_id, github).await;
        finish_up(result, cleanup).map(|(code, ())| code)
    }
}

pub(super) async fn recorded_startup(
    client: &DockerClient,
    workspace: &Workspace,
    plan: &UpPlan,
    options: &UpOptions,
    containers: &[UpContainerSummary],
) -> Result<Option<Startup>> {
    let Some(primary) = containers.first() else {
        return Ok(None);
    };
    let published_ports = &options.cli_layer.compose.published_ports;
    ensure!(
        containers.len() == 1
            && primary.running
            && !options.build.pull
            && !options.build.no_cache
            && !options.build.update_features
            && options.cli_layer.ports.is_empty()
            && published_ports.automatic_relocation.is_none(),
        CONFIG_CHANGED_ERROR
    );
    super::validate_existing_credentials(workspace, primary, plan.config.host)?;
    let state_dir = workspace.paths().state_dir();
    let mut saved = state::load_state_file(state_dir)
        .context(CONFIG_CHANGED_ERROR)?
        .context(CONFIG_CHANGED_ERROR)?;
    let container = client.cli().inspect_container(&primary.id).await?;
    ensure!(
        matches_primary(workspace, plan, primary, &container, &saved),
        CONFIG_CHANGED_ERROR
    );
    let context = saved
        .exec_context
        .as_mut()
        .filter(|context| {
            context.container_id == primary.id
                && !context.remote_user.trim().is_empty()
                && context.workspace_folder.starts_with('/')
        })
        .context(CONFIG_CHANGED_ERROR)?;
    context.config_changed = true;
    let context = context.clone();
    state::mark_state_used(state_dir, &mut saved)?;
    warn_config_changed();
    Ok(Some(Startup::Recorded(Box::new(RecordedUp {
        client: client.clone(),
        workspace: workspace.clone(),
        context,
        container,
        outcome: UpOutcome {
            container_id: primary.id.clone(),
            container_name: primary.name.clone(),
            reused: true,
        },
        github_cli: plan.config.host.github_cli,
    }))))
}

fn matches_primary(
    workspace: &Workspace,
    plan: &UpPlan,
    primary: &UpContainerSummary,
    container: &ContainerInspect,
    saved: &WorkspaceState,
) -> bool {
    let Some((workspace_id, labels)) = managed_workspace_id_from_container(container) else {
        return false;
    };
    let source = plan.config.devcontainer.source.as_ref();
    let service = match source {
        Some(ResolvedDevcontainerSource::Compose(compose)) => Some(&compose.service),
        _ => None,
    };
    let same_container = saved.container_id == primary.id
        || (saved.mode == WorkspaceModeSnapshot::Compose
            && state::container_ids_match(&saved.container_id, &primary.id));
    workspace_id == workspace.id()
        && container.id.as_ref() == Some(&primary.id)
        && container.state.as_ref().and_then(|s| s.status.as_deref()) == Some("running")
        && config_hash_from_labels(labels).as_ref() == Some(&saved.config_hash)
        && labels.get(COMPOSE_PROJECT_LABEL) == saved.compose_project_name.as_ref()
        && labels.get(COMPOSE_SERVICE_LABEL) == service
        && saved.workspace == workspace.root().display().to_string()
        && same_container
        && !config_changed(primary, &saved.config_hash)
        && saved.mode != WorkspaceModeSnapshot::Unknown
        && saved.mode == workspace_mode_snapshot(source)
        && saved.compose_project_name == state_compose_project_name(plan)
        && !has_pending_creation_lifecycle(saved.lifecycle)
}
