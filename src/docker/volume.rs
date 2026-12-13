use anyhow::{Context, Result};

use crate::docker::client::DockerClient;

pub enum VolumeRemoval {
    Removed,
    InUse,
}

pub(crate) async fn workspace_volumes(
    client: &DockerClient,
    workspace_id: &str,
) -> Result<Vec<String>> {
    client
        .cli()
        .list_volumes(workspace_id)
        .await
        .with_context(|| format!("Failed to list Docker volumes for workspace: {workspace_id}"))
}
