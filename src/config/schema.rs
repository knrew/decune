use std::{collections::BTreeMap, fmt, marker::PhantomData};

use serde::{
    Deserialize, Deserializer,
    de::{self, IntoDeserializer, MapAccess, Visitor, value::MapAccessDeserializer},
};
use toml::{Spanned, Value};

use super::{
    layer::LayerHook,
    network::{RawCompose, RawForward},
    types::{DotfileConflict, GitHttpsMode, SshAgentMode},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawDecuneConfig {
    pub version: Spanned<Value>,
    pub use_global_config: Option<Spanned<bool>>,
    pub host: Option<Spanned<Setting<Host>>>,
    #[serde(default)]
    pub session: Session,
    #[serde(default)]
    pub features: BTreeMap<String, Spanned<Setting<BTreeMap<String, Value>>>>,
    #[serde(default)]
    pub container_env: BTreeMap<String, String>,
    #[serde(default)]
    pub remote_env: BTreeMap<String, String>,
    #[serde(default)]
    pub dotfiles: BTreeMap<String, Spanned<Setting<Dotfile>>>,
    #[serde(default)]
    pub mounts: BTreeMap<String, Spanned<Setting<Mount>>>,
    #[serde(default)]
    pub forward: RawForward,
    pub compose: Option<RawCompose>,
    #[serde(default)]
    pub hooks: Hooks,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Setting<T> {
    Set(T),
    Remove,
}

// Untagged deserialization loses the key and span of errors inside a table.
impl<'de, T: Deserialize<'de>> Deserialize<'de> for Setting<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SettingVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for SettingVisitor<T> {
            type Value = Setting<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a setting or false")
            }

            fn visit_bool<E: de::Error>(self, value: bool) -> Result<Self::Value, E> {
                if value {
                    Err(E::custom("expected a setting or false"))
                } else {
                    Ok(Setting::Remove)
                }
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                T::deserialize(value.into_deserializer()).map(Setting::Set)
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Setting::Set)
            }
        }

        deserializer.deserialize_any(SettingVisitor(PhantomData))
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Host {
    pub git_user: bool,
    pub git_https: GitHttpsMode,
    pub ssh_agent: SshAgentMode,
    pub github_cli: bool,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Session {
    pub shell: Option<Spanned<Setting<String>>>,
    pub container_cli: Option<bool>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Access {
    Ro,
    Rw,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Dotfile {
    pub source: String,
    pub access: Option<Access>,
    pub resolve_symlink: Option<bool>,
    #[serde(default)]
    pub on_conflict: DotfileConflict,
}

#[derive(Deserialize)]
#[serde(
    untagged,
    deny_unknown_fields,
    expecting = "a mount with exactly one of bind, volume or anonymous = true"
)]
pub(super) enum Mount {
    Bind {
        bind: String,
        access: Option<Access>,
        create_dir: Option<bool>,
        resolve_symlink: Option<bool>,
    },
    Volume {
        volume: String,
        access: Option<Access>,
    },
    Anonymous {
        anonymous: bool,
        access: Option<Access>,
    },
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Hooks {
    pub before_initialize: Vec<Spanned<LayerHook>>,
    pub after_initialize: Vec<Spanned<LayerHook>>,
    pub before_on_create: Vec<Spanned<LayerHook>>,
    pub after_on_create: Vec<Spanned<LayerHook>>,
    pub before_update_content: Vec<Spanned<LayerHook>>,
    pub after_update_content: Vec<Spanned<LayerHook>>,
    pub before_post_create: Vec<Spanned<LayerHook>>,
    pub after_post_create: Vec<Spanned<LayerHook>>,
    pub before_post_start: Vec<Spanned<LayerHook>>,
    pub after_post_start: Vec<Spanned<LayerHook>>,
    pub before_post_attach: Vec<Spanned<LayerHook>>,
    pub after_post_attach: Vec<Spanned<LayerHook>>,
}
