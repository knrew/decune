mod git;
mod github;
mod mounts;
mod runtime;
mod ssh;

#[cfg(test)]
pub(crate) use git::GitCredentialCommand;
pub(crate) use git::{
    GitCredentialExecutor, SystemGitCredentialExecutor, handle_git_credential_request,
    invoked_as_git_credential_helper, prepare_git_credential_runtime, run_git_credential_helper,
    setup_git_credentials,
};
pub(crate) use github::{
    GithubCliJoin, GithubCliRelease, GithubCliSession, cleanup_github_cli_token_file,
    clear_idle as clear_idle_github_cli_session, ensure_no_active_github_session, lock_workspace,
    prepare_empty_github_token_mount, remove_github_cli_token_file, remove_runtime_tokens,
};
pub use mounts::{CredentialForwarding, CredentialMountPlan};
pub(crate) use runtime::{
    DECUNE_RUNTIME_TARGET, GITHUB_CLI_CONFIG_TARGET, GITHUB_CLI_LEGACY_TOKEN_DIR_TARGET,
    GITHUB_CLI_TOKEN_TARGET, SSH_AGENT_SOCKET_TARGET,
};
#[cfg(test)]
pub use ssh::SshAgentSocket;
