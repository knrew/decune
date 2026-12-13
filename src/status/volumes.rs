use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;

use crate::{
    docker::{
        container::ContainerInspect,
        resource::{
            WORKSPACE_ID_LABEL, compose_project_name_from_labels,
            managed_workspace_id_from_container, managed_workspace_id_from_labels,
        },
    },
    runtime::docker_cli::{DockerCli, DockerVolumeInspect},
    text::non_empty_trimmed,
};

pub use super::types::{VolumeSource, VolumeStatusSummary};

pub fn workspace_compose_projects(
    workspace_id: &str,
    recorded: Option<&str>,
    containers: &[ContainerInspect],
) -> BTreeSet<String> {
    let observed = containers.iter().filter_map(|container| {
        let (owner, labels) = managed_workspace_id_from_container(container)?;
        if owner != workspace_id {
            return None;
        }
        compose_project_name_from_labels(labels)
    });
    recorded
        .and_then(non_empty_trimmed)
        .map(str::to_owned)
        .into_iter()
        .chain(observed)
        .collect()
}

pub async fn collect_workspace_volumes(
    cli: &DockerCli,
    workspace_id: &str,
    projects: &BTreeSet<String>,
    external: &BTreeSet<String>,
) -> Result<Vec<VolumeStatusSummary>> {
    let mut names = cli.list_volumes(workspace_id).await?;
    for project in projects {
        names.extend(cli.list_compose_project_volumes(project).await?);
    }
    names.retain(|name| !external.contains(name) && is_volume_name(name));
    names.sort_unstable();
    names.dedup();
    let inspected = cli.inspect_volumes(&names).await?;
    Ok(workspace_volumes(workspace_id, projects, &names, inspected))
}

fn is_volume_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
}

fn workspace_volumes(
    workspace_id: &str,
    projects: &BTreeSet<String>,
    names: &[String],
    inspected: Vec<DockerVolumeInspect>,
) -> Vec<VolumeStatusSummary> {
    let mut volumes = BTreeMap::new();
    for volume in inspected {
        let (Some(name), Some(labels)) = (volume.name, volume.labels) else {
            continue;
        };
        if names.binary_search(&name).is_err()
            || labels.contains_key("com.docker.volume.anonymous")
            || labels
                .get(WORKSPACE_ID_LABEL)
                .is_some_and(|id| id != workspace_id)
        {
            continue;
        }
        if compose_project_name_from_labels(&labels)
            .is_some_and(|project| projects.contains(&project))
        {
            volumes.insert(name, VolumeSource::Compose);
        } else if managed_workspace_id_from_labels(&labels).as_deref() == Some(workspace_id) {
            volumes.entry(name).or_insert(VolumeSource::Mounts);
        }
    }
    volumes
        .into_iter()
        .map(|(name, source)| VolumeStatusSummary { name, source })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::*;
    use crate::runtime::command::{FakeRuntimeCommand, RuntimeOutput};

    const WORKSPACE_ID: &str = "123456abcdef";

    #[test]
    fn projects_come_only_from_state_and_managed_workspace_containers() {
        let container = |id: &str, managed: &str, project: &str| {
            serde_json::from_value(json!({"Config": {"Labels": {
                "decune.managed": managed,
                "decune.workspace_id": id,
                "com.docker.compose.project": project,
            }}}))
            .unwrap()
        };
        let containers = [
            container(WORKSPACE_ID, "true", " observed "),
            container(WORKSPACE_ID, "true", "   "),
            container(WORKSPACE_ID, "false", "user"),
            container("abcdef123456", "true", "foreign"),
        ];

        assert_eq!(
            workspace_compose_projects(WORKSPACE_ID, Some(" recorded "), &containers),
            BTreeSet::from(["observed".to_owned(), "recorded".to_owned()])
        );
        assert!(workspace_compose_projects(WORKSPACE_ID, Some(" "), &[]).is_empty());
    }

    #[test]
    fn volume_labels_determine_ownership_source_and_unique_sorted_names() {
        let managed = json!({"decune.managed": "true", "decune.workspace_id": WORKSPACE_ID});
        let compose = json!({"com.docker.compose.project": "app"});
        let mut both = managed.clone();
        both["com.docker.compose.project"] = json!("app");
        let inspected = json!([
            {"Name": "logs", "Labels": managed},
            {"Name": "data", "Labels": both},
            {"Name": "cache", "Labels": compose},
            {"Name": "external", "Labels": both},
            {"Name": "app_user", "Labels": {}},
            {"Name": "app_other", "Labels": {"com.docker.compose.project": "app-other"}},
            {"Name": "foreign", "Labels": {
                "decune.managed": "true", "decune.workspace_id": "abcdef123456",
                "com.docker.compose.project": "app"
            }},
            {"Name": "anon", "Labels": {
                "com.docker.volume.anonymous": "", "com.docker.compose.project": "app"
            }},
            {"Name": "/host/path", "Labels": managed}
        ]);
        let output = |stdout: &str| {
            Ok(RuntimeOutput {
                stdout: stdout.as_bytes().to_vec(),
                stderr: Vec::new(),
                exit_code: 0,
            })
        };
        let runner = FakeRuntimeCommand::new(vec![
            output(&inspected.to_string()),
            output("data\ncache\napp_user\napp_other\nexternal\nforeign\nanon\n"),
            output("logs\ndata\nexternal\n/host/path\n"),
        ]);
        let cli = DockerCli::new(Arc::new(runner.clone()));
        let volumes = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(collect_workspace_volumes(
                &cli,
                WORKSPACE_ID,
                &BTreeSet::from(["app".to_owned()]),
                &BTreeSet::from(["external".to_owned()]),
            ))
            .unwrap();

        assert_eq!(
            volumes
                .iter()
                .map(|v| (v.name.as_str(), v.source))
                .collect::<Vec<_>>(),
            [
                ("cache", VolumeSource::Compose),
                ("data", VolumeSource::Compose),
                ("logs", VolumeSource::Mounts),
            ]
        );
        let commands = runner.commands();
        assert!(commands.iter().any(|command| {
            command
                .args_vec()
                .contains(&format!("label=decune.workspace_id={WORKSPACE_ID}"))
        }));
        assert!(commands.iter().any(|command| {
            command
                .args_vec()
                .contains(&"label=com.docker.compose.project=app".to_owned())
        }));
        assert!(commands.iter().all(|command| {
            command
                .args_vec()
                .iter()
                .all(|arg| arg != "external" && arg != "/host/path")
        }));
    }
}
