use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::hash::HashSpec;
use crate::patch::PatchFileSpec;

pub const PACK_MANIFEST_SCHEMA: &str = "smoothstone.manifest.v1";
pub const CHANNEL_POINTER_SCHEMA: &str = "smoothstone.channel.v1";

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum LoaderFamily {
    #[default]
    Vanilla,
    NeoForge,
    Fabric,
    Quilt,
    Forge,
}

impl std::fmt::Display for LoaderFamily {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.display_name())
    }
}

impl LoaderFamily {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "vanilla" | "none" => Some(Self::Vanilla),
            "neoforge" => Some(Self::NeoForge),
            "fabric" => Some(Self::Fabric),
            "quilt" => Some(Self::Quilt),
            "forge" => Some(Self::Forge),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Vanilla => "vanilla",
            Self::NeoForge => "neoforge",
            Self::Fabric => "fabric",
            Self::Quilt => "quilt",
            Self::Forge => "forge",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Vanilla => "Vanilla",
            Self::NeoForge => "NeoForge",
            Self::Fabric => "Fabric",
            Self::Quilt => "Quilt",
            Self::Forge => "Forge",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoaderSpec {
    pub family: LoaderFamily,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installer_sha256: Option<String>,
}

impl LoaderSpec {
    pub fn vanilla() -> Self {
        Self {
            family: LoaderFamily::Vanilla,
            version: None,
            installer_sha256: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PackSide {
    #[default]
    Both,
    Client,
    Server,
}

impl PackSide {
    pub fn matches_target(self, target: Self) -> bool {
        match (self, target) {
            (Self::Both, _) | (_, Self::Both) => true,
            (a, b) => a == b,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Both => "both",
            Self::Client => "client",
            Self::Server => "server",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum FilePolicy {
    /// Pack-owned (e.g. kubejs scripts); user edits are backed up before replacing.
    Replace,
    /// Updated only if current hash matches last installed hash.
    #[default]
    Track,
    /// Written only if missing on disk.
    Seed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DistributionStatus {
    #[default]
    Open,
    Restricted,
    Direct,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JavaRequirement {
    pub major: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryRecommendation {
    pub recommended_mb: u32,
    #[serde(default = "default_min_memory_mb")]
    pub min_mb: u32,
}

const fn default_min_memory_mb() -> u32 {
    2048
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct VariantConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_suffix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minecraft: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loader: Option<LoaderSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quick_play: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub remove_mods: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub remove_files: BTreeSet<String>,
}

/// Authoring root document: `smoothstone.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackProject {
    #[serde(default = "default_project_schema")]
    pub schema: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    pub minecraft: String,
    pub loader: LoaderSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub java: Option<JavaRequirement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<MemoryRecommendation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quick_play: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub file_policies: BTreeMap<String, FilePolicy>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub variants: BTreeMap<String, VariantConfig>,
}

const fn default_project_schema() -> u32 {
    1
}

/// Authoring mod intent file: `mods.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ModsFile {
    #[serde(default)]
    pub mods: BTreeMap<String, ModIntent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ModIntent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cf: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cf_file: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mr_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gh: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    /// Target directory relative to instance game dir (defaults to `mods`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dest_dir: Option<String>,
    #[serde(default)]
    pub side: PackSide,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub only: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub except: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub pin: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub optional: bool,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub default_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<HashSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_true(value: &bool) -> bool {
    *value
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ProviderMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curseforge_project: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curseforge_file: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modrinth_project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modrinth_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_tag: Option<String>,
}

/// One sorted JSONL record in `smoothstone.lock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockEntry {
    pub id: String,
    pub name: String,
    /// Relative destination path under game dir (e.g. `mods/jei-19.21.jar`).
    pub dest: String,
    #[serde(default)]
    pub side: PackSide,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub only: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub except: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_hash: Option<HashSpec>,
    pub sources: Vec<String>,
    #[serde(default)]
    pub distribution: DistributionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderMeta>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub optional: bool,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub default_enabled: bool,
}

impl LockEntry {
    pub fn applies_to_variant(&self, variant: &str) -> bool {
        if !self.only.is_empty() && !self.only.iter().any(|v| v == variant) {
            return false;
        }
        if self.except.iter().any(|v| v == variant) {
            return false;
        }
        true
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestArtifact {
    pub id: String,
    pub name: String,
    pub dest: String,
    pub side: PackSide,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_hash: Option<HashSpec>,
    pub sources: Vec<String>,
    #[serde(default)]
    pub distribution: DistributionStatus,
    #[serde(default, skip_serializing_if = "is_false")]
    pub optional: bool,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub default_enabled: bool,
}

impl ManifestArtifact {
    pub fn preferred_hash(&self) -> Option<HashSpec> {
        if let Some(sha256) = &self.sha256 {
            return HashSpec::sha256(sha256.clone()).ok();
        }
        self.upstream_hash.clone()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleRef {
    pub sha256: String,
    pub size: u64,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverrideFileEntry {
    pub path: String,
    pub sha256: String,
    pub size: u64,
    pub side: PackSide,
    pub policy: FilePolicy,
}

/// Immutable, deterministic published manifest (`manifests/<sha256>.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestV1 {
    pub schema: String,
    pub pack_id: String,
    pub name: String,
    pub version: String,
    pub variant: String,
    pub minecraft: String,
    pub loader: LoaderSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub java: Option<JavaRequirement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<MemoryRecommendation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quick_play: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
    pub artifacts: Vec<ManifestArtifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overrides_bundle: Option<BundleRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub override_files: Vec<OverrideFileEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub patches: Vec<PatchFileSpec>,
}

/// Tiny mutable channel pointer (`channels/<channel>.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelPointerV1 {
    pub schema: String,
    pub channel: String,
    pub seq: u64,
    pub published_at: String,
    pub pack_version: String,
    pub manifest_sha256: String,
    pub manifest_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_launcher: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changelog_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_ed25519: Option<String>,
}

impl ChannelPointerV1 {
    /// Deterministic canonical bytes signed by Ed25519 (excludes `signature_ed25519` itself).
    pub fn signing_payload(&self) -> Vec<u8> {
        let mut unsigned = self.clone();
        unsigned.signature_ed25519 = None;
        serde_json::to_vec(&unsigned).expect("ChannelPointerV1 serialization is infallible")
    }
}
