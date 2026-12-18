use serde::{Deserialize, Serialize};

pub(crate) const DEFAULT_PORT_HOST_IP: &str = "127.0.0.1";
pub(crate) const DEFAULT_AUTO_PORT_MIN: u16 = 1024;
pub(crate) const DEFAULT_AUTO_PORT_MAX: u16 = 32767;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum DotfileConflict {
    #[default]
    Fail,
    ReplaceSymlink,
    Backup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MountType {
    Bind,
    Volume,
    Tmpfs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum PortProtocol {
    Tcp,
    // Kept for future UDP support; input parsers reject UDP explicitly.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "UDP is represented for defensive handling and future support, but input parsers reject it today."
        )
    )]
    Udp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AutoForwardMode {
    #[default]
    Notify,
    Silent,
    Ignore,
    Off,
}

impl AutoForwardMode {
    pub(crate) const fn default_action(self) -> OnAutoForward {
        match self {
            Self::Notify => OnAutoForward::Notify,
            Self::Silent => OnAutoForward::Silent,
            Self::Ignore | Self::Off => OnAutoForward::Ignore,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OnAutoForward {
    Notify,
    Silent,
    Ignore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum GitHttpsMode {
    #[default]
    Off,
    ReadOnly,
    ReadWrite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SshAgentMode {
    #[default]
    Off,
    Auto,
    Required,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(
    untagged,
    expecting = "a shell command string or an array of arguments"
)]
pub(crate) enum Command {
    Shell(String),
    Args(Vec<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum HookLocation {
    Host,
    Container,
}
