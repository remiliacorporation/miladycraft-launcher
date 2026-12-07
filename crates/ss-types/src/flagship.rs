use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::pack::LoaderFamily;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlagshipProfile {
    pub schema: u32,
    pub app_name: String,
    pub brand_title: String,
    pub brand_subtitle: String,
    pub default_channel: String,
    #[serde(default)]
    pub homepage_url: Option<String>,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub channel_public_key_hex: String,
    #[serde(default)]
    pub msa_client_id: String,
    #[serde(default)]
    pub remote_config_url: Option<String>,
    pub channels: Vec<FlagshipChannel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlagshipChannel {
    pub id: String,
    pub name: String,
    pub description: String,
    pub pointer_url: String,
    #[serde(default)]
    pub legacy_packwiz_url: Option<String>,
    pub minecraft_version: String,
    pub loader_family: LoaderFamily,
    #[serde(default)]
    pub loader_version: Option<String>,
    pub java_major: u32,
    pub recommended_memory_mb: u32,
    #[serde(default)]
    pub quick_play_server: Option<String>,
    #[serde(default)]
    pub internal: bool,
}

impl FlagshipProfile {
    pub fn parse_toml(text: &str) -> Result<Self> {
        toml::from_str(text).context("failed to parse flagship.toml")
    }

    pub fn channel(&self, id: &str) -> Option<&FlagshipChannel> {
        self.channels.iter().find(|c| c.id == id)
    }

    pub fn default_channel_spec(&self) -> Option<&FlagshipChannel> {
        self.channel(&self.default_channel)
            .or_else(|| self.channels.first())
    }
}
