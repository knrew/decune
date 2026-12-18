use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    path::PathBuf,
    str::FromStr,
};

use anyhow::{Context, Result, bail};
use clap::{Args, CommandFactory, Parser, Subcommand, error::ErrorKind};

use crate::clean::{CleanOptions, CleanOutputOptions, CleanSafetyOptions, CleanScopeOptions};
use crate::config::{
    layer::{
        ConfigLayer, LayerAutoPorts, LayerCompose, LayerComposePublishedPorts, LayerManualPort,
        LayerPort,
    },
    ports::{PortSpecSegments, split_port_spec},
    types::{DEFAULT_PORT_HOST_IP, PortProtocol},
};
use crate::down::{DownOptions, RemoveOptions, RemoveTarget, WorkspaceTarget};
use crate::exec::ExecOptions;
use crate::ports::PortsOptions;
use crate::status::StatusOptions;
use crate::up::{
    UpBuildOptions, UpConfigOptions, UpOptions, UpReuseOptions, run_attached_up, run_detached_up,
};
use crate::workspace::WorkspaceId;

const AGENT_SKILL: &str = include_str!("../skills/decune/SKILL.md");

#[derive(Debug, Parser)]
#[command(
    name = "decune",
    version = env!("DECUNE_DISPLAY_VERSION"),
    arg_required_else_help = true,
    args_conflicts_with_subcommands = true,
    about = "Run dev containers from the command line."
)]
struct Cli {
    /// Print the agent skill document and exit.
    #[arg(long)]
    skill: bool,
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug)]
enum CliAction {
    Skill,
    Command(Commands),
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Create or start a dev container and attach to a shell.
    Up(UpArgs),
    /// Recreate a dev container.
    Rebuild(RebuildArgs),
    /// Run a command in the dev container with the shell environment of the last up.
    Exec(ExecArgs),
    /// Stop a managed dev container.
    Down(DownArgs),
    /// Show managed dev environment status.
    Status(StatusArgs),
    /// List active host port usage.
    Ports(PortsArgs),
    /// Remove a managed dev environment.
    ///
    /// Removing a managed named volume deletes all its data.
    #[command(visible_alias = "rm")]
    Remove(RemoveArgs),
    /// Remove stale decune-managed data.
    Clean(CleanArgs),
}

#[derive(Debug, Args)]
struct UpArgs {
    #[command(flatten)]
    config: CliConfigArgs,
    #[command(flatten)]
    startup: UpStartupArgs,
    #[command(flatten)]
    build: UpBuildArgs,
    #[command(flatten)]
    forwarding: UpForwardingArgs,
    /// Add a TCP forward with priority over forward.manual. Incompatible with --detach.
    #[arg(short = 'p', long = "port", value_name = "SPEC")]
    ports: Vec<ManualPort>,
    /// Workspace directory.
    #[arg(default_value = ".", value_name = "WORKSPACE")]
    workspace: PathBuf,
}

#[derive(Debug, Args)]
struct CliConfigArgs {
    /// Devcontainer metadata file.
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
    /// Skip the global config, including all host integration permissions.
    #[arg(long)]
    no_global_config: bool,
}

#[derive(Debug, Args)]
struct UpStartupArgs {
    /// Start without a shell. Port forwarding, Git HTTPS and GitHub authentication end on exit.
    #[arg(long)]
    detach: bool,
    /// Recreate an existing container while preserving managed volumes.
    #[arg(long)]
    rebuild: bool,
}

#[derive(Debug, Args)]
struct UpBuildArgs {
    /// Do not use build cache for Dockerfile, Compose service, or Feature layer builds.
    #[arg(long)]
    no_cache: bool,
    /// Pull the base image or Compose service images before create or build.
    #[arg(long)]
    pull: bool,
}

#[derive(Debug, Args)]
struct RebuildBuildArgs {
    /// Do not use build cache for Dockerfile, Compose service, or Feature layer builds.
    #[arg(long)]
    no_cache: bool,
    /// Pull the base image or Compose service images before create or build.
    #[arg(long)]
    pull: bool,
    /// Resolve Feature references without using the lock file.
    #[arg(long)]
    update_features: bool,
}

#[derive(Debug, Args)]
struct UpForwardingArgs {
    /// Disable automatic TCP port detection, overriding forward.auto.mode.
    #[arg(long)]
    no_auto_forward: bool,
    /// Enable automatic relocation of conflicting Compose ports (`compose.relocate_ports`).
    #[arg(long, conflicts_with = "no_automatic_published_port_relocation")]
    automatic_published_port_relocation: bool,
    /// Disable automatic relocation of conflicting Compose ports (`compose.relocate_ports`).
    #[arg(long, conflicts_with = "automatic_published_port_relocation")]
    no_automatic_published_port_relocation: bool,
}

#[derive(Debug, Args)]
struct RebuildArgs {
    #[command(flatten)]
    config: CliConfigArgs,
    #[command(flatten)]
    build: RebuildBuildArgs,
    #[command(flatten)]
    forwarding: UpForwardingArgs,
    /// Start without a shell. Port forwarding, Git HTTPS and GitHub authentication end on exit.
    #[arg(long)]
    detach: bool,
    /// Add a TCP forward with priority over forward.manual. Incompatible with --detach.
    #[arg(short = 'p', long = "port", value_name = "SPEC")]
    ports: Vec<ManualPort>,
    /// Workspace directory.
    #[arg(default_value = ".", value_name = "WORKSPACE")]
    workspace: PathBuf,
}

#[derive(Debug, Args)]
struct ExecArgs {
    /// Workspace directory.
    #[arg(default_value = ".", value_name = "WORKSPACE")]
    workspace: PathBuf,
    /// Command and its arguments to run in the container, placed after `--`.
    #[arg(last = true, required = true, value_name = "COMMAND")]
    command: Vec<String>,
}

#[derive(Debug, Args)]
struct DownArgs {
    /// Graceful stop timeout in seconds.
    #[arg(long, default_value_t = 10, value_name = "SECONDS")]
    timeout: u64,
    #[command(flatten)]
    selector: WorkspaceSelector,
}

#[derive(Debug, Args)]
struct WorkspaceSelector {
    /// Workspace directory. Defaults to the current directory if no other target is specified.
    #[arg(value_name = "WORKSPACE")]
    workspace: Option<PathBuf>,
    /// Full workspace id shown by `decune status`. Works even if the directory is gone.
    #[arg(long, value_name = "ID", conflicts_with = "workspace")]
    workspace_id: Option<WorkspaceId>,
}

impl From<WorkspaceSelector> for WorkspaceTarget {
    fn from(selector: WorkspaceSelector) -> Self {
        match selector.workspace_id {
            Some(id) => Self::Id(id),
            None => Self::Path(selector.workspace.unwrap_or_else(|| PathBuf::from("."))),
        }
    }
}

#[derive(Debug, Args)]
struct StatusArgs {
    /// Workspace directory.
    #[arg(value_name = "WORKSPACE")]
    workspace: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct PortsArgs {
    /// List ports for all decune-managed workspaces.
    #[arg(long, conflicts_with = "workspace")]
    all: bool,
    /// Output active ports as JSON.
    #[arg(long)]
    json: bool,
    /// Workspace directory. Defaults to the current directory unless --all is used.
    #[arg(value_name = "WORKSPACE")]
    workspace: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct RemoveArgs {
    /// Remove decune generated workspace images.
    #[arg(long)]
    images: bool,
    /// Remove resources without confirmation.
    #[arg(long)]
    no_confirm: bool,
    /// Remove all decune-managed workspace environments.
    #[arg(long, conflicts_with_all = ["workspace", "workspace_id"])]
    all_workspaces: bool,
    #[command(flatten)]
    selector: WorkspaceSelector,
}

#[derive(Debug, Args)]
struct CleanArgs {
    #[command(flatten)]
    safety: CleanSafetyArgs,
    #[command(flatten)]
    output: CleanOutputArgs,
    #[command(flatten)]
    scope: CleanScopeArgs,
}

#[derive(Debug, Args)]
struct CleanSafetyArgs {
    /// Show cleanup candidates without removing decune-managed data.
    #[arg(long)]
    dry_run: bool,
    /// Remove decune-managed data without confirmation.
    #[arg(long)]
    no_confirm: bool,
}

#[derive(Debug, Args)]
struct CleanOutputArgs {
    /// Output cleanup candidates as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct CleanScopeArgs {
    /// Also remove the shared Feature archive cache.
    #[arg(long)]
    include_feature_cache: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ManualPort {
    container: u16,
    host: Option<u16>,
    host_ip: String,
    protocol: PortProtocol,
}

impl FromStr for ManualPort {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        parse_manual_port(value)
    }
}

pub(crate) async fn run() -> Result<i32> {
    let args = std::env::args_os().collect::<Vec<_>>();
    if is_standalone_version_request(&args) {
        println!("decune {}", crate::version::display_version());
        return Ok(0);
    }

    match parse_cli(&args).unwrap_or_else(|error| error.exit()) {
        CliAction::Skill => {
            io::stdout()
                .write_all(AGENT_SKILL.as_bytes())
                .context("write the agent skill document to stdout")?;
            Ok(0)
        }
        CliAction::Command(command) => run_command(command).await,
    }
}

fn parse_cli(args: &[OsString]) -> std::result::Result<CliAction, clap::Error> {
    // clap handles `--help` and `--version` immediately and discards a trailing `--`.
    if args.len() > 2
        && args
            .iter()
            .skip(1)
            .take_while(|arg| *arg != "--" && arg.as_encoded_bytes().starts_with(b"-"))
            .any(|arg| arg == "--skill")
    {
        return Err(Cli::command().error(
            ErrorKind::ArgumentConflict,
            "decune --skill does not accept additional arguments",
        ));
    }

    let cli = Cli::try_parse_from(args).map_err(|error| suggest_exec_separator(args, error))?;
    match cli.command {
        Some(command) => Ok(CliAction::Command(command)),
        None if cli.skill => Ok(CliAction::Skill),
        None => Err(Cli::command().error(ErrorKind::MissingSubcommand, "a command is required")),
    }
}

/// Replaces the usage error of `decune exec` without `--` with one that shows where the
/// command goes.
///
/// Without `--`, clap reads the first word of the command as the workspace and reports either
/// a missing command or an unexpected argument, neither of which says that the command has to
/// follow `--`.
fn suggest_exec_separator(args: &[OsString], error: clap::Error) -> clap::Error {
    let is_exec = args.get(1).is_some_and(|command| command == "exec");
    let has_separator = args.iter().skip(2).any(|argument| argument == "--");
    let is_missing_or_unexpected = matches!(
        error.kind(),
        ErrorKind::MissingRequiredArgument | ErrorKind::UnknownArgument
    );
    if !is_exec || has_separator || !is_missing_or_unexpected {
        return error;
    }

    let mut command = Cli::command();
    command.build();
    let Some(exec) = command.find_subcommand_mut("exec") else {
        return error;
    };
    exec.error(
        ErrorKind::MissingRequiredArgument,
        "put the command after `--`, for example `decune exec -- npm test`",
    )
}

async fn run_command(command: Commands) -> Result<i32> {
    match command {
        Commands::Up(args) => run_up(args).await,
        Commands::Rebuild(args) => run_rebuild(args).await,
        Commands::Exec(args) => run_exec(args).await,
        Commands::Down(args) => run_down(args).await,
        Commands::Status(args) => run_status(args).await,
        Commands::Ports(args) => run_ports(args).await,
        Commands::Remove(args) => run_remove(args).await,
        Commands::Clean(args) => run_clean(args).await,
    }
}

async fn run_up(args: UpArgs) -> Result<i32> {
    let UpArgs {
        config,
        startup,
        build,
        forwarding,
        ports,
        workspace,
    } = args;

    reject_detached_cli_ports(startup.detach, &ports)?;

    let options = UpOptions {
        workspace,
        config_path: config.config,
        cli_layer: cli_config_layer(ports, forwarding.into()),
        config: UpConfigOptions {
            skip_global_config: config.no_global_config,
        },
        build: UpBuildOptions {
            pull: build.pull,
            no_cache: build.no_cache,
            update_features: false,
        },
        reuse: UpReuseOptions {
            rebuild: startup.rebuild,
        },
    };

    if startup.detach {
        run_detached_up(options).await?;
        return Ok(0);
    }

    run_attached_up(options).await
}

async fn run_rebuild(args: RebuildArgs) -> Result<i32> {
    let detach = args.detach;
    let options = rebuild_up_options_from_args(args)?;

    if detach {
        run_detached_up(options).await?;
        return Ok(0);
    }

    run_attached_up(options).await
}

fn rebuild_up_options_from_args(args: RebuildArgs) -> Result<UpOptions> {
    let RebuildArgs {
        config,
        build,
        forwarding,
        detach,
        ports,
        workspace,
    } = args;

    reject_detached_cli_ports(detach, &ports)?;

    Ok(UpOptions {
        workspace,
        config_path: config.config,
        cli_layer: cli_config_layer(ports, forwarding.into()),
        config: UpConfigOptions {
            skip_global_config: config.no_global_config,
        },
        build: UpBuildOptions {
            pull: build.pull,
            no_cache: build.no_cache,
            update_features: build.update_features,
        },
        reuse: UpReuseOptions { rebuild: true },
    })
}

async fn run_exec(args: ExecArgs) -> Result<i32> {
    let ExecArgs { workspace, command } = args;

    crate::exec::run_exec(ExecOptions { workspace, command }).await
}

async fn run_down(args: DownArgs) -> Result<i32> {
    crate::down::run_down(DownOptions {
        target: args.selector.into(),
        timeout_seconds: args.timeout,
    })
    .await?;
    Ok(0)
}

async fn run_ports(args: PortsArgs) -> Result<i32> {
    let PortsArgs {
        all,
        json,
        workspace,
    } = args;

    crate::ports::run_ports(PortsOptions {
        workspace,
        all,
        json,
    })
    .await?;
    Ok(0)
}

async fn run_status(args: StatusArgs) -> Result<i32> {
    crate::status::run_status(StatusOptions {
        workspace: args.workspace,
    })
    .await?;
    Ok(0)
}

async fn run_remove(args: RemoveArgs) -> Result<i32> {
    crate::down::run_remove(args.into()).await?;
    Ok(0)
}

impl From<RemoveArgs> for RemoveOptions {
    fn from(args: RemoveArgs) -> Self {
        let target = if args.all_workspaces {
            RemoveTarget::AllWorkspaces
        } else {
            RemoveTarget::Workspace(args.selector.into())
        };
        Self {
            target,
            images: args.images,
            no_confirm: args.no_confirm,
        }
    }
}

async fn run_clean(args: CleanArgs) -> Result<i32> {
    crate::clean::run_clean(CleanOptions {
        safety: CleanSafetyOptions {
            dry_run: args.safety.dry_run,
            no_confirm: args.safety.no_confirm,
        },
        output: CleanOutputOptions {
            json: args.output.json,
        },
        scope: CleanScopeOptions {
            include_feature_cache: args.scope.include_feature_cache,
        },
    })
    .await?;
    Ok(0)
}

fn reject_detached_cli_ports(detach: bool, ports: &[ManualPort]) -> Result<()> {
    if detach && !ports.is_empty() {
        bail!(
            "Port forwarding is not supported with --detach; use appPort for detached publishing"
        );
    }

    Ok(())
}

#[derive(Debug, Clone, Copy)]
struct CliConfigLayerOptions {
    no_auto_forward: bool,
    automatic_published_port_relocation: bool,
    no_automatic_published_port_relocation: bool,
}

impl From<UpForwardingArgs> for CliConfigLayerOptions {
    fn from(args: UpForwardingArgs) -> Self {
        Self {
            no_auto_forward: args.no_auto_forward,
            automatic_published_port_relocation: args.automatic_published_port_relocation,
            no_automatic_published_port_relocation: args.no_automatic_published_port_relocation,
        }
    }
}

fn cli_config_layer(ports: Vec<ManualPort>, options: CliConfigLayerOptions) -> ConfigLayer {
    ConfigLayer {
        ports: ports.into_iter().map(ManualPort::into_layer_port).collect(),
        auto_ports: options.no_auto_forward.then(|| LayerAutoPorts {
            mode: Some(crate::config::types::AutoForwardMode::Off),
            ..LayerAutoPorts::default()
        }),
        compose: LayerCompose {
            published_ports: LayerComposePublishedPorts {
                automatic_relocation: options
                    .automatic_published_port_relocation
                    .then_some(true)
                    .or_else(|| {
                        options
                            .no_automatic_published_port_relocation
                            .then_some(false)
                    }),
                ..LayerComposePublishedPorts::default()
            },
            ..LayerCompose::default()
        },
        ..ConfigLayer::default()
    }
}

fn parse_manual_port(value: &str) -> std::result::Result<ManualPort, String> {
    let (port, protocol) = parse_port_protocol(value)?;

    match split_port_spec(port)? {
        PortSpecSegments::One { container } => Ok(ManualPort {
            container: parse_u16_port(container, "container port", value)?,
            host: None,
            host_ip: DEFAULT_PORT_HOST_IP.to_owned(),
            protocol,
        }),
        PortSpecSegments::Two {
            left: host,
            container,
            bracketed_host_ip: false,
        } if is_numeric_port_candidate(host) => Ok(ManualPort {
            container: parse_u16_port(container, "container port", value)?,
            host: Some(parse_u16_port(host, "host port", value)?),
            host_ip: DEFAULT_PORT_HOST_IP.to_owned(),
            protocol,
        }),
        PortSpecSegments::Two {
            left: host_ip,
            container,
            ..
        } => Ok(ManualPort {
            container: parse_u16_port(container, "container port", value)?,
            host: None,
            host_ip: normalize_host_ip(host_ip)?,
            protocol,
        }),
        PortSpecSegments::Three {
            host_ip,
            host,
            container,
            ..
        } => Ok(ManualPort {
            container: parse_u16_port(container, "container port", value)?,
            host: Some(parse_u16_port(host, "host port", value)?),
            host_ip: normalize_host_ip(host_ip)?,
            protocol,
        }),
    }
}

impl ManualPort {
    fn into_layer_port(self) -> LayerManualPort {
        LayerManualPort::Add(LayerPort {
            service: None,
            container: self.container,
            host: self.host,
            host_ip: self.host_ip,
            protocol: self.protocol,
            require_local: true,
            label: None,
        })
    }
}

fn parse_port_protocol(value: &str) -> std::result::Result<(&str, PortProtocol), String> {
    match value.split_once('/') {
        None => Ok((value, PortProtocol::Tcp)),
        Some((port, "tcp")) => Ok((port, PortProtocol::Tcp)),
        Some((_, protocol)) => Err(format!(
            "unsupported manual port protocol: {protocol}. decune supports tcp only"
        )),
    }
}

fn parse_u16_port(value: &str, label: &str, original: &str) -> std::result::Result<u16, String> {
    value
        .parse()
        .map_err(|error| format!("invalid {label} in manual port {original}: {error}"))
}

fn is_numeric_port_candidate(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|character| character.is_ascii_digit())
}

fn normalize_host_ip(value: &str) -> std::result::Result<String, String> {
    match value {
        "" => Err("manual port host IP must not be empty".to_owned()),
        "localhost" => Ok(DEFAULT_PORT_HOST_IP.to_owned()),
        value => Ok(value.to_owned()),
    }
}

fn is_standalone_version_request<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut args = args.into_iter();
    if args.next().is_none() {
        return false;
    }

    let Some(flag) = args.next() else {
        return false;
    };
    if args.next().is_some() {
        return false;
    }

    let flag = flag.as_ref();
    flag == OsStr::new("--version") || flag == OsStr::new("-V")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use anyhow::{Context as _, ensure};
    use clap::{CommandFactory, Parser, error::ErrorKind};

    use super::{
        AGENT_SKILL, Cli, CliAction, Commands, PortProtocol, RemoveOptions, RemoveTarget,
        WorkspaceTarget, cli_config_layer, is_standalone_version_request, parse_cli,
        rebuild_up_options_from_args, reject_detached_cli_ports,
    };

    #[test]
    fn clap_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn standalone_version_request_detects_top_level_version_flags() {
        assert!(is_standalone_version_request(["decune", "--version"]));
        assert!(is_standalone_version_request(["decune", "-V"]));
        assert!(!is_standalone_version_request(["decune"]));
        assert!(!is_standalone_version_request([
            "decune",
            "up",
            "--version"
        ]));
        assert!(!is_standalone_version_request([
            "decune",
            "--version",
            "up"
        ]));
    }

    fn parse_args(args: &[&str]) -> Result<CliAction, clap::Error> {
        let args = std::iter::once("decune")
            .chain(args.iter().copied())
            .map(std::ffi::OsString::from)
            .collect::<Vec<_>>();
        parse_cli(&args)
    }

    #[test]
    fn skill_is_a_standalone_action() {
        assert!(matches!(parse_args(&["--skill"]), Ok(CliAction::Skill)));
    }

    #[test]
    fn missing_or_conflicting_actions_are_usage_errors() {
        for input in [
            &[][..],
            &["--"],
            &["--skill", "up"],
            &["--skill", "--skill"],
            &["up", "--skill"],
            &["--skill", "--unknown"],
        ] {
            assert!(
                parse_args(input).is_err_and(|error| error.exit_code() == 2),
                "input: {input:?}"
            );
        }
    }

    #[test]
    fn agent_skill_has_yaml_frontmatter_and_one_final_newline() -> anyhow::Result<()> {
        fn unquote(value: &str) -> &str {
            let trimmed = value.trim();
            trimmed
                .strip_prefix('"')
                .and_then(|inner| inner.strip_suffix('"'))
                .or_else(|| {
                    trimmed
                        .strip_prefix('\'')
                        .and_then(|inner| inner.strip_suffix('\''))
                })
                .unwrap_or(trimmed)
                .trim()
        }

        let (frontmatter, _) = AGENT_SKILL
            .strip_prefix("---\n")
            .and_then(|document| document.split_once("\n---\n"))
            .context("expected YAML frontmatter in SKILL.md")?;
        let mut name = None;
        let mut description = None;
        let mut license = None;
        for line in frontmatter.lines() {
            if let Some(value) = line.strip_prefix("name:") {
                name = Some(unquote(value));
            } else if let Some(value) = line.strip_prefix("description:") {
                description = Some(unquote(value));
            } else if let Some(value) = line.strip_prefix("license:") {
                license = Some(unquote(value));
            }
        }
        ensure!(name == Some("decune"), "expected name: decune");
        ensure!(
            description.is_some_and(|text| (1..=1024).contains(&text.chars().count())),
            "expected a nonempty skill description within 1024 characters"
        );
        ensure!(license == Some("MIT"), "expected license: MIT");
        ensure!(
            AGENT_SKILL.lines().count() <= 500,
            "SKILL.md must stay concise (<= 500 lines)"
        );
        ensure!(
            AGENT_SKILL.ends_with('\n') && !AGENT_SKILL.ends_with("\n\n"),
            "SKILL.md must end with exactly one newline"
        );
        Ok(())
    }

    fn exec_args(args: &[&str]) -> super::ExecArgs {
        let Ok(CliAction::Command(Commands::Exec(args))) = parse_args(args) else {
            panic!("expected exec command");
        };
        args
    }

    // Everything after `--` is the container command, including arguments that look like
    // options and a second `--`.
    #[test]
    fn exec_takes_the_command_after_the_separator_verbatim() {
        let args = exec_args(&["exec", "--", "ls", "-la", "--", "--help"]);

        assert_eq!(args.workspace, PathBuf::from("."));
        assert_eq!(args.command, ["ls", "-la", "--", "--help"]);
    }

    #[test]
    fn exec_forwards_the_skill_flag_after_the_separator() {
        let args = exec_args(&["exec", "--", "decune", "--skill"]);

        assert_eq!(args.command, ["decune", "--skill"]);
    }

    // The workspace is the one positional argument before `--`.
    #[test]
    fn exec_takes_the_workspace_before_the_separator() {
        let args = exec_args(&["exec", "workspace", "--", "npm", "test"]);

        assert_eq!(args.workspace, PathBuf::from("workspace"));
        assert_eq!(args.command, ["npm", "test"]);
    }

    // Forms without a command, with unknown options, or with extra positional arguments are
    // usage errors, which exit with 2.
    #[test]
    fn exec_rejects_malformed_arguments_as_usage_errors() {
        for input in [
            vec!["exec"],
            vec!["exec", "--"],
            vec!["exec", "workspace", "--"],
            vec!["exec", "ls"],
            vec!["exec", "npm", "test"],
            vec!["exec", "ls", "-la"],
            vec!["exec", "workspace", "extra", "--", "ls"],
        ] {
            let error = parse_args(&input).unwrap_err();

            assert_eq!(error.exit_code(), 2, "input: {input:?}");
        }
    }

    // A non-UTF-8 argument after `--` is a usage error.
    #[test]
    fn exec_rejects_non_utf8_command_as_usage_error() {
        use std::os::unix::ffi::OsStringExt;

        let args = vec![
            "decune".into(),
            "exec".into(),
            "--".into(),
            std::ffi::OsString::from_vec(vec![b'l', b's', 0xff]),
        ];

        let error = parse_cli(&args).unwrap_err();

        assert_eq!(error.kind(), clap::error::ErrorKind::InvalidUtf8);
        assert_eq!(error.exit_code(), 2);
    }

    // Without `--`, the usage error tells the user to put the command after `--`.
    #[test]
    fn exec_without_separator_suggests_the_separator() {
        for input in [
            vec!["exec"],
            vec!["exec", "ls"],
            vec!["exec", "npm", "test"],
        ] {
            let error = parse_args(&input).unwrap_err();

            assert!(
                error.to_string().contains("after `--`"),
                "input: {input:?}: {error}"
            );
        }
    }

    #[test]
    fn parses_up_options() {
        let cli = Cli::parse_from([
            "decune",
            "up",
            "--config",
            ".devcontainer/rust/devcontainer.json",
            "--no-global-config",
            "--detach",
            "--rebuild",
            "--no-cache",
            "--pull",
            "--no-auto-forward",
            "--automatic-published-port-relocation",
            "-p",
            "3000",
            "--port",
            "127.0.0.1:8080:3000",
            "workspace",
        ]);

        let Some(Commands::Up(args)) = cli.command else {
            panic!("expected up command");
        };

        assert_eq!(args.workspace, PathBuf::from("workspace"));
        assert_eq!(
            args.config.config.as_deref(),
            Some(PathBuf::from(".devcontainer/rust/devcontainer.json").as_path())
        );
        assert!(args.config.no_global_config);
        assert!(args.startup.detach);
        assert!(args.startup.rebuild);
        assert!(args.build.no_cache);
        assert!(args.build.pull);
        assert!(args.forwarding.no_auto_forward);
        assert!(args.forwarding.automatic_published_port_relocation);
        assert!(!args.forwarding.no_automatic_published_port_relocation);
        assert_eq!(args.ports.len(), 2);
        assert_eq!(args.ports[0].container, 3000);
        assert_eq!(args.ports[0].host, None);
        assert_eq!(args.ports[0].host_ip, "127.0.0.1");
        assert_eq!(args.ports[0].protocol, PortProtocol::Tcp);
        assert_eq!(args.ports[1].container, 3000);
        assert_eq!(args.ports[1].host, Some(8080));
        assert_eq!(args.ports[1].host_ip, "127.0.0.1");

        let cli_layer = cli_config_layer(args.ports.clone(), args.forwarding.into());

        assert_eq!(
            cli_layer.auto_ports.unwrap().mode,
            Some(crate::config::types::AutoForwardMode::Off)
        );
        assert_eq!(
            cli_layer.compose.published_ports.automatic_relocation,
            Some(true)
        );
    }

    #[test]
    fn ports_all_conflicts_with_workspace() {
        let error = Cli::try_parse_from(["decune", "ports", "--all", "workspace"])
            .expect_err("expected --all and WORKSPACE conflict");

        assert!(error.to_string().contains("cannot be used with"));
    }

    #[test]
    fn parses_manual_port_forms() {
        let cli = Cli::parse_from([
            "decune",
            "up",
            "--port",
            "3000",
            "--port",
            "3000:3000",
            "--port",
            "127.0.0.1:8080:3000",
            "--port",
            "localhost:5173",
            "--port",
            "0.0.0.0:8081:5173",
        ]);

        let Some(Commands::Up(args)) = cli.command else {
            panic!("expected up command");
        };

        assert_eq!(args.ports.len(), 5);
        assert_eq!(args.ports[0].container, 3000);
        assert_eq!(args.ports[0].host, None);
        assert_eq!(args.ports[0].host_ip, "127.0.0.1");
        assert_eq!(args.ports[1].container, 3000);
        assert_eq!(args.ports[1].host, Some(3000));
        assert_eq!(args.ports[1].host_ip, "127.0.0.1");
        assert_eq!(args.ports[2].container, 3000);
        assert_eq!(args.ports[2].host, Some(8080));
        assert_eq!(args.ports[2].host_ip, "127.0.0.1");
        assert_eq!(args.ports[3].container, 5173);
        assert_eq!(args.ports[3].host, None);
        assert_eq!(args.ports[3].host_ip, "127.0.0.1");
        assert_eq!(args.ports[4].container, 5173);
        assert_eq!(args.ports[4].host, Some(8081));
        assert_eq!(args.ports[4].host_ip, "0.0.0.0");
    }

    #[test]
    fn parses_manual_port_ipv6_forms() {
        let cli = Cli::parse_from([
            "decune",
            "up",
            "--port",
            "[::1]:8080:3000",
            "--port",
            "[::1]:3000",
            "--port",
            "[2001:db8::1]:8080:3000/tcp",
        ]);

        let Some(Commands::Up(args)) = cli.command else {
            panic!("expected up command");
        };

        assert_eq!(args.ports.len(), 3);
        assert_eq!(args.ports[0].container, 3000);
        assert_eq!(args.ports[0].host, Some(8080));
        assert_eq!(args.ports[0].host_ip, "::1");
        assert_eq!(args.ports[1].container, 3000);
        assert_eq!(args.ports[1].host, None);
        assert_eq!(args.ports[1].host_ip, "::1");
        assert_eq!(args.ports[2].container, 3000);
        assert_eq!(args.ports[2].host, Some(8080));
        assert_eq!(args.ports[2].host_ip, "2001:db8::1");
        assert_eq!(args.ports[2].protocol, PortProtocol::Tcp);
    }

    #[test]
    fn parses_rebuild_options() {
        let cli = Cli::parse_from([
            "decune",
            "rebuild",
            "--config",
            ".devcontainer.json",
            "--no-global-config",
            "--detach",
            "--no-cache",
            "--pull",
            "--update-features",
            "--no-auto-forward",
            "--no-automatic-published-port-relocation",
            "-p",
            "8080:80",
        ]);

        let Some(Commands::Rebuild(args)) = cli.command else {
            panic!("expected rebuild command");
        };

        assert_eq!(args.workspace, PathBuf::from("."));
        assert_eq!(
            args.config.config.as_deref(),
            Some(PathBuf::from(".devcontainer.json").as_path())
        );
        assert!(args.config.no_global_config);
        assert!(args.detach);
        assert!(args.build.no_cache);
        assert!(args.build.pull);
        assert!(args.build.update_features);
        assert!(args.forwarding.no_auto_forward);
        assert!(!args.forwarding.automatic_published_port_relocation);
        assert!(args.forwarding.no_automatic_published_port_relocation);
        assert_eq!(args.ports.len(), 1);
        assert_eq!(args.ports[0].container, 80);
        assert_eq!(args.ports[0].host, Some(8080));
    }

    #[test]
    fn rebuild_update_features_is_passed_to_up_options() {
        let cli = Cli::parse_from(["decune", "rebuild", "--update-features"]);
        let Some(Commands::Rebuild(args)) = cli.command else {
            panic!("expected rebuild command");
        };

        let options = rebuild_up_options_from_args(args).unwrap();

        assert!(options.build.update_features);
    }

    #[test]
    fn rebuild_no_global_config_is_passed_to_up_options() {
        let cli = Cli::parse_from(["decune", "rebuild", "--no-global-config"]);
        let Some(Commands::Rebuild(args)) = cli.command else {
            panic!("expected rebuild command");
        };

        let options = rebuild_up_options_from_args(args).unwrap();

        assert!(options.config.skip_global_config);
    }

    #[test]
    fn rebuild_no_auto_forward_disables_auto_ports() {
        let cli = Cli::parse_from(["decune", "rebuild", "--no-auto-forward"]);
        let Some(Commands::Rebuild(args)) = cli.command else {
            panic!("expected rebuild command");
        };

        let options = rebuild_up_options_from_args(args).unwrap();

        assert_eq!(
            options.cli_layer.auto_ports.unwrap().mode,
            Some(crate::config::types::AutoForwardMode::Off)
        );
    }

    #[test]
    fn automatic_published_port_relocation_flags_conflict() {
        let error = Cli::try_parse_from([
            "decune",
            "up",
            "--automatic-published-port-relocation",
            "--no-automatic-published-port-relocation",
        ])
        .expect_err("expected automatic published port relocation flags to conflict");

        assert!(error.to_string().contains("cannot be used with"));
    }

    #[test]
    fn legacy_published_port_relocation_flags_are_rejected() {
        for flag in [
            "--published-port-relocation",
            "--no-published-port-relocation",
        ] {
            let error = Cli::try_parse_from(["decune", "up", flag])
                .expect_err("legacy published port relocation flag must be rejected");

            assert!(error.to_string().contains("unexpected argument"));
        }
    }

    #[test]
    fn no_auto_forward_is_independent_from_automatic_published_port_relocation() {
        let cli = Cli::parse_from([
            "decune",
            "up",
            "--no-auto-forward",
            "--automatic-published-port-relocation",
        ]);
        let Some(Commands::Up(args)) = cli.command else {
            panic!("expected up command");
        };

        let layer = cli_config_layer(Vec::new(), args.forwarding.into());

        assert_eq!(
            layer.auto_ports.unwrap().mode,
            Some(crate::config::types::AutoForwardMode::Off)
        );
        assert_eq!(
            layer.compose.published_ports.automatic_relocation,
            Some(true)
        );
    }

    #[test]
    fn parses_ports_options() {
        let cli = Cli::parse_from(["decune", "ports", "--json", "workspace"]);
        let Some(Commands::Ports(args)) = cli.command else {
            panic!("expected ports command");
        };

        assert!(args.json);
        assert_eq!(args.workspace, Some(PathBuf::from("workspace")));
    }

    #[test]
    fn rebuild_detach_allows_no_auto_forward_without_manual_ports() {
        let cli = Cli::parse_from(["decune", "rebuild", "--detach", "--no-auto-forward"]);
        let Some(Commands::Rebuild(args)) = cli.command else {
            panic!("expected rebuild command");
        };

        let options = rebuild_up_options_from_args(args).unwrap();

        assert_eq!(
            options.cli_layer.auto_ports.unwrap().mode,
            Some(crate::config::types::AutoForwardMode::Off)
        );
    }

    #[test]
    fn detached_cli_ports_are_rejected() {
        let cli = Cli::parse_from(["decune", "up", "--detach", "-p", "3000"]);
        let Some(Commands::Up(args)) = cli.command else {
            panic!("expected up command");
        };

        let error = reject_detached_cli_ports(args.startup.detach, &args.ports).unwrap_err();

        assert!(error.to_string().contains("use appPort"));
    }

    fn parse_remove_options(args: &[&str]) -> RemoveOptions {
        let Some(Commands::Remove(args)) = Cli::parse_from(args).command else {
            panic!("expected remove command");
        };
        args.into()
    }

    #[test]
    fn parses_down_and_remove_options() {
        let down = Cli::parse_from(["decune", "down", "--timeout", "20", "workspace"]);
        let Some(Commands::Down(down_args)) = down.command else {
            panic!("expected down command");
        };

        assert_eq!(
            WorkspaceTarget::from(down_args.selector),
            WorkspaceTarget::Path(PathBuf::from("workspace"))
        );
        assert_eq!(down_args.timeout, 20);

        let options =
            parse_remove_options(&["decune", "remove", "--images", "--no-confirm", "workspace"]);
        assert_eq!(
            options.target,
            RemoveTarget::Workspace(WorkspaceTarget::Path(PathBuf::from("workspace")))
        );
        assert!(options.images);
        assert!(options.no_confirm);
    }

    #[test]
    fn rm_treats_a_positional_workspace_id_as_a_path() {
        let options = parse_remove_options(&["decune", "rm", "--no-confirm", "123456abcdef"]);
        assert_eq!(
            options.target,
            RemoveTarget::Workspace(WorkspaceTarget::Path(PathBuf::from("123456abcdef")))
        );
        assert!(options.no_confirm);
    }

    #[test]
    fn parses_workspace_id_for_down_remove_and_rm() {
        let id = "123456abcdef";
        let cli = Cli::parse_from(["decune", "down", "--workspace-id", id, "--timeout", "20"]);
        let Some(Commands::Down(args)) = cli.command else {
            panic!("expected down command");
        };
        let WorkspaceTarget::Id(parsed) = WorkspaceTarget::from(args.selector) else {
            panic!("expected a workspace id");
        };
        assert_eq!(parsed.as_str(), id);
        assert_eq!(args.timeout, 20);

        for command in ["remove", "rm"] {
            let options = parse_remove_options(&[
                "decune",
                command,
                "--workspace-id",
                id,
                "--images",
                "--no-confirm",
            ]);
            let RemoveTarget::Workspace(WorkspaceTarget::Id(parsed)) = options.target else {
                panic!("expected a workspace id");
            };
            assert_eq!(parsed.as_str(), id);
            assert!(options.images);
            assert!(options.no_confirm);
        }
    }

    #[test]
    fn workspace_id_conflicts_with_path_and_all_workspaces() {
        for command in ["down", "remove", "rm"] {
            let error =
                Cli::try_parse_from(["decune", command, "--workspace-id", "123456abcdef", "."])
                    .unwrap_err();
            assert_eq!(error.kind(), ErrorKind::ArgumentConflict);
        }
        for command in ["remove", "rm"] {
            let error = Cli::try_parse_from([
                "decune",
                command,
                "--all-workspaces",
                "--workspace-id",
                "123456abcdef",
            ])
            .unwrap_err();
            assert_eq!(error.kind(), ErrorKind::ArgumentConflict);
        }
    }

    #[test]
    fn rejects_invalid_workspace_ids() {
        for command in ["down", "remove", "rm"] {
            for id in [
                "",
                "123456abcde",
                "123456abcdef0",
                "123456ABCDEF",
                "123456abcdeg",
                "../123456789",
            ] {
                let error =
                    Cli::try_parse_from(["decune", command, "--workspace-id", id]).unwrap_err();
                assert_eq!(error.kind(), ErrorKind::ValueValidation, "{command} {id:?}");
            }
        }
    }

    #[test]
    fn parses_remove_all_workspaces_for_remove_and_rm() {
        for command in ["remove", "rm"] {
            let options =
                parse_remove_options(&["decune", command, "--all-workspaces", "--no-confirm"]);
            assert_eq!(options.target, RemoveTarget::AllWorkspaces);
            assert!(options.no_confirm);
        }
    }

    #[test]
    fn parses_clean_options() {
        let cli = Cli::parse_from([
            "decune",
            "clean",
            "--dry-run",
            "--no-confirm",
            "--json",
            "--include-feature-cache",
        ]);
        let Some(Commands::Clean(args)) = cli.command else {
            panic!("expected clean command");
        };

        assert!(args.safety.dry_run);
        assert!(args.safety.no_confirm);
        assert!(args.output.json);
        assert!(args.scope.include_feature_cache);
    }

    #[test]
    fn clean_rejects_force_and_all_options() {
        let force = Cli::try_parse_from(["decune", "clean", "--force"]).unwrap_err();
        assert!(force.to_string().contains("unexpected argument '--force'"));

        let all = Cli::try_parse_from(["decune", "clean", "--all"]).unwrap_err();
        assert!(all.to_string().contains("unexpected argument '--all'"));
    }

    #[test]
    fn remove_all_workspaces_conflicts_with_workspace_argument() {
        let error =
            Cli::try_parse_from(["decune", "remove", "--all-workspaces", "workspace"]).unwrap_err();

        assert!(error.to_string().contains("cannot be used with"));
    }

    #[test]
    fn remove_rejects_legacy_force_option() {
        let error = Cli::try_parse_from(["decune", "remove", "--force"]).unwrap_err();

        assert!(error.to_string().contains("unexpected argument '--force'"));
    }

    #[test]
    fn down_and_remove_default_to_current_directory() {
        let cli = Cli::parse_from(["decune", "down"]);
        let Some(Commands::Down(args)) = cli.command else {
            panic!("expected down command");
        };

        assert_eq!(args.timeout, 10);
        assert_eq!(
            WorkspaceTarget::from(args.selector),
            WorkspaceTarget::Path(PathBuf::from("."))
        );

        assert_eq!(
            parse_remove_options(&["decune", "remove"]).target,
            RemoveTarget::Workspace(WorkspaceTarget::Path(PathBuf::from(".")))
        );
    }

    #[test]
    fn invalid_manual_port_is_rejected() {
        let error =
            Cli::try_parse_from(["decune", "up", "--port", "127.0.0.1:abc:3000"]).unwrap_err();

        assert!(error.to_string().contains("invalid host port"));
    }

    #[test]
    fn malformed_ipv6_manual_ports_are_rejected() {
        for value in [
            "::1:8080:3000",
            "[::1:8080:3000",
            "[]:3000",
            "[::1]",
            "[::1]:8080:3000:extra",
            "[::1]:abc:3000",
        ] {
            let error = Cli::try_parse_from(["decune", "up", "--port", value]).unwrap_err();
            assert!(
                error.to_string().contains("port") || error.to_string().contains("IPv6"),
                "{value}: {error}"
            );
        }
    }

    #[test]
    fn unsupported_manual_port_protocol_is_rejected() {
        let error = Cli::try_parse_from(["decune", "up", "--port", "3000/udp"]).unwrap_err();

        assert!(
            error
                .to_string()
                .contains("unsupported manual port protocol: udp. decune supports tcp only")
        );
    }

    #[test]
    fn numeric_manual_host_port_outside_u16_is_rejected() {
        let error = Cli::try_parse_from(["decune", "up", "--port", "99999:3000"]).unwrap_err();

        assert!(error.to_string().contains("invalid host port"));
    }
}
