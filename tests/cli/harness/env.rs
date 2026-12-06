use std::{env, ffi::OsString, process};

use super::{locks::docker_resource_lock_path, *};

const GH_UNAVAILABLE_FIXTURE: &str = "cli/fake-bin/gh-unavailable.sh";

#[derive(Debug)]
pub(crate) struct CliTestEnv {
    root: tempfile::TempDir,
}

impl CliTestEnv {
    pub(crate) fn new() -> Self {
        // Keep Unix socket paths within the sun_path limit.
        let root = tempfile::Builder::new()
            .prefix("d")
            .tempdir_in("/tmp")
            .must();
        for directory in ["home", "config", "state", "cache", "data", "r", "gh", "bin"] {
            fs::create_dir(root.path().join(directory)).must();
        }
        let env = Self { root };
        fs::set_permissions(env.runtime(), fs::Permissions::from_mode(0o700)).must();
        let blocker = env.blocker_bin().join("gh");
        fs::write(
            &blocker,
            support::read_fixture(GH_UNAVAILABLE_FIXTURE).must(),
        )
        .must();
        fs::set_permissions(blocker, fs::Permissions::from_mode(0o755)).must();
        env
    }

    pub(crate) fn root(&self) -> &Path {
        self.root.path()
    }

    pub(crate) fn home(&self) -> PathBuf {
        self.root().join("home")
    }

    pub(crate) fn config(&self) -> PathBuf {
        self.root().join("config")
    }

    pub(crate) fn state(&self) -> PathBuf {
        self.root().join("state")
    }

    pub(crate) fn cache(&self) -> PathBuf {
        self.root().join("cache")
    }

    pub(crate) fn data(&self) -> PathBuf {
        self.root().join("data")
    }

    pub(crate) fn runtime(&self) -> PathBuf {
        self.root().join("r")
    }

    pub(crate) fn gh_config(&self) -> PathBuf {
        self.root().join("gh")
    }

    pub(crate) fn blocker_bin(&self) -> PathBuf {
        self.root().join("bin")
    }

    pub(crate) fn state_dir(&self, workspace_root: &Path) -> PathBuf {
        self.state()
            .join("decune")
            .join(workspace_id(workspace_root))
    }

    pub(crate) fn runtime_dir(&self, workspace_root: &Path) -> PathBuf {
        self.runtime()
            .join("decune")
            .join(workspace_id(workspace_root))
    }

    pub(crate) fn default_path(&self) -> OsString {
        path_with_prefix([self.blocker_bin()])
    }

    pub(crate) fn path_with_prepended(&self, dir: &Path) -> OsString {
        path_with_prefix([dir.to_path_buf(), self.blocker_bin()])
    }

    pub(crate) fn std_command(&self) -> process::Command {
        let mut command = process::Command::new(assert_cmd::cargo::cargo_bin("decune"));
        command
            .env("GH_CONFIG_DIR", self.gh_config())
            .env("XDG_STATE_HOME", self.state())
            .env("XDG_CACHE_HOME", self.cache())
            .env("XDG_CONFIG_HOME", self.config())
            .env("XDG_DATA_HOME", self.data())
            .env("XDG_RUNTIME_DIR", self.runtime())
            .env("PATH", self.default_path())
            .env(
                DECUNE_FAKE_COMPOSE_CAPABILITIES_ENV,
                fake_compose_capabilities_script_path(),
            )
            .env(DECUNE_DOCKER_RESOURCE_LOCK_ENV, docker_resource_lock_path())
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .env_remove("GH_ENTERPRISE_TOKEN")
            .env_remove("GITHUB_ENTERPRISE_TOKEN")
            .env_remove("GH_HOST")
            .env_remove("SSH_AUTH_SOCK");
        self.isolate_git(&mut command);

        // Docker must use the same configuration as the parent test's Docker commands.
        if env::var_os("DOCKER_CONFIG").is_none_or(|value| value.is_empty())
            && let Some(home) = env::var_os("HOME").filter(|value| !value.is_empty())
        {
            let docker_config = PathBuf::from(home).join(".docker");
            if docker_config.is_dir() {
                command.env("DOCKER_CONFIG", docker_config);
            }
        }
        command
    }

    pub(crate) fn isolate_git(&self, command: &mut process::Command) {
        command
            .env("HOME", self.home())
            .env("XDG_CONFIG_HOME", self.config())
            .env("GIT_CONFIG_NOSYSTEM", "1");
        for key in [
            "GIT_CONFIG",
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_SYSTEM",
            "GIT_CONFIG_PARAMETERS",
            "GIT_CONFIG_COUNT",
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_COMMON_DIR",
            "GIT_INDEX_FILE",
        ] {
            command.env_remove(key);
        }
    }

    pub(crate) fn decune(&self) -> Command {
        Command::from_std(self.std_command())
    }
}

pub(super) fn path_with_prefix<const N: usize>(prefix: [PathBuf; N]) -> OsString {
    let inherited = env::var_os("PATH")
        .into_iter()
        .flat_map(|path| env::split_paths(&path).collect::<Vec<_>>());
    env::join_paths(prefix.into_iter().chain(inherited)).must()
}

pub(super) fn write_gh_blocker(workspace: &support::TempWorkspace) -> PathBuf {
    workspace
        .write_executable_fixture("bin-gh-blocker/gh", GH_UNAVAILABLE_FIXTURE)
        .must();
    workspace.path().join("bin-gh-blocker")
}
