use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::pack::LoaderSpec;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum JvmTuningPreset {
    /// Lean client-tuned G1GC + Java 25 Compact Object Headers (default; safe down to 8 GB RAM).
    #[default]
    ClientBalanced,
    /// Generational ZGC + Compact Object Headers (opt-in for 16+ GiB desktops).
    GenerationalZgc,
    /// Plain Mojang/loader JVM defaults (+ automatic Java 24/25+ compatibility flags).
    Standard,
}

impl JvmTuningPreset {
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::ClientBalanced => "G1 (default)",
            Self::GenerationalZgc => "ZGC (16 GB+)",
            Self::Standard => "JVM defaults",
        }
    }
}

impl std::fmt::Display for JvmTuningPreset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.display_name())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalSettings {
    #[serde(default = "default_settings_schema")]
    pub schema: u32,
    #[serde(default)]
    pub msa_client_id: Option<String>,
    #[serde(default)]
    pub default_memory_mb: Option<u32>,
    #[serde(default = "default_concurrency")]
    pub download_concurrency: usize,
    #[serde(default, alias = "power_mode_default")]
    pub power_mode: bool,
    #[serde(default)]
    pub show_internal_channels: bool,
    #[serde(default = "default_true")]
    pub direct_join_flagship: bool,
    #[serde(default)]
    pub active_channel: Option<String>,
    #[serde(default)]
    pub active_account_uuid: Option<String>,
    #[serde(default)]
    pub close_launcher_on_launch: bool,
    #[serde(default)]
    pub custom_java_overrides: BTreeMap<u32, PathBuf>,
}

const fn default_settings_schema() -> u32 {
    1
}

const fn default_concurrency() -> usize {
    12
}

const fn default_true() -> bool {
    true
}

impl Default for GlobalSettings {
    fn default() -> Self {
        Self {
            schema: default_settings_schema(),
            msa_client_id: None,
            default_memory_mb: None,
            download_concurrency: default_concurrency(),
            power_mode: false,
            show_internal_channels: false,
            direct_join_flagship: true,
            active_channel: None,
            active_account_uuid: None,
            close_launcher_on_launch: false,
            custom_java_overrides: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountStatus {
    Active,
    NeedsReauth,
    OfflineOnly,
    DevLocal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountProfile {
    pub uuid: String,
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xuid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skin_url: Option<String>,
    pub status: AccountStatus,
    pub is_microsoft: bool,
    pub last_verified_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstancePackBinding {
    pub pack_id: String,
    pub channel: String,
    pub pointer_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_packwiz_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key_hex: Option<String>,
    #[serde(default = "default_true")]
    pub auto_update: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceConfig {
    #[serde(default = "default_settings_schema")]
    pub schema: u32,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub flagship: bool,
    pub minecraft: String,
    pub loader: LoaderSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub java_major: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub java_override: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_max_mb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_min_mb: Option<u32>,
    #[serde(default)]
    pub jvm_preset: JvmTuningPreset,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_jvm_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_game_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quick_play_server: Option<String>,
    #[serde(default)]
    pub quick_play_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack: Option<InstancePackBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_played_at: Option<String>,
    #[serde(default)]
    pub total_play_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnedFileRecord {
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mod_id: Option<String>,
    pub policy: crate::pack::FilePolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PackSyncState {
    #[serde(default = "default_settings_schema")]
    pub schema: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_manifest_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_pack_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_minecraft: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_loader: Option<LoaderSpec>,
    #[serde(default)]
    pub applied_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pointer_etag: Option<String>,
    #[serde(default)]
    pub owned_files: BTreeMap<String, OwnedFileRecord>,
    /// User-disabled pack mod IDs — preserved even when a mod updates to a new filename.
    #[serde(default)]
    pub disabled_mod_ids: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_synced_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledModEntry {
    pub filename: String,
    pub path: PathBuf,
    pub enabled: bool,
    pub pack_managed: bool,
    pub mod_id: Option<String>,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceSummary {
    pub id: String,
    pub name: String,
    pub flagship: bool,
    pub minecraft: String,
    pub loader: LoaderSpec,
    pub pack_version: Option<String>,
    pub channel: Option<String>,
    pub mod_count: usize,
    pub running: bool,
    pub last_played_at: Option<String>,
}
