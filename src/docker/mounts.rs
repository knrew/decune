use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value as JsonValue;

use crate::config::{
    layer::{LayerDevcontainerMount, LayerMount, MountSource},
    path::{
        ConfigPathOrigin, HostPathOptions, PathCreate, SymlinkResolution,
        resolve_expanded_host_path, resolve_host_path,
    },
    resolved::ResolvedConfig,
    types::MountType,
    variables::{VariableContext, expand_variables},
};

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DockerMountSpec {
    pub(crate) source: Option<String>,
    pub(crate) target: String,
    pub(crate) mount_type: MountType,
    pub(crate) read_only: bool,
    pub(crate) consistency: Option<String>,
    pub(crate) bind_options: Option<MountBindOptions>,
    pub(crate) volume_options: Option<MountVolumeOptions>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MountBindPropagation {
    RPrivate,
    Private,
    RShared,
    Shared,
    RSlave,
    Slave,
}

impl MountBindPropagation {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::RPrivate => "rprivate",
            Self::Private => "private",
            Self::RShared => "rshared",
            Self::Shared => "shared",
            Self::RSlave => "rslave",
            Self::Slave => "slave",
        }
    }
}

impl std::fmt::Display for MountBindPropagation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct MountBindOptions {
    pub(crate) propagation: Option<MountBindPropagation>,
    pub(crate) non_recursive: Option<bool>,
    pub(crate) create_mountpoint: Option<bool>,
    pub(crate) read_only_non_recursive: Option<bool>,
    pub(crate) read_only_force_recursive: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct MountVolumeDriverConfig {
    pub(crate) name: Option<String>,
    pub(crate) options: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct MountVolumeOptions {
    pub(crate) no_copy: Option<bool>,
    pub(crate) labels: Option<BTreeMap<String, String>>,
    pub(crate) driver_config: Option<MountVolumeDriverConfig>,
    pub(crate) subpath: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct ConfigMountPlan {
    pub(crate) mounts: Vec<DockerMountSpec>,
    pub(crate) bind_source_dirs: Vec<String>,
}

pub(crate) fn materialize_bind_source_dirs(dirs: &[String]) -> Result<()> {
    for dir in dirs {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("Failed to create bind mount source directory: {dir}"))?;
    }
    Ok(())
}

pub(crate) fn config_mount_plan(
    config: &ResolvedConfig,
    workspace_root: &Path,
    variables: &VariableContext,
    protected_targets: &[String],
) -> Result<ConfigMountPlan> {
    let devcontainer = &config.devcontainer;
    let mut mounts = BTreeMap::new();
    merge_devcontainer_mounts(
        &mut mounts,
        &devcontainer.image_mounts,
        variables,
        protected_targets,
    )?;
    merge_devcontainer_mounts(
        &mut mounts,
        &devcontainer.feature_mounts,
        variables,
        protected_targets,
    )?;
    merge_decune_mounts(
        &mut mounts,
        &config.mounts,
        ConfigPathOrigin::Global,
        variables,
        protected_targets,
    )?;
    merge_devcontainer_mounts(
        &mut mounts,
        &devcontainer.mounts,
        variables,
        protected_targets,
    )?;
    merge_decune_mounts(
        &mut mounts,
        &config.mounts,
        ConfigPathOrigin::Project,
        variables,
        protected_targets,
    )?;

    let mut plan = ConfigMountPlan::default();
    for (target, mount) in mounts {
        let (spec, create_dir) = match mount {
            MountCandidate::Devcontainer(mount) => {
                let create_dir = creates_bind_source(mount.bind_options.as_ref());
                (
                    devcontainer_mount_spec(mount, target, workspace_root, variables)?,
                    create_dir,
                )
            }
            MountCandidate::Decune {
                source,
                origin,
                read_only,
            } => {
                let create_dir = matches!(
                    source,
                    MountSource::Bind {
                        create_dir: true,
                        ..
                    }
                );
                (
                    decune_mount_spec(
                        source,
                        origin,
                        read_only,
                        target,
                        workspace_root,
                        variables,
                    )?,
                    create_dir,
                )
            }
        };
        if create_dir && let Some(source) = &spec.source {
            plan.bind_source_dirs.push(source.clone());
        }
        plan.mounts.push(spec);
    }
    Ok(plan)
}

enum MountCandidate<'a> {
    Devcontainer(ParsedMount),
    Decune {
        source: &'a MountSource,
        origin: ConfigPathOrigin,
        read_only: bool,
    },
}

fn merge_devcontainer_mounts(
    mounts: &mut BTreeMap<String, MountCandidate<'_>>,
    declarations: &[LayerDevcontainerMount],
    variables: &VariableContext,
    protected_targets: &[String],
) -> Result<()> {
    for mount in declarations {
        let (target, mount) = parse_devcontainer_mount(mount, variables)?;
        reject_workspace_target(&target, protected_targets)?;
        mounts.insert(target, MountCandidate::Devcontainer(mount));
    }
    Ok(())
}

fn merge_decune_mounts<'a>(
    mounts: &mut BTreeMap<String, MountCandidate<'a>>,
    declarations: &'a [LayerMount],
    origin: ConfigPathOrigin,
    variables: &VariableContext,
    protected_targets: &[String],
) -> Result<()> {
    let mut targets_in_layer = BTreeSet::new();
    for mount in declarations
        .iter()
        .filter(|mount| mount.origin.scope == origin)
    {
        let target = expand_variables(&mount.target, variables)
            .with_context(|| format!("Failed to expand mount target: {}", mount.target))?;
        let target = validate_target(&target)?;
        reject_workspace_target(&target, protected_targets)?;
        if !targets_in_layer.insert(target.clone()) {
            bail!(
                "Duplicate mount target after expansion in {}: expected a unique destination",
                mount.origin.location
            );
        }
        if let Some(source) = &mount.kind {
            mounts.insert(
                target,
                MountCandidate::Decune {
                    source,
                    origin,
                    read_only: mount.read_only,
                },
            );
        } else {
            mounts.remove(&target);
        }
    }
    Ok(())
}

pub(crate) fn reject_workspace_target(target: &str, protected_targets: &[String]) -> Result<()> {
    if protected_targets
        .iter()
        .any(|protected| protected == target)
    {
        bail!("Mount target conflicts with workspace mount target: {target}");
    }
    Ok(())
}

fn decune_mount_spec(
    source: &MountSource,
    origin: ConfigPathOrigin,
    read_only: bool,
    target: String,
    workspace_root: &Path,
    variables: &VariableContext,
) -> Result<DockerMountSpec> {
    let (mount_type, source) = match source {
        MountSource::Bind {
            source,
            create_dir,
            resolve_symlink,
        } => {
            let source = resolve_bind_source(
                source,
                &HostPathOptions::new(origin, workspace_root, variables)
                    .with_create(path_create(*create_dir))
                    .with_symlink_resolution(symlink_resolution(*resolve_symlink)),
            )
            .with_context(|| format!("Failed to resolve bind mount source for target: {target}"))?;
            (MountType::Bind, Some(source))
        }
        MountSource::Volume(source) => {
            let source = source
                .as_deref()
                .map(|source| {
                    let expanded = expand_variables(source, variables).with_context(|| {
                        format!("Failed to expand volume mount source for target: {target}")
                    })?;
                    if expanded.is_empty() {
                        bail!("Volume mount source must not be empty for target: {target}");
                    }
                    Ok(expanded)
                })
                .transpose()?;
            (MountType::Volume, source)
        }
    };

    Ok(DockerMountSpec {
        source,
        target,
        mount_type,
        read_only,
        consistency: None,
        bind_options: None,
        volume_options: None,
    })
}

pub(crate) fn workspace_mount_spec(
    mount: &LayerDevcontainerMount,
    workspace_root: &Path,
    variables: &VariableContext,
) -> Result<DockerMountSpec> {
    let (target, mount) = parse_devcontainer_mount(mount, variables)?;
    devcontainer_mount_spec(mount, target, workspace_root, variables)
}

fn devcontainer_mount_spec(
    parsed: ParsedMount,
    target: String,
    workspace_root: &Path,
    variables: &VariableContext,
) -> Result<DockerMountSpec> {
    match parsed.mount_type {
        MountType::Bind => {
            let source = parsed
                .source
                .as_deref()
                .ok_or_else(|| anyhow!("Bind mount source is required for target: {target}"))?;
            let source = resolve_expanded_bind_source(
                source,
                &HostPathOptions::new(
                    crate::config::path::ConfigPathOrigin::Project,
                    workspace_root,
                    variables,
                )
                .with_create(path_create(creates_bind_source(
                    parsed.bind_options.as_ref(),
                ))),
            )
            .with_context(|| {
                format!("Failed to resolve devcontainer bind mount source for target: {target}")
            })?;

            Ok(DockerMountSpec {
                source: Some(source),
                target,
                mount_type: MountType::Bind,
                read_only: parsed.read_only,
                consistency: parsed.consistency,
                bind_options: parsed.bind_options,
                volume_options: None,
            })
        }
        MountType::Volume => Ok(DockerMountSpec {
            source: parsed.source,
            target,
            mount_type: MountType::Volume,
            read_only: parsed.read_only,
            consistency: parsed.consistency,
            bind_options: None,
            volume_options: parsed.volume_options,
        }),
        MountType::Tmpfs => bail!("tmpfs mounts are not supported yet: {target}"),
    }
}

pub(crate) fn devcontainer_mount_type(mount: &LayerDevcontainerMount) -> Result<MountType> {
    let mut fields = match mount {
        LayerDevcontainerMount::String(value) => docker_mount_string_fields(value)?,
        LayerDevcontainerMount::Object(values) => devcontainer_mount_object_fields(values)?,
    };

    mount_type_field(&mut fields)
}

#[derive(Debug, Clone, PartialEq)]
struct ParsedMount {
    source: Option<String>,
    mount_type: MountType,
    read_only: bool,
    consistency: Option<String>,
    bind_options: Option<MountBindOptions>,
    volume_options: Option<MountVolumeOptions>,
}

fn parse_devcontainer_mount(
    mount: &LayerDevcontainerMount,
    variables: &VariableContext,
) -> Result<(String, ParsedMount)> {
    let fields = match mount {
        LayerDevcontainerMount::String(value) => {
            expand_mount_fields(docker_mount_string_fields(value)?, variables)
                .with_context(|| format!("Failed to parse devcontainer mount: {value}"))?
        }
        LayerDevcontainerMount::Object(values) => {
            expand_mount_fields(devcontainer_mount_object_fields(values)?, variables)
                .context("Failed to parse devcontainer mount object")?
        }
    };
    parse_devcontainer_mount_fields(fields)
}

fn docker_mount_string_fields(input: &str) -> Result<BTreeMap<String, MountFieldValue>> {
    let mut fields = BTreeMap::new();

    for segment in docker_mount_csv_fields(input)?
        .into_iter()
        .map(|segment| segment.trim().to_owned())
        .filter(|segment| !segment.is_empty())
    {
        if let Some((key, value)) = segment.split_once('=') {
            fields.insert(
                normalize_key(key),
                MountFieldValue::String(value.trim().to_owned()),
            );
        } else {
            let key = normalize_key(&segment);
            if matches!(
                key.as_str(),
                "readonly" | "bind-create-src" | "volume-nocopy"
            ) {
                fields.insert(key, MountFieldValue::Bool(true));
            } else {
                bail!("Unsupported Docker mount flag: {segment}");
            }
        }
    }

    Ok(fields)
}

fn docker_mount_csv_fields(input: &str) -> Result<Vec<String>> {
    let mut fields = Vec::new();
    let mut field = String::new();
    let mut chars = input.chars().peekable();
    let mut quoted = false;
    let mut after_quote = false;
    let mut field_start = true;

    while let Some(character) = chars.next() {
        if quoted {
            match character {
                '"' if chars.peek() == Some(&'"') => {
                    field.push('"');
                    chars.next();
                }
                '"' => {
                    quoted = false;
                    after_quote = true;
                }
                _ => field.push(character),
            }
            continue;
        }

        match character {
            ',' => {
                fields.push(std::mem::take(&mut field));
                after_quote = false;
                field_start = true;
            }
            '"' if field_start => {
                quoted = true;
                field_start = false;
            }
            '"' => bail!("Invalid quote in Docker mount field: {input}"),
            _ if after_quote => {
                bail!("Invalid character after quoted Docker mount field: {input}");
            }
            _ => {
                field.push(character);
                field_start = false;
            }
        }
    }

    if quoted {
        bail!("Unterminated quoted Docker mount field: {input}");
    }

    fields.push(field);
    Ok(fields)
}

fn devcontainer_mount_object_fields(
    values: &BTreeMap<String, JsonValue>,
) -> Result<BTreeMap<String, MountFieldValue>> {
    values
        .iter()
        .map(|(key, value)| {
            Ok((
                normalize_key(key),
                match value {
                    JsonValue::String(value) => MountFieldValue::String(value.clone()),
                    JsonValue::Bool(value) => MountFieldValue::Bool(*value),
                    JsonValue::Null
                    | JsonValue::Number(_)
                    | JsonValue::Array(_)
                    | JsonValue::Object(_) => {
                        bail!("Mount field must be a string or boolean: {key}");
                    }
                },
            ))
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MountFieldValue {
    String(String),
    Bool(bool),
}

fn expand_mount_fields(
    fields: BTreeMap<String, MountFieldValue>,
    variables: &VariableContext,
) -> Result<BTreeMap<String, MountFieldValue>> {
    fields
        .into_iter()
        .map(|(key, value)| {
            Ok((
                key.clone(),
                match value {
                    MountFieldValue::String(value) => MountFieldValue::String(
                        expand_variables(&value, variables)
                            .with_context(|| format!("Failed to expand mount field: {key}"))?,
                    ),
                    MountFieldValue::Bool(value) => MountFieldValue::Bool(value),
                },
            ))
        })
        .collect()
}

fn parse_devcontainer_mount_fields(
    mut fields: BTreeMap<String, MountFieldValue>,
) -> Result<(String, ParsedMount)> {
    let mount_type = mount_type_field(&mut fields)?;
    let target =
        string_field(&mut fields, "target")?.ok_or_else(|| anyhow!("Mount target is required"))?;
    let source = string_field(&mut fields, "source")?;
    let read_only = bool_field(&mut fields, "readonly")?.unwrap_or(false);
    let consistency = consistency_field(&mut fields)?;
    let bind_options = if mount_type == MountType::Bind {
        bind_options(&mut fields)?
    } else {
        None
    };
    let volume_options = if mount_type == MountType::Volume {
        volume_options(&mut fields)?
    } else {
        None
    };

    if !fields.is_empty() {
        bail!(
            "Unsupported mount option: {}",
            fields.keys().cloned().collect::<Vec<_>>().join(", ")
        );
    }

    Ok((
        validate_target(&target)?,
        ParsedMount {
            source,
            mount_type,
            read_only,
            consistency,
            bind_options,
            volume_options,
        },
    ))
}

fn mount_type_field(fields: &mut BTreeMap<String, MountFieldValue>) -> Result<MountType> {
    match string_field(fields, "type")?.as_deref() {
        Some("bind") => Ok(MountType::Bind),
        Some("volume") => Ok(MountType::Volume),
        Some("tmpfs") => Ok(MountType::Tmpfs),
        Some(value) => bail!("Unsupported mount type: {value}"),
        None => bail!("Mount type is required"),
    }
}

fn consistency_field(fields: &mut BTreeMap<String, MountFieldValue>) -> Result<Option<String>> {
    let Some(consistency) = string_field(fields, "consistency")? else {
        return Ok(None);
    };

    match consistency.as_str() {
        "default" | "consistent" | "cached" | "delegated" => Ok(Some(consistency)),
        value => bail!("Unsupported mount consistency: {value}"),
    }
}

fn bind_options(
    fields: &mut BTreeMap<String, MountFieldValue>,
) -> Result<Option<MountBindOptions>> {
    let propagation = string_field(fields, "bind-propagation")?
        .map(|value| parse_bind_propagation(&value))
        .transpose()?;
    let create_mountpoint = bool_field(fields, "bind-create-src")?;

    if propagation.is_none() && create_mountpoint.is_none() {
        return Ok(None);
    }

    Ok(Some(MountBindOptions {
        propagation,
        create_mountpoint,
        ..Default::default()
    }))
}

fn parse_bind_propagation(value: &str) -> Result<MountBindPropagation> {
    match value {
        "rprivate" => Ok(MountBindPropagation::RPrivate),
        "private" => Ok(MountBindPropagation::Private),
        "rshared" => Ok(MountBindPropagation::RShared),
        "shared" => Ok(MountBindPropagation::Shared),
        "rslave" => Ok(MountBindPropagation::RSlave),
        "slave" => Ok(MountBindPropagation::Slave),
        value => bail!("Unsupported bind propagation: {value}"),
    }
}

fn volume_options(
    fields: &mut BTreeMap<String, MountFieldValue>,
) -> Result<Option<MountVolumeOptions>> {
    let no_copy = bool_field(fields, "volume-nocopy")?;
    let subpath = string_field(fields, "volume-subpath")?;

    if no_copy.is_none() && subpath.is_none() {
        return Ok(None);
    }

    Ok(Some(MountVolumeOptions {
        no_copy,
        subpath,
        ..Default::default()
    }))
}

fn string_field(
    fields: &mut BTreeMap<String, MountFieldValue>,
    key: &str,
) -> Result<Option<String>> {
    match fields.remove(key) {
        Some(MountFieldValue::String(value)) => Ok(Some(value)),
        Some(MountFieldValue::Bool(_)) => bail!("Mount field must be a string: {key}"),
        None => Ok(None),
    }
}

fn bool_field(fields: &mut BTreeMap<String, MountFieldValue>, key: &str) -> Result<Option<bool>> {
    match fields.remove(key) {
        Some(MountFieldValue::Bool(value)) => Ok(Some(value)),
        Some(MountFieldValue::String(value)) => match value.as_str() {
            "true" => Ok(Some(true)),
            "false" => Ok(Some(false)),
            _ => bail!("Mount field must be a boolean: {key}"),
        },
        None => Ok(None),
    }
}

fn normalize_key(key: &str) -> String {
    match key.trim() {
        "src" => "source".to_owned(),
        "dst" | "destination" => "target".to_owned(),
        "readonly" | "readOnly" | "read_only" | "ro" => "readonly".to_owned(),
        key => key.to_owned(),
    }
}

fn resolve_bind_source(source: &str, options: &HostPathOptions<'_>) -> Result<String> {
    Ok(resolve_host_path(source, options)?.display().to_string())
}

fn resolve_expanded_bind_source(source: &str, options: &HostPathOptions<'_>) -> Result<String> {
    Ok(resolve_expanded_host_path(source, options)?
        .display()
        .to_string())
}

const fn path_create(create_dir: bool) -> PathCreate {
    if create_dir {
        PathCreate::CreatableDirectory
    } else {
        PathCreate::None
    }
}

pub(crate) fn creates_bind_source(bind_options: Option<&MountBindOptions>) -> bool {
    bind_options.is_some_and(|options| options.create_mountpoint == Some(true))
}

const fn symlink_resolution(resolve_symlink: bool) -> SymlinkResolution {
    if resolve_symlink {
        SymlinkResolution::Resolve
    } else {
        SymlinkResolution::Preserve
    }
}

fn validate_target(target: &str) -> Result<String> {
    if !target.starts_with('/') {
        bail!("Mount target must be an absolute container path: {target}")
    }

    let normalized = normalize_container_path(target);
    if is_reserved_decune_target(&normalized) {
        bail!("Mount target is reserved for decune internal use: {target}");
    }

    Ok(normalized)
}

pub(crate) fn normalize_container_path(target: &str) -> String {
    let mut components = Vec::new();

    for component in target.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                components.pop();
            }
            value => components.push(value),
        }
    }

    if components.is_empty() {
        "/".to_owned()
    } else {
        format!("/{}", components.join("/"))
    }
}

fn is_reserved_decune_target(target: &str) -> bool {
    ["/opt/decune", "/run/decune"]
        .iter()
        .any(|reserved| target == *reserved || target.starts_with(&format!("{reserved}/")))
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    #[cfg(unix)]
    use std::os::unix::fs as unix_fs;

    use serde_json::json;

    use super::*;
    use crate::config::{
        ConfigHashInput, ConfigLayer, ConfigMergeInput, config_hash,
        layer::{LayerDevcontainerMetadata, LayerDevcontainerMount},
        path::ConfigPathOrigin,
        resolve_config,
        resolved::ResolvedConfig,
        types::MountType,
        variables::{VariableContext, VariableContextInput},
    };

    fn variables(workspace_root: &Path) -> VariableContext {
        VariableContext::new(VariableContextInput {
            local_workspace_folder: workspace_root.to_path_buf(),
            local_workspace_folder_basename: "project".to_owned(),
            container_workspace_folder: "/workspaces/project".to_owned(),
            container_workspace_folder_basename: "project".to_owned(),
            devcontainer_id: "abc123def456".to_owned(),
            uid: 1000,
            gid: 1000,
            remote_user: "vscode".to_owned(),
            remote_user_home: Some("/home/vscode".to_owned()),
        })
    }

    fn config_mount_specs(
        config: &ResolvedConfig,
        workspace_root: &Path,
        variables: &VariableContext,
    ) -> Result<Vec<DockerMountSpec>> {
        let plan = config_mount_plan(config, workspace_root, variables, &[])?;
        materialize_bind_source_dirs(&plan.bind_source_dirs)?;
        Ok(plan.mounts)
    }

    fn volume_metadata(sources: &[&str]) -> ConfigLayer {
        ConfigLayer {
            devcontainer: Some(LayerDevcontainerMetadata {
                mounts: sources
                    .iter()
                    .map(|source| {
                        LayerDevcontainerMount::String(format!(
                            "type=volume,source={source},target=/cache"
                        ))
                    })
                    .collect(),
                ..LayerDevcontainerMetadata::default()
            }),
            ..ConfigLayer::default()
        }
    }

    fn volume_layer(source: &str, target: &str, origin: ConfigPathOrigin) -> ConfigLayer {
        ConfigLayer {
            mounts: vec![LayerMount {
                target: target.to_owned(),
                origin: origin.at("config.toml:1:1"),
                kind: Some(MountSource::Volume(Some(source.to_owned()))),
                read_only: false,
            }],
            ..Default::default()
        }
    }

    #[test]
    fn mount_conflicts_keep_layer_order_and_reuse_hash() {
        let mut input = ConfigMergeInput {
            image_metadata: vec![volume_metadata(&["image"])],
            global: Some(volume_layer("global", "/cache", ConfigPathOrigin::Global)),
            ..ConfigMergeInput::default()
        };
        let root = Path::new("/workspace");
        let resolve = |input: &ConfigMergeInput, expected: &str| {
            let config = resolve_config(input.clone());
            let mounts = config_mount_specs(&config, root, &variables(root)).unwrap();
            assert_eq!(mounts.len(), 1);
            assert_eq!(mounts[0].target, "/cache");
            assert_eq!(mounts[0].source.as_deref(), Some(expected));
            let mut hash_input = ConfigHashInput::new(&config);
            hash_input.resolved_mounts = crate::up::mount_hash_inputs(&mounts);
            config_hash(&hash_input)
        };
        let global_hash = resolve(&input, "global");
        input.feature_metadata.push(volume_metadata(&["feature"]));
        assert_eq!(global_hash, resolve(&input, "global"));
        input.devcontainer = Some(volume_metadata(&["devcontainer"]));
        let devcontainer_hash = resolve(&input, "devcontainer");
        assert_ne!(global_hash, devcontainer_hash);
        input.project = Some(volume_layer(
            "project",
            "/./cache",
            ConfigPathOrigin::Project,
        ));
        let hash = resolve(&input, "project");
        assert_ne!(devcontainer_hash, hash);
        let flattened = ConfigMergeInput {
            image_metadata: vec![],
            feature_metadata: vec![],
            global: None,
            devcontainer: None,
            project: Some(volume_layer("project", "/cache", ConfigPathOrigin::Project)),
            ..input
        };
        assert_eq!(hash, resolve(&flattened, "project"));
    }

    #[test]
    fn project_mount_removal_prevents_lower_bind_creation() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        let config = resolve_config(ConfigMergeInput {
            global: Some(volume_layer(
                "global",
                "/cache/vscode",
                ConfigPathOrigin::Global,
            )),
            devcontainer: Some(ConfigLayer {
                devcontainer: Some(LayerDevcontainerMetadata {
                    mounts: vec![LayerDevcontainerMount::String(
                        "type=bind,source=discarded,target=/cache/vscode,bind-create-src"
                            .to_owned(),
                    )],
                    ..Default::default()
                }),
                ..Default::default()
            }),
            project: Some(ConfigLayer {
                mounts: vec![LayerMount {
                    target: "/cache/./${remoteUser}".to_owned(),
                    origin: ConfigPathOrigin::Project.at("config.toml:1:1"),
                    kind: None,
                    read_only: false,
                }],
                ..Default::default()
            }),
            ..Default::default()
        });
        let mounts = config_mount_specs(&config, root, &variables(root)).unwrap();
        assert_eq!(mounts, Vec::new());
        assert!(!root.join("discarded").exists());
    }

    #[test]
    fn target_diagnostics_report_the_file_and_position_without_expanded_values() {
        let root = Path::new("/workspace");
        for (section, prefix) in [("mounts", "/"), ("dotfiles", "")] {
            let text = format!(
                "version = 1\n[{section}]\n'{prefix}private-marker/${{remoteUser}}' = false\n'{prefix}private-marker/vscode' = false\n"
            );
            let directory = tempfile::tempdir().unwrap();
            let file = directory.path().join("config.toml");
            std::fs::write(&file, text).unwrap();
            let project =
                crate::config::load::load_config_file(&file, ConfigPathOrigin::Project, None)
                    .unwrap();
            let config = resolve_config(ConfigMergeInput {
                project: Some(project.layer),
                ..Default::default()
            });
            let message = if section == "mounts" {
                config_mount_specs(&config, root, &variables(root))
                    .unwrap_err()
                    .to_string()
            } else {
                crate::docker::dotfiles::dotfile_mount_specs(&config, root, &variables(root), root)
                    .unwrap_err()
                    .to_string()
            };
            assert!(
                message.contains(&format!("{}:4:", file.display())),
                "{message}"
            );
            assert!(message.contains("expected"), "{message}");
            assert!(!message.contains("private-marker"), "{message}");
        }
    }

    #[test]
    fn rejects_duplicate_targets_after_expansion_within_one_config() {
        let root = Path::new("/workspace");
        let mut config = resolve_config(ConfigMergeInput {
            project: Some(volume_layer(
                "first",
                "/cache/vscode",
                ConfigPathOrigin::Project,
            )),
            ..Default::default()
        });
        config.mounts.push(LayerMount {
            target: "/cache/./${remoteUser}".to_owned(),
            origin: ConfigPathOrigin::Project.at("config.toml:1:1"),
            kind: None,
            read_only: false,
        });
        let error = config_mount_specs(&config, root, &variables(root)).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Duplicate mount target after expansion")
        );
    }

    #[test]
    fn protected_target_removals_are_rejected_before_creating_bind_sources() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        let config = ResolvedConfig {
            mounts: vec![
                LayerMount {
                    target: "/cache".to_owned(),
                    origin: ConfigPathOrigin::Project.at("config.toml:1:1"),
                    kind: Some(MountSource::Bind {
                        source: "generated".to_owned(),
                        create_dir: true,
                        resolve_symlink: true,
                    }),
                    read_only: true,
                },
                LayerMount {
                    target: "${containerWorkspaceFolder}/.".to_owned(),
                    origin: ConfigPathOrigin::Project.at("config.toml:1:1"),
                    kind: None,
                    read_only: false,
                },
            ],
            ..Default::default()
        };
        let error = config_mount_plan(
            &config,
            root,
            &variables(root),
            &["/workspaces/project".to_owned()],
        )
        .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("Mount target conflicts with workspace mount target")
        );
        assert!(!root.join("generated").exists());
    }

    #[test]
    fn named_volume_source_cannot_expand_to_empty() {
        let root = Path::new("/workspace");
        let config = resolve_config(ConfigMergeInput {
            project: Some(volume_layer(
                "${localEnv:DECUNE_TEST_UNSET_VOLUME:}",
                "/cache",
                ConfigPathOrigin::Project,
            )),
            ..Default::default()
        });
        let error = config_mount_specs(&config, root, &variables(root)).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Volume mount source must not be empty")
        );
    }

    #[test]
    fn mount_replacement_only_prepares_winning_bind_source() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        let config = ResolvedConfig {
            mounts: vec![LayerMount {
                target: "/./cache".to_owned(),
                origin: ConfigPathOrigin::Project.at("config.toml:1:1"),
                kind: Some(MountSource::Bind {
                    source: "second".to_owned(),
                    create_dir: true,
                    resolve_symlink: true,
                }),
                read_only: false,
            }],
            devcontainer: crate::config::resolved::ResolvedDevcontainer {
                mounts: vec![LayerDevcontainerMount::String(
                    "type=bind,source=first,target=/cache,bind-create-src".to_owned(),
                )],
                ..Default::default()
            },
            ..ResolvedConfig::default()
        };

        let mounts = config_mount_specs(&config, root, &variables(root)).unwrap();

        assert!(!root.join("first").exists());
        assert!(root.join("second").is_dir());
        assert_eq!(mounts.len(), 1);
        assert_eq!(
            mounts[0].source.as_deref(),
            root.join("second").canonicalize().unwrap().to_str()
        );
    }

    #[test]
    fn resolves_decune_bind_mount_source_path() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("cache");
        fs::create_dir_all(&source).unwrap();
        let config = ResolvedConfig {
            mounts: vec![LayerMount {
                target: "/cache".to_owned(),
                origin: ConfigPathOrigin::Project.at("config.toml:1:1"),
                kind: Some(MountSource::Bind {
                    source: "cache".to_owned(),
                    create_dir: false,
                    resolve_symlink: true,
                }),
                read_only: true,
            }],
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_specs(&config, workspace.path(), &variables(workspace.path())).unwrap();

        assert_eq!(
            mounts,
            vec![DockerMountSpec {
                source: Some(source.canonicalize().unwrap().display().to_string()),
                target: "/cache".to_owned(),
                mount_type: MountType::Bind,
                read_only: true,
                consistency: None,
                bind_options: None,
                volume_options: None,
            }]
        );
    }

    #[test]
    fn creates_decune_bind_directory_when_requested() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("generated/cache");
        let config = ResolvedConfig {
            mounts: vec![LayerMount {
                target: "/cache".to_owned(),
                origin: ConfigPathOrigin::Project.at("config.toml:1:1"),
                kind: Some(MountSource::Bind {
                    source: "generated/cache".to_owned(),
                    create_dir: true,
                    resolve_symlink: true,
                }),
                read_only: false,
            }],
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_specs(&config, workspace.path(), &variables(workspace.path())).unwrap();

        assert!(source.is_dir());
        assert_eq!(
            mounts[0].source.as_deref(),
            Some(source.canonicalize().unwrap().to_str().unwrap())
        );
    }

    #[test]
    fn bind_directory_cannot_be_planned_over_an_existing_file() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        fs::write(root.join("cache"), "existing file").unwrap();
        let config = ResolvedConfig {
            mounts: vec![LayerMount {
                target: "/cache".to_owned(),
                origin: ConfigPathOrigin::Project.at("config.toml:1:1"),
                kind: Some(MountSource::Bind {
                    source: "cache".to_owned(),
                    create_dir: true,
                    resolve_symlink: true,
                }),
                read_only: true,
            }],
            ..Default::default()
        };
        let error = config_mount_plan(&config, root, &variables(root), &[]).unwrap_err();
        assert!(format!("{error:#}").contains("Host path is not a directory"));
        assert_eq!(
            fs::read_to_string(root.join("cache")).unwrap(),
            "existing file"
        );
    }

    #[test]
    fn read_only_decune_bind_directory_resolution_does_not_create_source() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("generated/cache");
        let config = ResolvedConfig {
            mounts: vec![LayerMount {
                target: "/cache".to_owned(),
                origin: ConfigPathOrigin::Project.at("config.toml:1:1"),
                kind: Some(MountSource::Bind {
                    source: "generated/cache".to_owned(),
                    create_dir: true,
                    resolve_symlink: true,
                }),
                read_only: false,
            }],
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_plan(&config, workspace.path(), &variables(workspace.path()), &[])
                .unwrap()
                .mounts;

        assert!(!source.exists());
        assert_eq!(mounts[0].source.as_deref(), Some(source.to_str().unwrap()));
    }

    #[cfg(unix)]
    #[test]
    fn read_only_decune_bind_directory_preserves_symlink_ancestor_when_requested() {
        let workspace = tempfile::tempdir().unwrap();
        let real_source = workspace.path().join("real-cache");
        let link_source = workspace.path().join("cache-link");
        let source = link_source.join("generated/cache");
        fs::create_dir_all(&real_source).unwrap();
        unix_fs::symlink(&real_source, &link_source).unwrap();
        let config = ResolvedConfig {
            mounts: vec![LayerMount {
                target: "/cache".to_owned(),
                origin: ConfigPathOrigin::Project.at("config.toml:1:1"),
                kind: Some(MountSource::Bind {
                    source: "cache-link/generated/cache".to_owned(),
                    create_dir: true,
                    resolve_symlink: false,
                }),
                read_only: false,
            }],
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_plan(&config, workspace.path(), &variables(workspace.path()), &[])
                .unwrap()
                .mounts;

        assert!(!source.exists());
        assert_eq!(mounts[0].source.as_deref(), Some(source.to_str().unwrap()));
    }

    #[cfg(unix)]
    #[test]
    fn preserves_decune_bind_symlink_when_requested() {
        let workspace = tempfile::tempdir().unwrap();
        let real_source = workspace.path().join("real-cache");
        let link_source = workspace.path().join("cache-link");
        fs::create_dir_all(&real_source).unwrap();
        unix_fs::symlink(&real_source, &link_source).unwrap();
        let config = ResolvedConfig {
            mounts: vec![LayerMount {
                target: "/cache".to_owned(),
                origin: ConfigPathOrigin::Project.at("config.toml:1:1"),
                kind: Some(MountSource::Bind {
                    source: "cache-link".to_owned(),
                    create_dir: false,
                    resolve_symlink: false,
                }),
                read_only: false,
            }],
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_specs(&config, workspace.path(), &variables(workspace.path())).unwrap();

        assert_eq!(
            mounts[0].source.as_deref(),
            Some(link_source.to_str().unwrap())
        );
    }

    #[test]
    fn converts_decune_volume_mount_without_host_path_resolution() {
        let workspace = tempfile::tempdir().unwrap();
        let config = ResolvedConfig {
            mounts: vec![LayerMount {
                target: "/cache".to_owned(),
                origin: ConfigPathOrigin::Project.at("config.toml:1:1"),
                kind: Some(MountSource::Volume(Some("project-cache".to_owned()))),
                read_only: false,
            }],
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_specs(&config, workspace.path(), &variables(workspace.path())).unwrap();

        assert_eq!(mounts[0].source.as_deref(), Some("project-cache"));
        assert_eq!(mounts[0].mount_type, MountType::Volume);
    }

    #[test]
    fn decune_mount_replaces_devcontainer_mount_with_same_target() {
        let workspace = tempfile::tempdir().unwrap();
        let devcontainer_source = workspace.path().join("devcontainer-cache");
        let decune_source = workspace.path().join("decune-cache");
        fs::create_dir_all(&devcontainer_source).unwrap();
        fs::create_dir_all(&decune_source).unwrap();
        let config = ResolvedConfig {
            mounts: vec![LayerMount {
                target: "/cache".to_owned(),
                origin: ConfigPathOrigin::Project.at("config.toml:1:1"),
                kind: Some(MountSource::Bind { source: "decune-cache".to_owned(), create_dir: false, resolve_symlink: true }),
                read_only: false,
            }],
            devcontainer: crate::config::resolved::ResolvedDevcontainer {
                mounts: vec![LayerDevcontainerMount::String(
                    "source=${localWorkspaceFolder}/devcontainer-cache,target=/cache,type=bind,readonly=true,consistency=cached"
                        .to_owned(),
                )],
                ..Default::default()
            },
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_specs(&config, workspace.path(), &variables(workspace.path())).unwrap();

        assert_eq!(mounts.len(), 1);
        assert_eq!(
            mounts[0].source.as_deref(),
            Some(decune_source.canonicalize().unwrap().to_str().unwrap())
        );
        assert_eq!(mounts[0].target, "/cache");
        assert!(!mounts[0].read_only);
        assert_eq!(mounts[0].consistency, None);
    }

    #[test]
    fn devcontainer_mount_replaces_global_decune_mount_with_same_target() {
        let workspace = tempfile::tempdir().unwrap();
        let global_source = workspace.path().join("global-cache");
        let devcontainer_source = workspace.path().join("devcontainer-cache");
        fs::create_dir_all(&global_source).unwrap();
        fs::create_dir_all(&devcontainer_source).unwrap();
        let config = ResolvedConfig {
            mounts: vec![LayerMount {
                target: "/cache".to_owned(),
                origin: ConfigPathOrigin::Global.at("config.toml:1:1"),
                kind: Some(MountSource::Bind { source: global_source.to_str().unwrap().to_owned(), create_dir: false, resolve_symlink: true }),
                read_only: false,
            }],
            devcontainer: crate::config::resolved::ResolvedDevcontainer {
                mounts: vec![LayerDevcontainerMount::String(
                    "source=${localWorkspaceFolder}/devcontainer-cache,target=/cache,type=bind,readonly=true,consistency=cached"
                        .to_owned(),
                )],
                ..Default::default()
            },
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_specs(&config, workspace.path(), &variables(workspace.path())).unwrap();

        assert_eq!(mounts.len(), 1);
        assert_eq!(
            mounts[0].source.as_deref(),
            Some(devcontainer_source.to_str().unwrap())
        );
        assert_eq!(mounts[0].target, "/cache");
        assert!(mounts[0].read_only);
        assert_eq!(mounts[0].consistency.as_deref(), Some("cached"));
    }

    #[test]
    fn devcontainer_mount_replaces_global_decune_mount_with_equivalent_target() {
        let workspace = tempfile::tempdir().unwrap();
        let global_source = workspace.path().join("global-cache");
        let devcontainer_source = workspace.path().join("devcontainer-cache");
        fs::create_dir_all(&global_source).unwrap();
        fs::create_dir_all(&devcontainer_source).unwrap();
        let config = ResolvedConfig {
            mounts: vec![LayerMount {
                target: "/cache".to_owned(),
                origin: ConfigPathOrigin::Global.at("config.toml:1:1"),
                kind: Some(MountSource::Bind { source: global_source.to_str().unwrap().to_owned(), create_dir: false, resolve_symlink: true }),
                read_only: false,
            }],
            devcontainer: crate::config::resolved::ResolvedDevcontainer {
                mounts: vec![LayerDevcontainerMount::String(
                    "source=${localWorkspaceFolder}/devcontainer-cache,target=/cache/.,type=bind,readonly=true"
                        .to_owned(),
                )],
                ..Default::default()
            },
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_specs(&config, workspace.path(), &variables(workspace.path())).unwrap();

        assert_eq!(mounts.len(), 1);
        assert_eq!(
            mounts[0].source.as_deref(),
            Some(devcontainer_source.to_str().unwrap())
        );
        assert_eq!(mounts[0].target, "/cache");
        assert!(mounts[0].read_only);
    }

    #[test]
    fn parses_devcontainer_string_mount() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("tools");
        fs::create_dir_all(&source).unwrap();
        let config = ResolvedConfig {
            devcontainer: crate::config::resolved::ResolvedDevcontainer {
                mounts: vec![LayerDevcontainerMount::String(
                    "source=${localWorkspaceFolder}/tools,target=/tools,type=bind,readonly=true"
                        .to_owned(),
                )],
                ..Default::default()
            },
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_specs(&config, workspace.path(), &variables(workspace.path())).unwrap();

        assert_eq!(mounts[0].source.as_deref(), Some(source.to_str().unwrap()));
        assert_eq!(mounts[0].target, "/tools");
        assert_eq!(mounts[0].mount_type, MountType::Bind);
        assert!(mounts[0].read_only);
    }

    #[test]
    fn parses_devcontainer_string_mount_with_quoted_csv_fields() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join(r#"tools, "quoted""#);
        fs::create_dir_all(&source).unwrap();
        let config = ResolvedConfig {
            devcontainer: crate::config::resolved::ResolvedDevcontainer {
                mounts: vec![LayerDevcontainerMount::String(
                    r#""source=${localWorkspaceFolder}/tools, ""quoted""",target=/tools,type=bind"#
                        .to_owned(),
                )],
                ..Default::default()
            },
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_specs(&config, workspace.path(), &variables(workspace.path())).unwrap();

        assert_eq!(mounts[0].source.as_deref(), Some(source.to_str().unwrap()));
        assert_eq!(mounts[0].target, "/tools");
        assert_eq!(mounts[0].mount_type, MountType::Bind);
    }

    #[test]
    fn parses_devcontainer_bind_mount_consistency() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("tools");
        fs::create_dir_all(&source).unwrap();
        let config = ResolvedConfig {
            devcontainer: crate::config::resolved::ResolvedDevcontainer {
                mounts: vec![LayerDevcontainerMount::String(
                    "source=${localWorkspaceFolder}/tools,target=/tools,type=bind,consistency=cached"
                        .to_owned(),
                )],
                ..Default::default()
            },
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_specs(&config, workspace.path(), &variables(workspace.path())).unwrap();

        assert_eq!(mounts[0].consistency.as_deref(), Some("cached"));
    }

    #[test]
    fn parses_devcontainer_bind_mount_propagation() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("tools");
        fs::create_dir_all(&source).unwrap();
        let config = ResolvedConfig {
            devcontainer: crate::config::resolved::ResolvedDevcontainer {
                mounts: vec![LayerDevcontainerMount::String(
                    "source=${localWorkspaceFolder}/tools,target=/tools,type=bind,bind-propagation=rshared"
                        .to_owned(),
                )],
                ..Default::default()
            },
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_specs(&config, workspace.path(), &variables(workspace.path())).unwrap();

        assert_eq!(
            mounts[0]
                .bind_options
                .as_ref()
                .unwrap()
                .propagation
                .unwrap()
                .to_string(),
            "rshared"
        );
    }

    #[test]
    fn parses_devcontainer_bind_create_source_option() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("generated/cache");
        let config = ResolvedConfig {
            devcontainer: crate::config::resolved::ResolvedDevcontainer {
                mounts: vec![LayerDevcontainerMount::String(
                    "source=${localWorkspaceFolder}/generated/cache,target=/cache,type=bind,bind-create-src"
                        .to_owned(),
                )],
                ..Default::default()
            },
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_specs(&config, workspace.path(), &variables(workspace.path())).unwrap();

        assert!(source.is_dir());
        assert_eq!(
            mounts[0].bind_options.as_ref().unwrap().create_mountpoint,
            Some(true)
        );
    }

    #[test]
    fn read_only_devcontainer_bind_create_source_does_not_create_source() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("generated/cache");
        let config = ResolvedConfig {
            devcontainer: crate::config::resolved::ResolvedDevcontainer {
                mounts: vec![LayerDevcontainerMount::String(
                    "source=${localWorkspaceFolder}/generated/cache,target=/cache,type=bind,bind-create-src"
                        .to_owned(),
                )],
                ..Default::default()
            },
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_plan(&config, workspace.path(), &variables(workspace.path()), &[])
                .unwrap()
                .mounts;

        assert!(!source.exists());
        assert_eq!(mounts[0].source.as_deref(), Some(source.to_str().unwrap()));
        assert_eq!(
            mounts[0].bind_options.as_ref().unwrap().create_mountpoint,
            Some(true)
        );
    }

    #[test]
    fn parses_devcontainer_volume_mount_options() {
        let workspace = tempfile::tempdir().unwrap();
        let config = ResolvedConfig {
            devcontainer: crate::config::resolved::ResolvedDevcontainer {
                mounts: vec![LayerDevcontainerMount::String(
                    "source=project-cache,target=/cache,type=volume,volume-nocopy,volume-subpath=deps"
                        .to_owned(),
                )],
                ..Default::default()
            },
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_specs(&config, workspace.path(), &variables(workspace.path())).unwrap();
        let volume_options = mounts[0].volume_options.as_ref().unwrap();

        assert_eq!(volume_options.no_copy, Some(true));
        assert_eq!(volume_options.subpath.as_deref(), Some("deps"));
    }

    #[test]
    fn expands_devcontainer_mount_target_before_validation() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("tools");
        fs::create_dir_all(&source).unwrap();
        let config = ResolvedConfig {
            devcontainer: crate::config::resolved::ResolvedDevcontainer {
                mounts: vec![LayerDevcontainerMount::String(
                    "source=${localWorkspaceFolder}/tools,target=${containerWorkspaceFolder}/tools,type=bind"
                        .to_owned(),
                )],
                ..Default::default()
            },
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_specs(&config, workspace.path(), &variables(workspace.path())).unwrap();

        assert_eq!(mounts[0].target, "/workspaces/project/tools");
    }

    #[test]
    fn does_not_expand_devcontainer_bind_source_twice() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("${localWorkspaceFolderBasename}");
        fs::create_dir_all(&source).unwrap();
        let config = ResolvedConfig {
            devcontainer: crate::config::resolved::ResolvedDevcontainer {
                mounts: vec![LayerDevcontainerMount::String(
                    "source=${localEnv:DECUNE_TEST_UNSET_BRACED_DEFAULT:${localWorkspaceFolderBasename}},target=/cache,type=bind"
                        .to_owned(),
                )],
                ..Default::default()
            },
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_specs(&config, workspace.path(), &variables(workspace.path())).unwrap();

        assert_eq!(
            mounts[0].source.as_deref(),
            Some(source.canonicalize().unwrap().to_str().unwrap())
        );
    }

    #[test]
    fn expands_decune_volume_mount_strings() {
        let workspace = tempfile::tempdir().unwrap();
        let config = ResolvedConfig {
            mounts: vec![LayerMount {
                target: "/opt/${containerWorkspaceFolderBasename}".to_owned(),
                origin: ConfigPathOrigin::Project.at("config.toml:1:1"),
                kind: Some(MountSource::Volume(Some(
                    "${localWorkspaceFolderBasename}-cache".to_owned(),
                ))),
                read_only: false,
            }],
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_specs(&config, workspace.path(), &variables(workspace.path())).unwrap();

        assert_eq!(mounts[0].source.as_deref(), Some("project-cache"));
        assert_eq!(mounts[0].target, "/opt/project");
    }

    #[test]
    fn rejects_decune_mount_target_under_reserved_opt_decune_path() {
        let workspace = tempfile::tempdir().unwrap();
        let config = ResolvedConfig {
            mounts: vec![LayerMount {
                target: "/opt/decune/cache".to_owned(),
                origin: ConfigPathOrigin::Project.at("config.toml:1:1"),
                kind: Some(MountSource::Volume(Some("project-cache".to_owned()))),
                read_only: false,
            }],
            ..ResolvedConfig::default()
        };

        let error = config_mount_specs(&config, workspace.path(), &variables(workspace.path()))
            .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("Mount target is reserved for decune internal use")
        );
    }

    #[test]
    fn rejects_decune_mount_target_that_normalizes_under_reserved_opt_decune_path() {
        let workspace = tempfile::tempdir().unwrap();
        let config = ResolvedConfig {
            mounts: vec![LayerMount {
                target: "/opt/./decune//cache".to_owned(),
                origin: ConfigPathOrigin::Project.at("config.toml:1:1"),
                kind: Some(MountSource::Volume(Some("project-cache".to_owned()))),
                read_only: false,
            }],
            ..ResolvedConfig::default()
        };

        let error = config_mount_specs(&config, workspace.path(), &variables(workspace.path()))
            .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("Mount target is reserved for decune internal use")
        );
    }

    #[test]
    fn rejects_devcontainer_mount_target_under_reserved_run_decune_path() {
        let workspace = tempfile::tempdir().unwrap();
        let config = ResolvedConfig {
            devcontainer: crate::config::resolved::ResolvedDevcontainer {
                mounts: vec![LayerDevcontainerMount::String(
                    "source=agent,target=/run/decune/ssh-agent.sock,type=volume".to_owned(),
                )],
                ..Default::default()
            },
            ..ResolvedConfig::default()
        };

        let error = config_mount_specs(&config, workspace.path(), &variables(workspace.path()))
            .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("Mount target is reserved for decune internal use")
        );
    }

    #[test]
    fn rejects_devcontainer_mount_target_that_normalizes_under_reserved_run_decune_path() {
        let workspace = tempfile::tempdir().unwrap();
        let config = ResolvedConfig {
            devcontainer: crate::config::resolved::ResolvedDevcontainer {
                mounts: vec![LayerDevcontainerMount::String(
                    "source=agent,target=/run//decune/./ssh-agent.sock,type=volume".to_owned(),
                )],
                ..Default::default()
            },
            ..ResolvedConfig::default()
        };

        let error = config_mount_specs(&config, workspace.path(), &variables(workspace.path()))
            .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("Mount target is reserved for decune internal use")
        );
    }

    #[test]
    fn allows_targets_outside_reserved_prefix_boundary() {
        let workspace = tempfile::tempdir().unwrap();
        let config = ResolvedConfig {
            mounts: vec![LayerMount {
                target: "/opt/decune-cache".to_owned(),
                origin: ConfigPathOrigin::Project.at("config.toml:1:1"),
                kind: Some(MountSource::Volume(Some("project-cache".to_owned()))),
                read_only: false,
            }],
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_specs(&config, workspace.path(), &variables(workspace.path())).unwrap();

        assert_eq!(mounts[0].target, "/opt/decune-cache");
    }

    #[test]
    fn rejects_mount_target_that_expands_to_reserved_path() {
        let workspace = tempfile::tempdir().unwrap();
        let config = ResolvedConfig {
            mounts: vec![LayerMount {
                target: "/run/decune/${remoteUser}".to_owned(),
                origin: ConfigPathOrigin::Project.at("config.toml:1:1"),
                kind: Some(MountSource::Volume(Some("project-cache".to_owned()))),
                read_only: false,
            }],
            ..ResolvedConfig::default()
        };

        let error = config_mount_specs(&config, workspace.path(), &variables(workspace.path()))
            .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("Mount target is reserved for decune internal use")
        );
    }

    #[test]
    fn parses_devcontainer_object_mount() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("data");
        fs::create_dir_all(&source).unwrap();
        let config = ResolvedConfig {
            devcontainer: crate::config::resolved::ResolvedDevcontainer {
                mounts: vec![LayerDevcontainerMount::Object(
                    [
                        ("type".to_owned(), json!("bind")),
                        ("source".to_owned(), json!("data")),
                        ("target".to_owned(), json!("/data")),
                        ("readOnly".to_owned(), json!(true)),
                    ]
                    .into(),
                )],
                ..Default::default()
            },
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_specs(&config, workspace.path(), &variables(workspace.path())).unwrap();

        assert_eq!(
            mounts[0].source.as_deref(),
            Some(source.canonicalize().unwrap().to_str().unwrap())
        );
        assert_eq!(mounts[0].target, "/data");
        assert!(mounts[0].read_only);
    }

    #[test]
    fn parses_devcontainer_object_bind_mount_options() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("generated/cache");
        let config = ResolvedConfig {
            devcontainer: crate::config::resolved::ResolvedDevcontainer {
                mounts: vec![LayerDevcontainerMount::Object(
                    [
                        ("type".to_owned(), json!("bind")),
                        (
                            "source".to_owned(),
                            json!("${localWorkspaceFolder}/generated/cache"),
                        ),
                        ("target".to_owned(), json!("/cache")),
                        ("consistency".to_owned(), json!("cached")),
                        ("bind-propagation".to_owned(), json!("rshared")),
                        ("bind-create-src".to_owned(), json!(true)),
                    ]
                    .into(),
                )],
                ..Default::default()
            },
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_specs(&config, workspace.path(), &variables(workspace.path())).unwrap();
        let bind_options = mounts[0].bind_options.as_ref().unwrap();

        assert!(source.is_dir());
        assert_eq!(mounts[0].consistency.as_deref(), Some("cached"));
        assert_eq!(bind_options.propagation.unwrap().to_string(), "rshared");
        assert_eq!(bind_options.create_mountpoint, Some(true));
    }

    #[test]
    fn parses_devcontainer_object_volume_mount_options() {
        let workspace = tempfile::tempdir().unwrap();
        let config = ResolvedConfig {
            devcontainer: crate::config::resolved::ResolvedDevcontainer {
                mounts: vec![LayerDevcontainerMount::Object(
                    [
                        ("type".to_owned(), json!("volume")),
                        ("source".to_owned(), json!("project-cache")),
                        ("target".to_owned(), json!("/cache")),
                        ("volume-nocopy".to_owned(), json!(true)),
                        ("volume-subpath".to_owned(), json!("deps")),
                    ]
                    .into(),
                )],
                ..Default::default()
            },
            ..ResolvedConfig::default()
        };

        let mounts =
            config_mount_specs(&config, workspace.path(), &variables(workspace.path())).unwrap();
        let volume_options = mounts[0].volume_options.as_ref().unwrap();

        assert_eq!(volume_options.no_copy, Some(true));
        assert_eq!(volume_options.subpath.as_deref(), Some("deps"));
    }

    #[test]
    fn rejects_devcontainer_tmpfs_mount_until_supported() {
        let workspace = tempfile::tempdir().unwrap();
        let config = ResolvedConfig {
            devcontainer: crate::config::resolved::ResolvedDevcontainer {
                mounts: vec![LayerDevcontainerMount::String(
                    "target=/tmp/cache,type=tmpfs".to_owned(),
                )],
                ..Default::default()
            },
            ..ResolvedConfig::default()
        };

        let error = config_mount_specs(&config, workspace.path(), &variables(workspace.path()))
            .unwrap_err();

        assert!(error.to_string().contains("tmpfs mounts are not supported"));
    }
}
