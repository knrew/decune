use std::{
    ffi::OsString,
    fmt::{Debug, Display, Write as _},
    net::TcpListener,
    process::Command as ProcessCommand,
};

use assert_cmd::{Command, cargo::CommandCargoExt as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub(crate) use predicates::prelude::*;
pub(crate) use std::{
    fs,
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
};

pub(crate) use crate::support;

mod compose;
mod docker;
mod features;
mod images;
mod locks;
mod names;

pub(crate) use compose::*;
pub(crate) use docker::*;
pub(crate) use features::*;
pub(crate) use images::*;
pub(crate) use names::*;

pub fn acquire_exclusive_docker_resource_lock() -> anyhow::Result<impl Drop> {
    locks::acquire_exclusive_docker_resource_lock()
}

const DECUNE_DOCKER_RESOURCE_LOCK_ENV: &str = "DECUNE_DOCKER_RESOURCE_LOCK";
const DECUNE_FAKE_COMPOSE_CAPABILITIES_ENV: &str = "DECUNE_FAKE_COMPOSE_CAPABILITIES";
const FAKE_CONTAINER_TOOL_NAMES: [&str; 3] =
    ["git-credential-decune", "decune-forward-agent", "decune"];
const FAKE_CONTAINER_TOOL_PLATFORMS: [&str; 2] = ["linux-amd64", "linux-arm64"];
const FAKE_CONTAINER_TOOLS_PROTOCOL_VERSION: u32 = 1;
const FAKE_CONTAINER_TOOLS_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct FakeContainerToolsManifest {
    schema_version: u32,
    protocol_version: u32,
    tools: Vec<FakeContainerToolsManifestEntry>,
}

#[derive(Debug, Deserialize, Serialize)]
struct FakeContainerToolsManifestEntry {
    name: String,
    platform: String,
    path: String,
    sha256: String,
}

pub type TestCommand = Command;

// Clippy's allow-*-in-tests settings do not apply to shared integration-test
// helpers, so these keep setup failures as test failures without local allows.
pub(crate) trait TestUnwrap<T> {
    fn must(self) -> T;
    fn must_msg(self, message: impl Display) -> T;
}

impl<T, E> TestUnwrap<T> for Result<T, E>
where
    E: Debug,
{
    fn must(self) -> T {
        match self {
            Ok(value) => value,
            Err(error) => test_fail(format_args!("test helper failed: {error:?}")),
        }
    }

    fn must_msg(self, message: impl Display) -> T {
        match self {
            Ok(value) => value,
            Err(error) => test_fail(format_args!("{message}: {error:?}")),
        }
    }
}

impl<T> TestUnwrap<T> for Option<T> {
    fn must(self) -> T {
        let Some(value) = self else {
            test_fail("test helper value was missing");
        };
        value
    }

    fn must_msg(self, message: impl Display) -> T {
        let Some(value) = self else {
            test_fail(message);
        };
        value
    }
}

pub(crate) fn test_fail(message: impl Display) -> ! {
    let failed = true;
    assert!(!failed, "{message}");
    std::process::abort();
}

pub fn available_localhost_ports<const COUNT: usize>() -> [u16; COUNT] {
    let listeners: [TcpListener; COUNT] =
        std::array::from_fn(|_| TcpListener::bind(("127.0.0.1", 0)).must());
    listeners
        .each_ref()
        .map(|listener| listener.local_addr().must().port())
}

pub fn available_localhost_port() -> u16 {
    let [port] = available_localhost_ports();
    port
}

thread_local! {
    // A long TMPDIR can push Unix socket paths past the sun_path limit.
    static RUNTIME_DIR: tempfile::TempDir = tempfile::tempdir_in("/tmp").must();
    static TEST_WORKSPACE: support::TempWorkspace = {
        let workspace = support::TempWorkspace::new().must();
        workspace.write_file(".gitconfig", "").must();
        workspace
            .write_executable("bin/gh", "#!/bin/sh\nexit 1\n")
            .must();
        workspace
    };
}

pub fn write_global_host_config(settings: &str) {
    TEST_WORKSPACE.with(|workspace| {
        workspace
            .write_file(
                "config/decune/config.toml",
                format!("version = 1\n[host]\n{settings}\n"),
            )
            .must();
    });
}

fn default_path() -> OsString {
    TEST_WORKSPACE.with(|temp| support::path_with_prepended(temp.path().join("bin")).must())
}

pub fn decune_process() -> ProcessCommand {
    let mut command = ProcessCommand::cargo_bin("decune").must();
    TEST_WORKSPACE.with(|workspace| {
        command
            .env("XDG_CONFIG_HOME", workspace.create_dir("config").must())
            .env("XDG_STATE_HOME", workspace.create_dir("state").must())
            .env("XDG_CACHE_HOME", workspace.create_dir("cache").must())
            .env("GH_CONFIG_DIR", workspace.create_dir("gh").must())
            .env("GIT_CONFIG_GLOBAL", workspace.path().join(".gitconfig"));
    });
    RUNTIME_DIR.with(|dir| {
        command.env("XDG_RUNTIME_DIR", dir.path());
    });
    command
        .env("PATH", default_path())
        .env(
            DECUNE_FAKE_COMPOSE_CAPABILITIES_ENV,
            fake_compose_capabilities_script_path(),
        )
        .env(
            DECUNE_DOCKER_RESOURCE_LOCK_ENV,
            locks::docker_resource_lock_path(),
        )
        .env_remove("SSH_AUTH_SOCK")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_CONFIG")
        .env_remove("GIT_CONFIG_SYSTEM")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_ENTERPRISE_TOKEN")
        .env_remove("GITHUB_ENTERPRISE_TOKEN");
    command
}

pub fn remove_terminal(command: &mut ProcessCommand) -> fs::File {
    use std::{fs::File, os::fd::FromRawFd as _, ptr};

    let (mut master, mut slave) = (-1, -1);
    // SAFETY: Both outputs are writable. The optional name and terminal settings are null.
    let status = unsafe {
        libc::openpty(
            &raw mut master,
            &raw mut slave,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(
        status,
        0,
        "openpty failed: {}",
        std::io::Error::last_os_error()
    );
    let [input, terminal] = [master, slave].map(|fd| {
        // SAFETY: openpty returned distinct descriptors. Each is moved into a File once.
        unsafe { File::from_raw_fd(fd) }
    });
    command.stdin(terminal);
    input
}

pub fn cancel_remove(command: &mut ProcessCommand) -> String {
    use std::io::Write as _;

    let mut input = remove_terminal(command);
    input.write_all(b"n\n").must();
    let output = command.output().must();
    let stderr = String::from_utf8(output.stderr).must();
    assert!(
        !output.status.success() && stderr.contains("Remove cancelled"),
        "{stderr}"
    );
    stderr.split_once("[y/N]").must_msg(&stderr).0.to_owned()
}

pub fn decune() -> TestCommand {
    Command::from_std(decune_process())
}

#[test]
fn available_localhost_ports_are_distinct() {
    let [first, second, third] = available_localhost_ports();
    assert_ne!(first, second);
    assert_ne!(first, third);
    assert_ne!(second, third);
}

pub fn write_multiple_dotfile_skeleton_sources(workspace: &support::TempWorkspace) {
    for tool in ["tool-a", "tool-b"] {
        workspace.create_dir(format!("dotfiles-repo/{tool}")).must();
        workspace.create_dir(format!("dotfiles-src/{tool}")).must();
        workspace
            .write_file(
                format!("dotfiles-repo/{tool}/{tool}-config.yml"),
                format!("{tool}-config\n"),
            )
            .must();
        workspace
            .write_file(
                format!("dotfiles-src/{tool}/{tool}-local.yml"),
                format!("{tool}-local\n"),
            )
            .must();
        std::os::unix::fs::symlink(
            workspace
                .path()
                .join(format!("dotfiles-repo/{tool}/{tool}-config.yml")),
            workspace
                .path()
                .join(format!("dotfiles-src/{tool}/{tool}-config.yml")),
        )
        .must();
    }
}

pub(crate) fn fake_command_path(
    workspace: &support::TempWorkspace,
    command_name: &str,
    fixture: &str,
) -> OsString {
    fake_path_with_commands(workspace, &[(command_name, fixture)])
}

pub(crate) fn fake_docker_path(workspace: &support::TempWorkspace, fixture: &str) -> OsString {
    fake_command_path(workspace, "docker", fixture)
}

pub(crate) fn fake_gh_path(workspace: &support::TempWorkspace, fixture: &str) -> OsString {
    fake_command_path(workspace, "gh", fixture)
}

pub(crate) fn fake_git_path(workspace: &support::TempWorkspace, fixture: &str) -> OsString {
    fake_command_path(workspace, "git", fixture)
}

pub fn fake_path_with_commands(
    workspace: &support::TempWorkspace,
    fixtures: &[(&str, &str)],
) -> OsString {
    let bin_dir = workspace.create_dir("bin").must();

    for (command_name, fixture) in fixtures {
        let destination = Path::new("bin").join(command_name);
        workspace
            .write_executable_fixture(destination, fixture)
            .must();
    }

    let path = default_path();
    std::env::join_paths(std::iter::once(bin_dir).chain(std::env::split_paths(&path))).must()
}

pub(crate) fn fake_container_tools_bundle(workspace: &support::TempWorkspace) -> PathBuf {
    let mut tools =
        Vec::with_capacity(FAKE_CONTAINER_TOOL_NAMES.len() * FAKE_CONTAINER_TOOL_PLATFORMS.len());
    let mut sums = String::new();

    for platform in FAKE_CONTAINER_TOOL_PLATFORMS {
        for name in FAKE_CONTAINER_TOOL_NAMES {
            let contents = format!("fake {name} for {platform}\n");
            let relative_path = PathBuf::from(platform).join(name);
            let sha256 = names::hex_lower(&Sha256::digest(contents.as_bytes()));
            workspace
                .write_executable(
                    Path::new("container-tools").join(&relative_path),
                    contents.as_bytes(),
                )
                .must();
            writeln!(sums, "{sha256}  {}", relative_path.display()).must();
            tools.push(FakeContainerToolsManifestEntry {
                name: name.to_owned(),
                platform: platform.to_owned(),
                path: relative_path.to_string_lossy().into_owned(),
                sha256,
            });
        }
    }

    let manifest = FakeContainerToolsManifest {
        schema_version: FAKE_CONTAINER_TOOLS_SCHEMA_VERSION,
        protocol_version: FAKE_CONTAINER_TOOLS_PROTOCOL_VERSION,
        tools,
    };
    let manifest = serde_json::to_string(&manifest).must();
    workspace
        .write_file("container-tools/manifest.json", format!("{manifest}\n"))
        .must();
    workspace
        .write_file("container-tools/SHA256SUMS", sums)
        .must();
    workspace.path().join("container-tools")
}

fn find_host_executable(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .map(|path| path.join(name))
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    fn command_env<'a>(command: &'a TestCommand, key: &str) -> &'a std::ffi::OsStr {
        command
            .get_envs()
            .find(|(name, _)| *name == key)
            .and_then(|(_, value)| value)
            .must_msg(format_args!("decune must set {key}"))
    }

    #[test]
    fn decune_commands_share_temporary_roots_only_within_a_test_thread() {
        let roots = || {
            let command = decune();
            [
                "XDG_CONFIG_HOME",
                "XDG_STATE_HOME",
                "XDG_CACHE_HOME",
                "XDG_RUNTIME_DIR",
                "GH_CONFIG_DIR",
            ]
            .map(|key| PathBuf::from(command_env(&command, key)))
        };
        let current = roots();
        assert!(current.iter().all(|path| path.is_dir()));
        assert_eq!(current, roots());

        let other = std::thread::spawn(roots).join().unwrap();
        for path in other {
            assert!(!current.contains(&path));
            assert!(!path.exists());
        }
    }

    #[test]
    fn decune_commands_use_an_empty_global_git_config_per_test_thread() {
        let config = || PathBuf::from(command_env(&decune(), "GIT_CONFIG_GLOBAL"));
        let current = config();
        assert_eq!(fs::metadata(&current).must().len(), 0);
        assert_eq!(current, config());
        let other = std::thread::spawn(config).join().unwrap();
        assert_ne!(current, other);
        assert!(!other.exists());
        assert_eq!(command_env(&decune(), "GIT_CONFIG_NOSYSTEM"), "1");
    }

    #[test]
    fn decune_commands_remove_host_credentials_and_git_overrides() {
        for envs in [decune().get_envs(), decune_process().get_envs()] {
            let env = envs.collect::<BTreeMap<_, _>>();
            for key in [
                "SSH_AUTH_SOCK",
                "GH_TOKEN",
                "GITHUB_TOKEN",
                "GH_ENTERPRISE_TOKEN",
                "GITHUB_ENTERPRISE_TOKEN",
                "GIT_CONFIG",
                "GIT_CONFIG_SYSTEM",
                "GIT_CONFIG_COUNT",
                "GIT_CONFIG_PARAMETERS",
            ] {
                assert!(
                    matches!(env.get(std::ffi::OsStr::new(key)), Some(None)),
                    "decune must remove {key}"
                );
            }
        }
    }

    #[test]
    fn only_an_explicit_gh_fixture_can_supply_a_token() {
        let tools = support::TempWorkspace::new().unwrap();
        let docker_path = fake_docker_path(&tools, "cli/fake-bin/docker-empty-status.sh");
        let gh = |path: &std::ffi::OsStr| {
            let executable = std::env::split_paths(path)
                .map(|dir| dir.join("gh"))
                .find(|candidate| candidate.is_file())
                .expect("test PATH must provide gh");
            assert_ne!(Some(&executable), find_host_executable("gh").as_ref());
            Command::new(executable).args(["auth", "token"]).assert()
        };
        gh(command_env(&decune(), "PATH")).failure().stdout("");
        gh(&docker_path).failure().stdout("");

        let path = fake_gh_path(&tools, "cli/fake-bin/gh-auth-token.sh");
        gh(&path).success().stdout("github-test-secret\n");
    }

    #[test]
    fn fake_container_tools_bundle_matches_complete_external_contract() {
        let workspace = support::TempWorkspace::new().must();
        let bundle = fake_container_tools_bundle(&workspace);
        let manifest: FakeContainerToolsManifest =
            serde_json::from_slice(&fs::read(bundle.join("manifest.json")).must()).must();
        let sums = fs::read_to_string(bundle.join("SHA256SUMS")).must();
        let sum_lines = sums.lines().count();
        let sums = sums
            .lines()
            .map(|line| {
                let (sha256, path) = line.split_once("  ").must();
                (path.to_owned(), sha256.to_owned())
            })
            .collect::<BTreeMap<_, _>>();
        let expected_tools = FAKE_CONTAINER_TOOL_PLATFORMS
            .into_iter()
            .flat_map(|platform| {
                FAKE_CONTAINER_TOOL_NAMES
                    .into_iter()
                    .map(move |name| (name, platform))
            })
            .collect::<BTreeSet<_>>();
        let actual_tools = manifest
            .tools
            .iter()
            .map(|entry| (entry.name.as_str(), entry.platform.as_str()))
            .collect::<BTreeSet<_>>();

        assert_eq!(manifest.schema_version, FAKE_CONTAINER_TOOLS_SCHEMA_VERSION);
        assert_eq!(
            manifest.protocol_version,
            FAKE_CONTAINER_TOOLS_PROTOCOL_VERSION
        );
        assert_eq!(manifest.tools.len(), expected_tools.len());
        assert_eq!(actual_tools, expected_tools);
        assert_eq!(sum_lines, expected_tools.len());
        assert_eq!(sums.len(), expected_tools.len());

        for entry in manifest.tools {
            let relative_path = PathBuf::from(&entry.platform).join(&entry.name);
            let artifact = bundle.join(&relative_path);
            let metadata = fs::metadata(&artifact).must();
            let contents = fs::read(&artifact).must();
            let sha256 = names::hex_lower(&Sha256::digest(&contents));

            assert_eq!(Path::new(&entry.path), relative_path);
            assert!(metadata.is_file());
            assert_eq!(metadata.permissions().mode() & 0o777, 0o755);
            assert_eq!(entry.sha256, sha256);
            assert_eq!(sums.get(&entry.path), Some(&entry.sha256));
        }
    }

    #[test]
    fn support_fixture_template_and_executable_helpers_are_available_to_cli_tests() {
        let workspace = support::TempWorkspace::new().must();
        workspace
            .write_fixture_template(
                "rendered.txt",
                "cli/harness/template.txt",
                &[("__NAME__", "cli")],
            )
            .must();
        workspace
            .write_executable("bin/generated", "#!/bin/sh\nexit 0\n")
            .must();
        let fake_path = fake_command_path(&workspace, "hello", "cli/harness/hello.sh");
        let first_path = std::env::split_paths(&fake_path).next().must();

        assert_eq!(
            fs::read_to_string(workspace.path().join("rendered.txt")).must(),
            "name=cli\n"
        );
        assert_eq!(first_path, workspace.path().join("bin"));
        assert_eq!(
            fs::metadata(workspace.path().join("bin/generated"))
                .must()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
        assert_eq!(
            fs::metadata(workspace.path().join("bin/hello"))
                .must()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
    }
}
