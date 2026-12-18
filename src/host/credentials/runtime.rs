pub(crate) const DECUNE_RUNTIME_TARGET: &str = "/run/decune";
pub(super) const GIT_CREDENTIAL_HELPER_NAME: &str = "git-credential-decune";
pub(super) const HOST_DAEMON_SOCKET_TARGET: &str = "/run/decune/host-daemon.sock";
pub(super) const GIT_CREDENTIAL_HELPER_TARGET: &str = "/run/decune/git-credential-decune";
pub(crate) const GITHUB_CLI_LEGACY_TOKEN_DIR_TARGET: &str = "/run/decune/gh-token";
pub(crate) const GITHUB_CLI_TOKEN_TARGET: &str = "/run/decune/secrets/github-token";
pub(crate) const GITHUB_CLI_CONFIG_TARGET: &str = "/run/decune/gh";
pub(crate) const SSH_AGENT_SOCKET_TARGET: &str = "/run/decune/ssh-agent.sock";

pub(super) fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
