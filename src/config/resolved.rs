use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use toml::Value;

use crate::config::{
    layer::{
        LayerDevcontainerMount, LayerDevcontainerSource, LayerHook, LayerHooks, LayerMount,
        LayerPort, LayerPortAttributes, LayerPublishPort, LayerRunArg, LayerShutdownAction,
        LayerUserEnvProbe,
    },
    path::TargetOrigin,
    types::{
        AutoForwardMode, DEFAULT_AUTO_PORT_MAX, DEFAULT_AUTO_PORT_MIN, DotfileConflict,
        GitHttpsMode, SshAgentMode,
    },
};
use crate::runtime::compose_isolation::{COMPOSE_CLONE_ISOLATION_INVALID, Ipv4Cidr};

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct ResolvedConfig {
    pub(crate) features: Vec<ResolvedFeature>,
    pub(crate) dotfiles: Vec<ResolvedDotfileEntry>,
    pub(crate) mounts: Vec<LayerMount>,
    pub(crate) ports: ResolvedPorts,
    pub(crate) compose: ResolvedCompose,
    pub(crate) session: ResolvedSession,
    pub(crate) devcontainer: ResolvedDevcontainer,
    pub(crate) host: HostPermissions,
    pub(crate) hooks: ResolvedHooks,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedSession {
    pub(crate) shell: Option<String>,
    pub(crate) container_cli: bool,
}

impl Default for ResolvedSession {
    fn default() -> Self {
        Self {
            shell: None,
            container_cli: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ResolvedFeature {
    pub(crate) id: String,
    pub(crate) canonical_id: String,
    pub(crate) options: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedDotfile {
    pub(crate) source: String,
    pub(crate) target: String,
    pub(crate) read_only: bool,
    pub(crate) resolve_symlink: bool,
    pub(crate) on_conflict: DotfileConflict,
    pub(crate) origin: TargetOrigin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ResolvedDotfileEntry {
    Enabled(ResolvedDotfile),
    Disabled(ResolvedDotfileDisable),
}

impl ResolvedDotfileEntry {
    pub(crate) fn target(&self) -> &str {
        match self {
            Self::Enabled(dotfile) => &dotfile.target,
            Self::Disabled(dotfile) => &dotfile.target,
        }
    }

    pub(crate) const fn origin(&self) -> &TargetOrigin {
        match self {
            Self::Enabled(dotfile) => &dotfile.origin,
            Self::Disabled(dotfile) => &dotfile.origin,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedDotfileDisable {
    pub(crate) target: String,
    pub(crate) origin: TargetOrigin,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct ResolvedPorts {
    pub(crate) entries: Vec<ResolvedPort>,
    pub(crate) auto: ResolvedAutoPorts,
}

pub(crate) type ResolvedPort = LayerPort;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedAutoPorts {
    pub(crate) mode: AutoForwardMode,
    pub(crate) min: u16,
    pub(crate) max: u16,
    pub(crate) ignore: Vec<u16>,
}

impl Default for ResolvedAutoPorts {
    fn default() -> Self {
        Self {
            mode: AutoForwardMode::Notify,
            min: DEFAULT_AUTO_PORT_MIN,
            max: DEFAULT_AUTO_PORT_MAX,
            ignore: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct ResolvedCompose {
    pub(crate) published_ports: ResolvedComposePublishedPorts,
    pub(crate) clone_isolation: Box<ResolvedComposeCloneIsolation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct ResolvedComposePublishedPorts {
    pub(crate) automatic_relocation: bool,
    pub(crate) mappings: Vec<ResolvedComposePublishedPortMapping>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedComposePublishedPortMapping {
    pub(crate) service: String,
    pub(crate) target: u16,
    pub(crate) host: u16,
    pub(crate) host_ip: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct ResolvedComposeCloneIsolation {
    pub(crate) networks: ResolvedComposeCloneIsolationNetworks,
    pub(crate) names: ResolvedComposeCloneIsolationNames,
    pub(crate) endpoints: Vec<ResolvedComposeCloneIsolationEndpoint>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct ResolvedComposeCloneIsolationNetworks {
    pub(crate) relocation: bool,
    pub(crate) subnet_pool: Option<Ipv4Cidr>,
    pub(crate) subnet_prefix: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct ResolvedComposeCloneIsolationNames {
    pub(crate) rewrite_container_names: bool,
    pub(crate) rewrite_resource_names: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedComposeCloneIsolationEndpoint {
    pub(crate) service: String,
    pub(crate) env: String,
    pub(crate) value: String,
}

impl ResolvedConfig {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.ports.auto.min <= self.ports.auto.max,
            "forward.auto.min must be less than or equal to forward.auto.max after merging decune config"
        );
        let isolation = &self.compose.clone_isolation;
        if isolation.networks.relocation {
            let Some(pool) = isolation.networks.subnet_pool else {
                anyhow::bail!(
                    "{COMPOSE_CLONE_ISOLATION_INVALID}: compose.subnets requires a pool in project or global config"
                );
            };
            ensure!(
                isolation
                    .networks
                    .subnet_prefix
                    .is_none_or(|prefix| prefix >= pool.prefix()),
                "{COMPOSE_CLONE_ISOLATION_INVALID}: compose.subnets.prefix must be at least the pool prefix"
            );
        }
        if let Some(ResolvedDevcontainerSource::Compose(compose)) = &self.devcontainer.source {
            for endpoint in &isolation.endpoints {
                ensure!(
                    endpoint.service != compose.service
                        || !self.devcontainer.container_env.contains_key(&endpoint.env),
                    "{COMPOSE_CLONE_ISOLATION_INVALID}: a primary service compose.subnets.endpoints key is already set by containerEnv"
                );
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ResolvedDevcontainer {
    pub(crate) source: Option<ResolvedDevcontainerSource>,
    pub(crate) override_feature_install_order: Vec<String>,
    pub(crate) image_mounts: Vec<ResolvedDevcontainerMount>,
    pub(crate) feature_mounts: Vec<ResolvedDevcontainerMount>,
    pub(crate) mounts: Vec<ResolvedDevcontainerMount>,
    pub(crate) workspace_mount: Option<String>,
    pub(crate) workspace_folder: Option<String>,
    pub(crate) container_env: BTreeMap<String, String>,
    pub(crate) remote_env: BTreeMap<String, String>,
    pub(crate) remote_user: Option<String>,
    pub(crate) container_user: Option<String>,
    pub(crate) update_remote_user_uid: bool,
    pub(crate) override_command: bool,
    pub(crate) user_env_probe: Option<ResolvedUserEnvProbe>,
    pub(crate) publish_ports: Vec<ResolvedPublishPort>,
    pub(crate) port_attributes: BTreeMap<String, ResolvedPortAttributes>,
    pub(crate) other_ports_attributes: Option<ResolvedPortAttributes>,
    pub(crate) run_args: Vec<ResolvedRunArg>,
    pub(crate) init: Option<bool>,
    pub(crate) privileged: Option<bool>,
    pub(crate) cap_add: Vec<String>,
    pub(crate) security_opt: Vec<String>,
    pub(crate) entrypoints: Vec<String>,
    pub(crate) shutdown_action: ResolvedShutdownAction,
    pub(crate) lifecycle: Option<crate::devcontainer::lifecycle::LifecycleDefinition>,
}

impl Default for ResolvedDevcontainer {
    fn default() -> Self {
        Self {
            source: None,
            override_feature_install_order: Vec::new(),
            image_mounts: Vec::new(),
            feature_mounts: Vec::new(),
            mounts: Vec::new(),
            workspace_mount: None,
            workspace_folder: None,
            container_env: BTreeMap::new(),
            remote_env: BTreeMap::new(),
            remote_user: None,
            container_user: None,
            update_remote_user_uid: true,
            override_command: true,
            user_env_probe: None,
            publish_ports: Vec::new(),
            port_attributes: BTreeMap::new(),
            other_ports_attributes: None,
            run_args: Vec::new(),
            init: None,
            privileged: None,
            cap_add: Vec::new(),
            security_opt: Vec::new(),
            entrypoints: Vec::new(),
            shutdown_action: ResolvedShutdownAction::StopContainer,
            lifecycle: None,
        }
    }
}

impl ResolvedDevcontainer {
    pub(crate) fn all_mounts(&self) -> impl Iterator<Item = &ResolvedDevcontainerMount> {
        self.image_mounts
            .iter()
            .chain(&self.feature_mounts)
            .chain(&self.mounts)
    }

    pub(crate) fn init_enabled(&self) -> bool {
        self.init.unwrap_or(false)
    }

    pub(crate) fn privileged_enabled(&self) -> bool {
        self.privileged.unwrap_or(false)
    }
}

pub(crate) type ResolvedDevcontainerSource = LayerDevcontainerSource;
pub(crate) type ResolvedShutdownAction = LayerShutdownAction;
pub(crate) type ResolvedDevcontainerMount = LayerDevcontainerMount;
pub(crate) type ResolvedUserEnvProbe = LayerUserEnvProbe;
pub(crate) type ResolvedPublishPort = LayerPublishPort;
pub(crate) type ResolvedPortAttributes = LayerPortAttributes;
pub(crate) type ResolvedRunArg = LayerRunArg;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HostPermissions {
    pub(crate) git_user: bool,
    pub(crate) git_https: GitHttpsMode,
    pub(crate) ssh_agent: SshAgentMode,
    pub(crate) github_cli: bool,
}

pub(crate) type ResolvedHooks = LayerHooks;
pub(crate) type ResolvedHook = LayerHook;
