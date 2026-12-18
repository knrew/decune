use std::collections::BTreeMap;

use serde_json::Value as JsonValue;
use toml::Value;

use crate::devcontainer::lifecycle::LayerLifecycleDefinition;

use crate::config::{
    path::TargetOrigin,
    resolved::HostPermissions,
    schema::Setting,
    types::{AutoForwardMode, Command, DotfileConflict, HookLocation, OnAutoForward, PortProtocol},
};

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct ConfigMergeInput {
    pub(crate) image_metadata: Vec<ConfigLayer>,
    pub(crate) feature_metadata: Vec<ConfigLayer>,
    pub(crate) global: Option<ConfigLayer>,
    pub(crate) devcontainer: Option<ConfigLayer>,
    pub(crate) project: Option<ConfigLayer>,
    pub(crate) cli: Option<ConfigLayer>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct ConfigLayer {
    pub(crate) shell: Option<Setting<String>>,
    pub(crate) features: Vec<LayerFeature>,
    pub(crate) dotfiles: Vec<LayerDotfile>,
    pub(crate) mounts: Vec<LayerMount>,
    pub(crate) ports: Vec<LayerManualPort>,
    pub(crate) forward_ports: Vec<LayerForwardPort>,
    pub(crate) auto_ports: Option<LayerAutoPorts>,
    pub(crate) compose: LayerCompose,
    pub(crate) container_cli: Option<bool>,
    pub(crate) devcontainer: Option<LayerDevcontainerMetadata>,
    pub(crate) host: Option<HostPermissions>,
    pub(crate) hooks: LayerHooks,
}

impl ConfigLayer {
    pub(crate) fn compose_primary(&self) -> Option<&str> {
        match self
            .devcontainer
            .as_ref()
            .and_then(|metadata| metadata.source.as_ref())
        {
            Some(LayerDevcontainerSource::Compose(compose)) => Some(compose.service.as_str()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct LayerCompose {
    pub(crate) published_ports: LayerComposePublishedPorts,
    pub(crate) clone_isolation: Box<LayerComposeCloneIsolation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct LayerComposeCloneIsolation {
    pub(crate) subnet_pool: Option<crate::runtime::compose_isolation::Ipv4Cidr>,
    pub(crate) subnet_prefix: Option<u8>,
    pub(crate) relocate_subnets: bool,
    pub(crate) rewrite_container_names: Option<bool>,
    pub(crate) rewrite_resource_names: Option<bool>,
    pub(crate) endpoints: Vec<super::resolved::ResolvedComposeCloneIsolationEndpoint>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct LayerComposePublishedPorts {
    pub(crate) automatic_relocation: Option<bool>,
    pub(crate) mappings: Vec<LayerComposePublishedPortMapping>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LayerComposePublishedPortMapping {
    pub(crate) service: String,
    pub(crate) target: u16,
    pub(crate) assignment: Option<LayerPublishedPortAssignment>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LayerPublishedPortAssignment {
    pub(crate) host: u16,
    pub(crate) host_ip: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LayerFeature {
    pub(crate) id: String,
    pub(crate) canonical_id: String,
    pub(crate) enabled: bool,
    pub(crate) options: BTreeMap<String, Value>,
}

impl LayerFeature {
    pub(crate) fn new(id: impl Into<String>) -> Self {
        let id = id.into();
        let canonical_id = canonical_feature_id(&id);
        Self {
            id,
            canonical_id,
            enabled: true,
            options: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LayerDotfile {
    pub(crate) source: Option<String>,
    pub(crate) target: String,
    pub(crate) read_only: bool,
    pub(crate) resolve_symlink: bool,
    pub(crate) on_conflict: DotfileConflict,
    pub(crate) origin: TargetOrigin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LayerMount {
    pub(crate) target: String,
    pub(crate) origin: TargetOrigin,
    pub(crate) kind: Option<MountSource>,
    pub(crate) read_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MountSource {
    Bind {
        source: String,
        create_dir: bool,
        resolve_symlink: bool,
    },
    Volume(Option<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LayerPort {
    pub(crate) service: Option<String>,
    pub(crate) container: u16,
    pub(crate) host: Option<u16>,
    pub(crate) host_ip: String,
    pub(crate) protocol: PortProtocol,
    pub(crate) require_local: bool,
    pub(crate) label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LayerManualPort {
    Add(LayerPort),
    Remove(LayerPortIdentity),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct LayerPortIdentity {
    pub(crate) service: Option<String>,
    pub(crate) container: u16,
    pub(crate) host_ip: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LayerForwardPort {
    pub(crate) port: LayerPort,
    pub(crate) attribute_keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct LayerAutoPorts {
    pub(crate) mode: Option<AutoForwardMode>,
    pub(crate) min: Option<u16>,
    pub(crate) max: Option<u16>,
    pub(crate) ignore: Option<Vec<u16>>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct LayerDevcontainerMetadata {
    pub(crate) source: Option<LayerDevcontainerSource>,
    pub(crate) override_feature_install_order: Vec<String>,
    pub(crate) mounts: Vec<LayerDevcontainerMount>,
    pub(crate) workspace_mount: Option<String>,
    pub(crate) workspace_folder: Option<String>,
    pub(crate) container_env: BTreeMap<String, String>,
    pub(crate) remote_env: BTreeMap<String, String>,
    pub(crate) remote_user: Option<String>,
    pub(crate) container_user: Option<String>,
    pub(crate) update_remote_user_uid: Option<bool>,
    pub(crate) override_command: Option<bool>,
    pub(crate) user_env_probe: Option<LayerUserEnvProbe>,
    pub(crate) publish_ports: Vec<LayerPublishPort>,
    pub(crate) port_attributes: BTreeMap<String, LayerPortAttributes>,
    pub(crate) other_ports_attributes: Option<LayerPortAttributes>,
    pub(crate) run_args: Vec<LayerRunArg>,
    pub(crate) init: Option<bool>,
    pub(crate) privileged: Option<bool>,
    pub(crate) cap_add: Vec<String>,
    pub(crate) security_opt: Vec<String>,
    pub(crate) entrypoints: Vec<String>,
    pub(crate) shutdown_action: Option<LayerShutdownAction>,
    pub(crate) lifecycle: Option<LayerLifecycleDefinition>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LayerDevcontainerSource {
    Image(String),
    Dockerfile(LayerDevcontainerBuild),
    Compose(LayerDevcontainerCompose),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LayerDevcontainerBuild {
    pub(crate) dockerfile: String,
    pub(crate) context: Option<String>,
    pub(crate) args: BTreeMap<String, String>,
    pub(crate) options: Vec<String>,
    pub(crate) target: Option<String>,
    pub(crate) cache_from: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LayerDevcontainerCompose {
    pub(crate) files: Vec<String>,
    pub(crate) service: String,
    pub(crate) run_services: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum LayerShutdownAction {
    None,
    StopContainer,
    StopCompose,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum LayerDevcontainerMount {
    String(String),
    Object(BTreeMap<String, JsonValue>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LayerUserEnvProbe {
    None,
    LoginShell,
    InteractiveShell,
    LoginInteractiveShell,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LayerPublishPort {
    pub(crate) container: u16,
    pub(crate) host: Option<u16>,
    pub(crate) host_ip: Option<String>,
    pub(crate) protocol: PortProtocol,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct LayerPortAttributes {
    pub(crate) label: Option<String>,
    pub(crate) on_auto_forward: Option<OnAutoForward>,
    pub(crate) require_local_port: Option<bool>,
    pub(crate) unsupported_protocol: Option<String>,
    pub(crate) unsupported_elevate_if_needed: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LayerRunArg {
    AddHost(String),
    Dns(String),
    DnsSearch(String),
    Passthrough { option: String, value: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct LayerHooks {
    pub(crate) before_initialize: Vec<LayerHook>,
    pub(crate) after_initialize: Vec<LayerHook>,
    pub(crate) before_on_create: Vec<LayerHook>,
    pub(crate) after_on_create: Vec<LayerHook>,
    pub(crate) before_update_content: Vec<LayerHook>,
    pub(crate) after_update_content: Vec<LayerHook>,
    pub(crate) before_post_create: Vec<LayerHook>,
    pub(crate) after_post_create: Vec<LayerHook>,
    pub(crate) before_post_start: Vec<LayerHook>,
    pub(crate) after_post_start: Vec<LayerHook>,
    pub(crate) before_post_attach: Vec<LayerHook>,
    pub(crate) after_post_attach: Vec<LayerHook>,
}

impl LayerHooks {
    pub(crate) fn append(&mut self, other: Self) {
        self.before_initialize.extend(other.before_initialize);
        self.after_initialize.extend(other.after_initialize);
        self.before_on_create.extend(other.before_on_create);
        self.after_on_create.extend(other.after_on_create);
        self.before_update_content
            .extend(other.before_update_content);
        self.after_update_content.extend(other.after_update_content);
        self.before_post_create.extend(other.before_post_create);
        self.after_post_create.extend(other.after_post_create);
        self.before_post_start.extend(other.before_post_start);
        self.after_post_start.extend(other.after_post_start);
        self.before_post_attach.extend(other.before_post_attach);
        self.after_post_attach.extend(other.after_post_attach);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LayerHook {
    pub(crate) command: Command,
    #[serde(rename = "where")]
    pub(crate) location: Option<HookLocation>,
    pub(crate) user: Option<String>,
    pub(crate) workdir: Option<String>,
}

pub(crate) fn canonical_feature_id(id: &str) -> String {
    if id.starts_with("./") {
        return format!(
            "./{}",
            std::path::Path::new(id)
                .components()
                .skip(1)
                .collect::<std::path::PathBuf>()
                .display()
        );
    }

    let without_digest = id.split_once('@').map_or(id, |(base, _)| base);
    let last_slash = without_digest.rfind('/');
    let last_colon = without_digest.rfind(':');

    let canonical = match (last_slash, last_colon) {
        (_, Some(colon)) if last_slash.is_none_or(|slash| colon > slash) => {
            without_digest.split_at(colon).0
        }
        _ => without_digest,
    };

    canonical.to_ascii_lowercase()
}

pub(crate) fn feature_merge_identity(id: &str) -> String {
    let canonical_id = canonical_feature_id(id);
    if id.starts_with("./") {
        return canonical_id;
    }

    if let Some((_, digest)) = id.split_once('@') {
        return format!("{canonical_id}@{digest}");
    }

    let last_slash = id.rfind('/');
    let last_colon = id.rfind(':');
    let tag = match (last_slash, last_colon) {
        (_, Some(colon)) if last_slash.is_none_or(|slash| colon > slash) => {
            id.split_at(colon + ':'.len_utf8()).1
        }
        _ => "latest",
    };

    format!("{canonical_id}:{tag}")
}
