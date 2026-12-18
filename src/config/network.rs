use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
    num::NonZeroU16,
    ops::Range,
};

use serde::Deserialize;
use toml::Spanned;

use crate::{
    config::{
        layer::{
            ConfigLayer, LayerAutoPorts, LayerCompose, LayerComposeCloneIsolation,
            LayerComposePublishedPortMapping, LayerComposePublishedPorts, LayerManualPort,
            LayerPort, LayerPortIdentity, LayerPublishedPortAssignment,
        },
        path::ConfigPathOrigin,
        resolved::ResolvedComposeCloneIsolationEndpoint,
        types::{AutoForwardMode, DEFAULT_PORT_HOST_IP, PortProtocol},
    },
    runtime::compose_isolation::{Ipv4Cidr, validate_endpoint_template},
};

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct RawForward {
    manual: Vec<Spanned<RawManualForward>>,
    auto: Option<Spanned<RawAutoForward>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManualForward {
    container: NonZeroU16,
    host: Option<NonZeroU16>,
    host_ip: Option<String>,
    service: Option<String>,
    label: Option<String>,
    remove: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAutoForward {
    mode: Option<AutoForwardMode>,
    min: Option<NonZeroU16>,
    max: Option<NonZeroU16>,
    ignore: Option<Vec<NonZeroU16>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct RawCompose {
    relocate_ports: Option<Spanned<bool>>,
    rewrite_container_names: Option<Spanned<bool>>,
    rewrite_resource_names: Option<Spanned<bool>>,
    published_ports: Vec<Spanned<RawPublishedPort>>,
    subnets: Option<Spanned<RawSubnets>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPublishedPort {
    service: String,
    target: NonZeroU16,
    host: Option<NonZeroU16>,
    host_ip: Option<String>,
    remove: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSubnets {
    pool: Option<Spanned<String>>,
    prefix: Option<Spanned<u8>>,
    endpoints: Option<Spanned<RawEndpointTemplates>>,
}

type RawEndpointTemplates = BTreeMap<String, BTreeMap<String, Spanned<String>>>;

#[derive(Debug)]
pub(crate) struct NetworkConfigError {
    pub(crate) span: Option<Range<usize>>,
    pub(crate) expected: &'static str,
}

const fn expected(span: Range<usize>, expected: &'static str) -> NetworkConfigError {
    NetworkConfigError {
        span: Some(span),
        expected,
    }
}

pub(crate) fn apply_network(
    layer: &mut ConfigLayer,
    forward: RawForward,
    compose: Option<RawCompose>,
    origin: ConfigPathOrigin,
    primary: Option<&str>,
) -> Result<(), NetworkConfigError> {
    let mut ports = Vec::new();
    let mut identities = BTreeSet::new();
    for record in forward.manual {
        let span = record.span();
        let raw = record.into_inner();
        if raw
            .service
            .as_deref()
            .is_some_and(|service| service.trim().is_empty())
        {
            return Err(expected(
                span,
                "forward.manual.service must be a nonempty Compose service name",
            ));
        }
        let host_ip = match raw.host_ip.as_deref() {
            None | Some("localhost") => DEFAULT_PORT_HOST_IP.to_owned(),
            Some(ip) => normalize_ip(ip).ok_or_else(|| {
                expected(
                    span.clone(),
                    "forward.manual.host_ip must be an IPv4 address, IPv6 address, or localhost",
                )
            })?,
        };
        if raw.remove == Some(false)
            || (raw.remove == Some(true) && (raw.host.is_some() || raw.label.is_some()))
        {
            return Err(expected(
                span,
                "forward.manual removal requires remove = true and only container, service, and host_ip",
            ));
        }
        let identity = LayerPortIdentity {
            service: raw.service.filter(|name| Some(name.as_str()) != primary),
            container: raw.container.get(),
            host_ip,
        };
        if !identities.insert(identity.clone()) {
            return Err(expected(
                span,
                "forward.manual entries must have distinct service, container, and host_ip identities",
            ));
        }
        if primary.is_none() && identity.service.is_some() {
            if origin == ConfigPathOrigin::Project {
                return Err(expected(
                    span,
                    "forward.manual.service requires a Compose workspace",
                ));
            }
            continue;
        }
        if raw.remove == Some(true) {
            ports.push(LayerManualPort::Remove(identity));
        } else {
            ports.push(LayerManualPort::Add(LayerPort {
                service: identity.service,
                container: identity.container,
                host: raw.host.map(NonZeroU16::get),
                host_ip: identity.host_ip,
                protocol: PortProtocol::Tcp,
                require_local: true,
                label: raw.label,
            }));
        }
    }
    let auto_ports = forward
        .auto
        .map(|record| {
            let span = record.span();
            let raw = record.into_inner();
            if matches!((raw.min, raw.max), (Some(min), Some(max)) if min > max) {
                return Err(expected(
                    span,
                    "forward.auto.min must be less than or equal to forward.auto.max",
                ));
            }
            Ok(LayerAutoPorts {
                mode: raw.mode,
                min: raw.min.map(NonZeroU16::get),
                max: raw.max.map(NonZeroU16::get),
                ignore: raw.ignore.map(|ports| {
                    let mut ports = ports.into_iter().map(NonZeroU16::get).collect::<Vec<_>>();
                    ports.sort_unstable();
                    ports.dedup();
                    ports
                }),
            })
        })
        .transpose()?;
    let compose = compose
        .map(|raw| raw.into_layer(origin, primary))
        .transpose()?
        .unwrap_or_default();

    layer.ports = ports;
    layer.auto_ports = auto_ports;
    layer.compose = compose;
    Ok(())
}

impl RawCompose {
    fn into_layer(
        self,
        origin: ConfigPathOrigin,
        primary: Option<&str>,
    ) -> Result<LayerCompose, NetworkConfigError> {
        let span = self
            .relocate_ports
            .as_ref()
            .map(Spanned::span)
            .or_else(|| self.rewrite_container_names.as_ref().map(Spanned::span))
            .or_else(|| self.rewrite_resource_names.as_ref().map(Spanned::span))
            .or_else(|| self.published_ports.first().map(Spanned::span))
            .or_else(|| self.subnets.as_ref().map(Spanned::span));
        let mut identities = BTreeSet::new();
        let mut mappings = Vec::new();
        for record in self.published_ports {
            let span = record.span();
            let raw = record.into_inner();
            if raw.service.trim().is_empty() {
                return Err(expected(
                    span,
                    "compose.published_ports.service must be a nonempty Compose service name",
                ));
            }
            if !identities.insert((raw.service.clone(), raw.target)) {
                return Err(expected(
                    span,
                    "compose.published_ports entries must have distinct service and target identities",
                ));
            }
            let assignment = match (raw.remove, raw.host, raw.host_ip) {
                (Some(true), None, None) => None,
                (None, Some(host), host_ip) => {
                    let host_ip = host_ip.map(|ip| normalize_ip(&ip).ok_or_else(|| expected(
                        span.clone(), "compose.published_ports.host_ip must be an IPv4 or IPv6 address"
                    ))).transpose()?;
                    Some(LayerPublishedPortAssignment {
                        host: host.get(),
                        host_ip,
                    })
                }
                _ => {
                    return Err(expected(
                        span,
                        "compose.published_ports requires host, or remove = true with only service and target",
                    ));
                }
            };
            mappings.push(LayerComposePublishedPortMapping {
                service: raw.service,
                target: raw.target.get(),
                assignment,
            });
        }
        let mut isolation = self
            .subnets
            .map(|record| record.into_inner().into_layer(origin))
            .transpose()?
            .unwrap_or_default();
        isolation.rewrite_container_names = self.rewrite_container_names.map(Spanned::into_inner);
        isolation.rewrite_resource_names = self.rewrite_resource_names.map(Spanned::into_inner);
        if primary.is_none() {
            if origin == ConfigPathOrigin::Project {
                return Err(NetworkConfigError {
                    span,
                    expected: "compose requires a Compose workspace",
                });
            }
            return Ok(LayerCompose::default());
        }
        Ok(LayerCompose {
            published_ports: LayerComposePublishedPorts {
                automatic_relocation: self.relocate_ports.map(Spanned::into_inner),
                mappings,
            },
            clone_isolation: Box::new(isolation),
        })
    }
}

impl RawSubnets {
    fn into_layer(
        self,
        origin: ConfigPathOrigin,
    ) -> Result<LayerComposeCloneIsolation, NetworkConfigError> {
        let subnet_pool = self
            .pool
            .map(|pool| {
                Ipv4Cidr::parse(pool.get_ref()).ok_or_else(|| {
                    expected(pool.span(), "compose.subnets.pool must be an IPv4 CIDR")
                })
            })
            .transpose()?;
        let subnet_prefix = self
            .prefix
            .map(|prefix| {
                if origin == ConfigPathOrigin::Global {
                    return Err(expected(
                        prefix.span(),
                        "compose.subnets.prefix is allowed only in project config",
                    ));
                }
                let value = *prefix.get_ref();
                if value >= 31 || subnet_pool.is_some_and(|pool| value < pool.prefix()) {
                    return Err(expected(
                        prefix.span(),
                        "compose.subnets.prefix must be at least the pool prefix and below 31",
                    ));
                }
                Ok(value)
            })
            .transpose()?;
        let mut endpoints = Vec::new();
        if let Some(record) = self.endpoints {
            if origin == ConfigPathOrigin::Global {
                return Err(expected(
                    record.span(),
                    "compose.subnets.endpoints is allowed only in project config",
                ));
            }
            for (service, environment) in record.into_inner() {
                for (env, value) in environment {
                    if service.trim().is_empty() || env.is_empty() || env.contains(['=', '\0']) {
                        return Err(expected(
                            value.span(),
                            "compose.subnets.endpoints requires a service name and environment variable name",
                        ));
                    }
                    if !validate_endpoint_template(value.get_ref()) {
                        return Err(expected(
                            value.span(),
                            "compose.subnets.endpoints placeholders must use ${decune.network.<key>.gateway} or ${decune.network.<key>.subnet}",
                        ));
                    }
                    endpoints.push(ResolvedComposeCloneIsolationEndpoint {
                        service: service.clone(),
                        env,
                        value: value.into_inner(),
                    });
                }
            }
        }
        Ok(LayerComposeCloneIsolation {
            subnet_pool,
            subnet_prefix,
            relocate_subnets: origin == ConfigPathOrigin::Project,
            endpoints,
            ..Default::default()
        })
    }
}

fn normalize_ip(value: &str) -> Option<String> {
    let unbracketed = value
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'));
    let address = unbracketed.unwrap_or(value).parse::<IpAddr>().ok()?;
    if unbracketed.is_some() && address.is_ipv4() {
        return None;
    }
    Some(address.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        ConfigMergeInput, load::load_config_file, resolve_config, schema::RawDecuneConfig,
    };

    fn layer(
        input: &str,
        origin: ConfigPathOrigin,
        primary: Option<&str>,
    ) -> Result<ConfigLayer, NetworkConfigError> {
        let raw: RawDecuneConfig = toml::from_str(&format!("version = 1\n{input}")).map_err(
            |error: toml::de::Error| NetworkConfigError {
                span: error.span(),
                expected: "valid network config TOML",
            },
        )?;
        let mut layer = ConfigLayer::default();
        apply_network(&mut layer, raw.forward, raw.compose, origin, primary)?;
        Ok(layer)
    }

    #[test]
    fn loader_accepts_manual_and_auto_in_either_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let manual = r#"
[[forward.manual]]
container = 3000
host_ip = "[0:0:0:0:0:0:0:1]"
label = "web"

[[forward.manual]]
container = 3001
host = 3000
"#;
        let auto = r#"
[forward.auto]
mode = "ignore"
min = 65535
max = 65535
ignore = [5432]
"#;
        for parts in [[manual, auto], [auto, manual]] {
            std::fs::write(&path, format!("version = 1\n{}", parts.concat())).unwrap();
            let config_layer = load_config_file(&path, ConfigPathOrigin::Project, None)
                .unwrap()
                .layer;
            let config = resolve_config(ConfigMergeInput {
                project: Some(config_layer),
                ..Default::default()
            });
            assert_eq!(
                config
                    .ports
                    .entries
                    .iter()
                    .map(|port| port.container)
                    .collect::<Vec<_>>(),
                [3000, 3001]
            );
            assert_eq!(config.ports.entries[0].host_ip, "::1");
            assert_eq!(config.ports.auto.mode, AutoForwardMode::Ignore);
            assert_eq!(
                (config.ports.auto.min, config.ports.auto.max),
                (u16::MAX, u16::MAX)
            );
            config.validate().unwrap();
        }
    }

    #[test]
    fn rejects_normalized_duplicates_before_merge() {
        for input in [
            "[[forward.manual]]\ncontainer = 80\nhost_ip = 'localhost'\n[[forward.manual]]\ncontainer = 80\nservice = 'app'\nhost_ip = '127.0.0.1'",
            "[[forward.manual]]\ncontainer = 80\nhost_ip = '::1'\n[[forward.manual]]\ncontainer = 80\nhost_ip = '0:0:0:0:0:0:0:1'",
            "[[compose.published_ports]]\nservice = 'app'\ntarget = 80\nhost = 8080\n[[compose.published_ports]]\nservice = 'app'\ntarget = 80\nremove = true",
        ] {
            let error = layer(input, ConfigPathOrigin::Project, Some("app")).unwrap_err();
            assert!(error.expected.contains("distinct"));
            assert!(error.span.is_some());
        }
    }

    #[test]
    fn rejects_invalid_network_entries_even_if_unused() {
        for input in [
            "[forward.auto]\nmode = 'off'\nmin = 3000\nmax = 2999",
            "[[forward.manual]]\ncontainer = 80\nservice = 'app'\nhost_ip = 'hidden-marker'",
            "[[forward.manual]]\ncontainer = 80\nremove = false",
            "[[forward.manual]]\ncontainer = 80\nremove = true\nlabel = 'hidden-marker'",
            "[[compose.published_ports]]\nservice = 'app'\ntarget = 80\nremove = true\nhost = 8080",
            "[[compose.published_ports]]\nservice = 'app'\ntarget = 80\nhost = 8080\nhost_ip = 'localhost'",
            "[compose.subnets]\nprefix = 24",
            "[compose.subnets.endpoints.app]\nA = 'x'",
        ] {
            let error = layer(input, ConfigPathOrigin::Global, None).unwrap_err();
            assert!(!error.expected.contains("hidden-marker"));
            assert!(error.span.is_some());
        }
        for input in [
            "[compose.subnets]\npool = '10.0.0.0/16'\nprefix = 8",
            "[compose.subnets]\nprefix = 31",
            "[compose.subnets.endpoints.app]\nA = '${decune.network.net.unknown}'",
        ] {
            assert!(layer(input, ConfigPathOrigin::Project, Some("app")).is_err());
        }
    }

    #[test]
    fn rejects_obsolete_keys_and_out_of_range_ports() {
        for input in [
            "[ports.auto]\nmode = 'off'",
            "[forward.auto]\nenabled = false",
            "[forward.auto]\nmode = 'openBrowser'",
            "[forward.auto]\nmode = 'off'\nignore = [0]",
            "[forward.auto]\nmax = 65536",
            "[[forward.manual]]\ncontainer = 0",
            "[[forward.manual]]\ncontainer = 80\nrequire_local = true",
            "[[forward.manual]]\ncontainer = 80\nprotocol = 'tcp'",
            "[compose]\nwarn_on_relocation = true",
            "[[compose.published_ports]]\nservice = 'app'\ntarget = 80\nprotocol = 'tcp'\nhost = 8080",
            "[compose.clone_isolation]\nenabled = true",
        ] {
            assert!(
                toml::from_str::<RawDecuneConfig>(&format!("version = 1\n{input}")).is_err(),
                "{input}"
            );
        }
    }

    #[test]
    fn image_mode_ignores_global_compose_and_service_qualified_forwards_only() {
        let input = r#"
[[forward.manual]]
container = 3000

[[forward.manual]]
container = 3001
service = "app"

[compose]
relocate_ports = true
rewrite_container_names = true
"#;
        let global = layer(input, ConfigPathOrigin::Global, None).unwrap();
        assert_eq!(global.ports.len(), 1);
        let LayerManualPort::Add(port) = &global.ports[0] else {
            panic!("expected a manual forward");
        };
        assert_eq!(port.container, 3000);
        assert_eq!(global.compose, LayerCompose::default());
        assert!(layer(input, ConfigPathOrigin::Project, None).is_err());
        assert!(layer("[compose]", ConfigPathOrigin::Project, None).is_err());
    }

    #[test]
    fn global_pool_requires_project_subnets_to_take_effect() {
        let global = layer(
            "[compose.subnets]\npool = '10.224.1.9/16'",
            ConfigPathOrigin::Global,
            Some("app"),
        )
        .unwrap();
        let global_only = resolve_config(ConfigMergeInput {
            global: Some(global.clone()),
            ..Default::default()
        });
        assert_eq!(
            *global_only.compose.clone_isolation,
            crate::config::resolved::ResolvedComposeCloneIsolation::default()
        );

        let project = layer(
            "[compose.subnets]\nprefix = 24",
            ConfigPathOrigin::Project,
            Some("app"),
        )
        .unwrap();
        let missing_pool = resolve_config(ConfigMergeInput {
            project: Some(project.clone()),
            ..Default::default()
        });
        assert!(
            missing_pool
                .validate()
                .unwrap_err()
                .to_string()
                .contains("requires a pool")
        );
        let config = resolve_config(ConfigMergeInput {
            global: Some(global),
            project: Some(project),
            ..Default::default()
        });
        config.validate().unwrap();
        assert_eq!(
            config.compose.clone_isolation.networks.subnet_pool,
            Ipv4Cidr::parse("10.224.0.0/16")
        );
        assert!(!config.compose.published_ports.automatic_relocation);
    }

    #[test]
    fn source_priority_and_record_order_survive_primary_alias_override() {
        let global = layer(
            "[[forward.manual]]\ncontainer = 80\nhost = 8080",
            ConfigPathOrigin::Global,
            Some("app"),
        )
        .unwrap();
        let project = layer(
            "[[forward.manual]]\ncontainer = 81\nhost = 8080\n[[forward.manual]]\nservice = 'app'\ncontainer = 80\nhost_ip = 'localhost'\nhost = 8080",
            ConfigPathOrigin::Project, Some("app"),
        ).unwrap();
        let config = resolve_config(ConfigMergeInput {
            global: Some(global),
            project: Some(project),
            ..Default::default()
        });
        let resolved =
            crate::docker::ports::resolve_forward_ports_with(&config.ports.entries, |_, _| {
                Ok(true)
            })
            .unwrap();
        assert_eq!(
            resolved
                .iter()
                .map(|port| (port.container, port.host))
                .collect::<Vec<_>>(),
            [(81, 8080), (80, 8081)]
        );
        assert!(resolved.iter().all(|port| port.service.is_none()));
    }

    #[test]
    fn manual_removal_matches_explicit_primary_and_cli_can_restore_it() {
        let devcontainer = crate::devcontainer::metadata::parse_metadata(serde_json::json!({
            "dockerComposeFile": "compose.yaml",
            "service": "app",
            "forwardPorts": ["app:3000"]
        }))
        .unwrap()
        .to_config_layer()
        .unwrap();
        let project = layer(
            "[[forward.manual]]\ncontainer = 3000\nhost_ip = 'localhost'\nremove = true",
            ConfigPathOrigin::Project,
            Some("app"),
        )
        .unwrap();
        let input = ConfigMergeInput {
            devcontainer: Some(devcontainer),
            project: Some(project),
            ..Default::default()
        };
        assert_eq!(resolve_config(input.clone()).ports.entries, Vec::new());

        let cli = layer(
            "[[forward.manual]]\ncontainer = 3000\nhost = 8080",
            ConfigPathOrigin::Project,
            Some("app"),
        )
        .unwrap();
        let config = resolve_config(ConfigMergeInput {
            cli: Some(cli),
            ..input
        });
        assert_eq!(config.ports.entries[0].host, Some(8080));
    }
}
