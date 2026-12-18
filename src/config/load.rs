use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

use anyhow::{Result, anyhow};
use toml::{Spanned, Value};

use super::{
    ConfigLayer,
    layer::{
        LayerDevcontainerMetadata, LayerDotfile, LayerFeature, LayerHook, LayerHooks, LayerMount,
        MountSource, feature_merge_identity,
    },
    network::apply_network,
    path::ConfigPathOrigin,
    resolved::HostPermissions,
    schema::{Access, Dotfile, Hooks, Mount, RawDecuneConfig, Setting},
    types::{Command, DotfileConflict, HookLocation},
};
use crate::{devcontainer::features::parse_feature_ref_from_devcontainer_dir, error::ResultExt};

#[derive(Debug)]
pub(crate) struct ConfigFile {
    pub(crate) layer: ConfigLayer,
    pub(crate) use_global_config: bool,
}

pub(crate) fn load_config_file(
    path: impl AsRef<Path>,
    origin: ConfigPathOrigin,
    primary: Option<&str>,
) -> Result<ConfigFile> {
    let path = path.as_ref();
    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(ConfigFile {
                layer: ConfigLayer::default(),
                use_global_config: true,
            });
        }
        Err(error) => return Err(error).with_path_context("read decune config file", path),
    };
    parse_config_str(&contents, path, origin, primary)
}

struct Source<'a> {
    path: &'a Path,
    contents: &'a str,
    origin: ConfigPathOrigin,
}

impl Source<'_> {
    fn location(&self, offset: usize) -> String {
        let before = self.contents.get(..offset).unwrap_or(self.contents);
        let line = before.bytes().filter(|byte| *byte == b'\n').count() + 1;
        let column = before
            .rsplit('\n')
            .next()
            .unwrap_or_default()
            .chars()
            .count()
            + 1;
        format!("{}:{line}:{column}", self.path.display())
    }

    fn error(&self, offset: usize, expected: &str) -> anyhow::Error {
        anyhow!(
            "Invalid decune config file {}: expected {expected}",
            self.location(offset)
        )
    }

    fn validate_source(&self, path: &str, offset: usize) -> Result<()> {
        if path.is_empty()
            || (self.origin == ConfigPathOrigin::Global
                && !Path::new(path).is_absolute()
                && path != "~"
                && !path.starts_with("~/")
                && !path.starts_with("${"))
        {
            return Err(self.error(
                offset,
                "a nonempty host path (absolute or under ~ in global config)",
            ));
        }
        Ok(())
    }

    fn features(
        &self,
        entries: BTreeMap<String, Spanned<Setting<BTreeMap<String, Value>>>>,
    ) -> Result<Vec<LayerFeature>> {
        let mut seen = BTreeSet::new();
        let mut features = Vec::new();
        for (id, record) in entries {
            let at = record.span().start;
            let reference = parse_feature_ref_from_devcontainer_dir(&id, Path::new(".")).map_err(
                |_invalid_reference| {
                    self.error(
                        at,
                        "an OCI Feature reference or a ./ path inside the devcontainer directory",
                    )
                },
            )?;
            let mut feature = LayerFeature::new(id);
            let identity = match record.into_inner() {
                Setting::Remove => {
                    if !feature.id.starts_with("./") && reference.canonical_id() != feature.id {
                        return Err(self.error(
                            at,
                            "a lowercase canonical Feature ID without a tag or digest for removal",
                        ));
                    }
                    feature.enabled = false;
                    feature.canonical_id.clone()
                }
                Setting::Set(options) => {
                    if options
                        .values()
                        .any(|v| !matches!(v, Value::String(_) | Value::Boolean(_)))
                    {
                        return Err(self.error(at, "string or boolean Feature options"));
                    }
                    feature.options = options;
                    feature_merge_identity(&feature.id)
                }
            };
            if !seen.insert(identity) {
                return Err(self.error(at, "distinct normalized Feature references"));
            }
            features.push(feature);
        }
        Ok(features)
    }

    fn dotfile(
        &self,
        (target, record): (String, Spanned<Setting<Dotfile>>),
    ) -> Result<LayerDotfile> {
        let at = record.span().start;
        if target.is_empty()
            || target.starts_with('/')
            || target.split('/').any(|part| part == "..")
        {
            return Err(self.error(at, "a home-relative dotfile target without .."));
        }
        let value = match record.into_inner() {
            Setting::Remove => {
                return Ok(LayerDotfile {
                    source: None,
                    target,
                    read_only: true,
                    resolve_symlink: true,
                    on_conflict: DotfileConflict::default(),
                    origin: self.origin.at(self.location(at)),
                });
            }
            Setting::Set(value) => value,
        };
        self.validate_source(&value.source, at)?;
        Ok(LayerDotfile {
            source: Some(value.source),
            target,
            read_only: !matches!(value.access, Some(Access::Rw)),
            resolve_symlink: value.resolve_symlink.unwrap_or(true),
            on_conflict: value.on_conflict,
            origin: self.origin.at(self.location(at)),
        })
    }

    fn mount(&self, (target, record): (String, Spanned<Setting<Mount>>)) -> Result<LayerMount> {
        let at = record.span().start;
        if !target.starts_with('/') && !target.starts_with("${") {
            return Err(self.error(at, "an absolute mount target"));
        }
        let (kind, read_only) = match record.into_inner() {
            Setting::Remove => (None, false),
            Setting::Set(Mount::Bind {
                bind,
                access,
                create_dir,
                resolve_symlink,
            }) => {
                self.validate_source(&bind, at)?;
                (
                    Some(MountSource::Bind {
                        source: bind,
                        create_dir: create_dir.unwrap_or(false),
                        resolve_symlink: resolve_symlink.unwrap_or(true),
                    }),
                    !matches!(access, Some(Access::Rw)),
                )
            }
            Setting::Set(Mount::Volume { volume, access }) if !volume.is_empty() => (
                Some(MountSource::Volume(Some(volume))),
                matches!(access, Some(Access::Ro)),
            ),
            Setting::Set(Mount::Anonymous {
                anonymous: true,
                access,
            }) => (
                Some(MountSource::Volume(None)),
                matches!(access, Some(Access::Ro)),
            ),
            Setting::Set(_) => {
                return Err(self.error(at, "a nonempty volume name or anonymous = true"));
            }
        };
        Ok(LayerMount {
            target,
            origin: self.origin.at(self.location(at)),
            kind,
            read_only,
        })
    }

    fn hooks(
        &self,
        entries: Vec<Spanned<LayerHook>>,
        default: HookLocation,
    ) -> Result<Vec<LayerHook>> {
        entries
            .into_iter()
            .map(|entry| {
                let at = entry.span().start;
                let mut hook = entry.into_inner();
                let empty = match &hook.command {
                    Command::Shell(command) => command.trim().is_empty(),
                    Command::Args(args) => args.first().is_none_or(|arg| arg.trim().is_empty()),
                };
                if empty {
                    return Err(self.error(
                        at,
                        "a nonempty hook command string or argv starting with a program name",
                    ));
                }
                let location = hook.location.unwrap_or(default);
                if default == HookLocation::Host && location != HookLocation::Host {
                    return Err(self.error(at, "where = 'host' for initialize hooks"));
                }
                if location == HookLocation::Host && hook.user.is_some() {
                    return Err(self.error(at, "a host hook without user"));
                }
                if location == HookLocation::Container
                    && (hook
                        .user
                        .as_ref()
                        .is_some_and(|user| user.trim().is_empty())
                        || hook
                            .workdir
                            .as_ref()
                            .is_some_and(|dir| !dir.starts_with('/')))
                {
                    return Err(self.error(
                        at,
                        "a nonempty container user and an absolute container workdir",
                    ));
                }
                hook.location = hook.location.filter(|location| *location != default);
                hook.user = hook.user.filter(|user| user != "remote");
                Ok(hook)
            })
            .collect()
    }

    fn hook_stages(&self, hooks: Hooks) -> Result<LayerHooks> {
        use HookLocation::{Container, Host};
        Ok(LayerHooks {
            before_initialize: self.hooks(hooks.before_initialize, Host)?,
            after_initialize: self.hooks(hooks.after_initialize, Host)?,
            before_on_create: self.hooks(hooks.before_on_create, Container)?,
            after_on_create: self.hooks(hooks.after_on_create, Container)?,
            before_update_content: self.hooks(hooks.before_update_content, Container)?,
            after_update_content: self.hooks(hooks.after_update_content, Container)?,
            before_post_create: self.hooks(hooks.before_post_create, Container)?,
            after_post_create: self.hooks(hooks.after_post_create, Container)?,
            before_post_start: self.hooks(hooks.before_post_start, Container)?,
            after_post_start: self.hooks(hooks.after_post_start, Container)?,
            before_post_attach: self.hooks(hooks.before_post_attach, Container)?,
            after_post_attach: self.hooks(hooks.after_post_attach, Container)?,
        })
    }
}

pub(super) fn parse_config_str(
    contents: &str,
    path: &Path,
    origin: ConfigPathOrigin,
    primary: Option<&str>,
) -> Result<ConfigFile> {
    let source = Source {
        path,
        contents,
        origin,
    };
    let raw: RawDecuneConfig = toml::from_str(contents).map_err(|error: toml::de::Error| {
        let at = error.span().map_or(0, |span| span.start);
        source.error(at, expected_format(error.message()))
    })?;
    if raw.version.get_ref().as_integer() != Some(1) {
        return Err(source.error(raw.version.span().start, "version = 1 (integer)"));
    }
    if origin == ConfigPathOrigin::Global
        && let Some(setting) = &raw.use_global_config
    {
        return Err(source.error(
            setting.span().start,
            "use_global_config only in project config",
        ));
    }
    let host = raw
        .host
        .map(|record| {
            let at = record.span().start;
            match (origin, record.into_inner()) {
                (ConfigPathOrigin::Global, Setting::Set(host)) => Ok(HostPermissions {
                    git_user: host.git_user,
                    git_https: host.git_https,
                    ssh_agent: host.ssh_agent,
                    github_cli: host.github_cli,
                }),
                (ConfigPathOrigin::Project, Setting::Remove) => Ok(HostPermissions::default()),
                (ConfigPathOrigin::Project, _) => {
                    Err(source.error(at, "host = false in project config"))
                }
                (ConfigPathOrigin::Global, _) => {
                    Err(source.error(at, "a [host] table in global config"))
                }
            }
        })
        .transpose()?;
    let shell = raw
        .session
        .shell
        .map(|record| {
            let at = record.span().start;
            match record.into_inner() {
                Setting::Set(value) if value.trim().is_empty() => {
                    Err(source.error(at, "a nonempty session.shell or false"))
                }
                Setting::Set(value) => Ok(Setting::Set(value.trim().to_owned())),
                Setting::Remove => Ok(Setting::Remove),
            }
        })
        .transpose()?;
    let mut layer = ConfigLayer {
        shell,
        features: source.features(raw.features)?,
        dotfiles: raw
            .dotfiles
            .into_iter()
            .map(|entry| source.dotfile(entry))
            .collect::<Result<_>>()?,
        mounts: raw
            .mounts
            .into_iter()
            .map(|entry| source.mount(entry))
            .collect::<Result<_>>()?,
        container_cli: raw.session.container_cli,
        devcontainer: Some(LayerDevcontainerMetadata {
            container_env: raw.container_env,
            remote_env: raw.remote_env,
            ..LayerDevcontainerMetadata::default()
        }),
        host,
        hooks: source.hook_stages(raw.hooks)?,
        ..ConfigLayer::default()
    };
    apply_network(&mut layer, raw.forward, raw.compose, origin, primary)
        .map_err(|error| source.error(error.span.map_or(0, |span| span.start), error.expected))?;
    Ok(ConfigFile {
        layer,
        use_global_config: raw.use_global_config.is_none_or(Spanned::into_inner),
    })
}

fn expected_format(message: &str) -> &'static str {
    if message.starts_with("missing field `version`") {
        "version = 1 (integer)"
    } else if message.starts_with("unknown field") {
        "a supported decune config key at this location"
    } else if message.starts_with("duplicate key") {
        "each key only once"
    } else if message.ends_with("`off`, `read-only`, `read-write`") {
        "git_https set to off, read-only or read-write"
    } else if message.ends_with("`off`, `auto`, `required`") {
        "ssh_agent set to off, auto or required"
    } else if message.ends_with("`notify`, `silent`, `ignore`, `off`") {
        "forward.auto.mode set to notify, silent, ignore or off"
    } else if message.ends_with("`fail`, `replace-symlink`, `backup`") {
        "on_conflict set to fail, replace-symlink or backup"
    } else if message.ends_with("`ro` or `rw`") {
        "access set to ro or rw"
    } else if message.ends_with("a shell command string or an array of arguments")
        || message.starts_with("missing field `command`")
    {
        "a shell command string or an array of arguments"
    } else if message.ends_with("a mount with exactly one of bind, volume or anonymous = true") {
        "a mount with exactly one of bind, volume or anonymous = true"
    } else if message.ends_with("a setting or false") {
        "a valid setting or false to remove it"
    } else if message.contains("expected a nonzero u16")
        || message.contains("expected a nonzero 16-bit unsigned integer")
    {
        "a port number from 1 to 65535"
    } else if message.ends_with("expected a string") {
        "a string"
    } else if message.ends_with("expected a boolean") || message.ends_with("expected a bool") {
        "a boolean"
    } else {
        "valid TOML with version = 1 and the documented field types"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConfigMergeInput, resolve_config, types::GitHttpsMode};
    use ConfigPathOrigin::{Global, Project};

    #[test]
    fn documented_configurations_load() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/config");
        let global = load_config_file(root.join("global/config.toml"), Global, None).unwrap();
        let project = load_config_file(root.join("project/config.toml"), Project, None).unwrap();
        let config = resolve_config(ConfigMergeInput {
            global: Some(global.layer),
            project: Some(project.layer),
            ..Default::default()
        });
        assert!(config.host.git_user);
        assert_eq!(config.host.git_https, GitHttpsMode::ReadOnly);
        assert!(!config.host.github_cli);
        assert_eq!(config.session.shell.as_deref(), Some("/bin/zsh"));
        assert_eq!(config.devcontainer.container_env["APP_ENV"], "development");
        assert_eq!(config.devcontainer.remote_env["EDITOR"], "nvim");
        assert_eq!(
            config.devcontainer.remote_env["PATH"],
            "${containerEnv:PATH}:/workspace/bin"
        );
        assert_eq!(
            config.features[0].id,
            "ghcr.io/devcontainers/features/github-cli:1"
        );
        assert_eq!(config.ports.entries[0].host, Some(8080));
        assert_eq!(config.ports.auto.ignore, [5432]);
        assert_eq!(
            config.hooks.after_post_create[0].command,
            Command::Args(vec!["./scripts/setup.sh".into(), "two words".into()])
        );
        let compose =
            load_config_file(root.join("compose/config.toml"), Project, Some("app")).unwrap();
        let config = resolve_config(ConfigMergeInput {
            project: Some(compose.layer),
            ..Default::default()
        });
        config.validate().unwrap();
        assert!(config.compose.published_ports.automatic_relocation);
        assert_eq!(config.compose.published_ports.mappings[0].host, 1502);
        assert_eq!(
            config.compose.clone_isolation.endpoints[0].env,
            "AGENT_ENDPOINT"
        );
    }

    #[test]
    fn missing_file_inherits_without_granting_permissions() {
        let directory = tempfile::tempdir().unwrap();
        for origin in [Project, Global] {
            let file =
                load_config_file(directory.path().join("config.toml"), origin, None).unwrap();
            assert!(file.use_global_config);
            assert_eq!(file.layer, ConfigLayer::default());
        }
    }

    #[test]
    fn rejects_invalid_input_without_echoing_source() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        for input in [
            "",
            "version = 0",
            "version = 2",
            "version = '1'",
            "version = 1.0",
            "version = true",
            "version = [ 'private-marker'",
            "version = 1\nunknown = 'private-marker'",
            "version = 1\n[container_env]\nKEY = ['private-marker']",
            "version = 1\n[remote_env]\nKEY = 1234",
            "version = 1\n[host]\ngit_https = 'private-marker'",
            "version = 1\n[session]\nunknown = 'private-marker'",
            "version = 1\n[[hooks.before_initialize]]\ncommand = 'private-marker'\nextra = true",
        ] {
            fs::write(&path, input).unwrap();
            let error = load_config_file(&path, Global, None).unwrap_err();
            let message = format!("{error:#}");
            assert!(
                message.contains(&format!("{}:", path.display())),
                "{message}"
            );
            assert!(message.contains("expected"), "{message}");
            assert!(
                !message.contains("private-marker")
                    && !message.contains("1234")
                    && !message.contains('\n'),
                "{message}"
            );
        }
    }

    #[test]
    fn host_and_hook_diagnostics_name_the_expected_field_format() {
        for (input, expected) in [
            (
                "[host]\ngit_https = 'private-marker'",
                "off, read-only or read-write",
            ),
            (
                "[host]\nssh_agent = 'private-marker'",
                "off, auto or required",
            ),
            ("[host]\ngithub_cli = 'private-marker'", "a boolean"),
            (
                "[[hooks.before_initialize]]\ncommand = ['private-marker', 1]",
                "a shell command string or an array of arguments",
            ),
        ] {
            let message = parse_config_str(
                &format!("version = 1\n{input}"),
                Path::new("config.toml"),
                Global,
                None,
            )
            .unwrap_err()
            .to_string();
            assert!(message.contains("config.toml:3:"), "{message}");
            assert!(message.contains(expected), "{message}");
            assert!(!message.contains("private-marker"), "{message}");
        }
    }

    #[test]
    fn version_diagnostic_names_the_required_integer_even_for_other_toml_types() {
        for input in [
            "version = true",
            "version = 'private-marker'",
            "version = 1.0",
        ] {
            let message = parse_config_str(input, Path::new("config.toml"), Project, None)
                .unwrap_err()
                .to_string();
            assert!(
                message.contains("config.toml:1:11: expected version = 1 (integer)"),
                "{message}"
            );
            assert!(!message.contains("private-marker"));
        }
    }

    #[test]
    fn invalid_placement_and_conflicts_are_rejected_before_execution() {
        let path = Path::new("config.toml");
        for (origin, body) in [
            (Project, "host = true"),
            (Project, "[host]"),
            (Project, "[host]\ngit_user = false"),
            (Global, "host = false"),
            (Global, "use_global_config = true"),
            (Global, "[dotfiles]\n'x' = { source = './x' }"),
            (Project, "[session]\nshell = '  '"),
            (Project, "[session]\nshell = true"),
            (Project, "[features]\n'ghcr.io/example/tool:1' = false"),
            (Project, "[features]\n'ghcr.io/example/tool' = true"),
            (Project, "[features]\n'ghcr.io/example/tool' = { n = 1 }"),
            (
                Project,
                "[features]\n'ghcr.io/example/tool' = {}\n'GHCR.IO/EXAMPLE/tool:latest' = {}",
            ),
            (
                Project,
                "[features]\n'./tool//sub' = {}\n'./tool/./sub' = false",
            ),
            (
                Project,
                "[mounts]\n'/x' = { volume = 'cache', create_dir = false }",
            ),
            (
                Project,
                "[mounts]\n'/x' = { volume = 'cache', bind = './data' }",
            ),
            (Project, "[mounts]\n'/x' = { anonymous = false }"),
            (Project, "[mounts]\n'/x' = { bind = '' }"),
            (Project, "[dotfiles]\n'x' = { access = 'rw' }"),
            (
                Project,
                "[dotfiles]\n'x' = { source = 'a', on_conflict = 'other' }",
            ),
            (
                Project,
                "[[hooks.before_initialize]]\ncommand = 'cmd'\nwhere = 'container'",
            ),
            (
                Project,
                "[[hooks.before_initialize]]\ncommand = 'cmd'\nuser = 'root'",
            ),
            (
                Project,
                "[[hooks.after_post_start]]\ncommand = 'cmd'\nworkdir = 'rel'",
            ),
            (Project, "[[hooks.after_post_start]]\ncommand = []"),
            (Project, "[[hooks.after_post_start]]\ncommand = ['', 'x']"),
            (
                Project,
                "[[hooks.after_post_start]]\ncommand = 'cmd'\nshell = true",
            ),
        ] {
            let input = format!("version = 1\n{body}");
            let err = parse_config_str(&input, path, origin, None).expect_err(body);
            assert!(err.to_string().contains("config.toml:"), "{err}");
        }
    }
}
