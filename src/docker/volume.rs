use anyhow::{Context, Result};

use crate::docker::client::DockerClient;

pub enum VolumeRemoval {
    Removed,
    InUse,
}

pub async fn workspace_volumes(client: &DockerClient, workspace_id: &str) -> Result<Vec<String>> {
    let volumes = client
        .cli()
        .list_volumes(workspace_id)
        .await
        .with_context(|| format!("Failed to list Docker volumes for workspace: {workspace_id}"))?;
    let mut named = Vec::new();
    for name in volumes {
        if let Some(volume) = client.cli().inspect_volume_if_present(&name).await?
            && !volume.is_anonymous()
        {
            named.push(name);
        }
    }
    Ok(named)
}
