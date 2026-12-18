pub(crate) mod canonical;
pub(crate) mod hash;
pub(crate) mod layer;
pub(crate) mod load;
pub(crate) mod merge;
mod network;
pub(crate) mod path;
pub(crate) mod ports;
pub(crate) mod resolved;
pub(crate) mod schema;
pub(crate) mod types;
pub(crate) mod variables;
pub(crate) use hash::FeatureLockHashEntry;
pub(crate) use hash::{
    ComposeGeneratedOverrideHashInput, ConfigHashInput, MountBindOptionsHashInput, MountHashInput,
    MountVolumeDriverConfigHashInput, MountVolumeOptionsHashInput, StartupCommandHashInput,
    UidGidSyncHashInput, UidGidSyncHashState, config_hash,
};
pub(crate) use layer::{ConfigLayer, ConfigMergeInput};
pub(crate) use merge::resolve_config;
