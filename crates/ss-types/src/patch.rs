use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PatchFormat {
    McOptions,
    Toml,
    Json,
    Properties,
    Snbt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PatchMode {
    /// Respect user edits; only advance when current == last_written or force_rev bumps.
    #[default]
    Default,
    /// Always write desired value (for mandatory server/pack invariants).
    Enforce,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PatchOnRemove {
    /// Leave the file value untouched when the pack removes this patch rule.
    #[default]
    Keep,
    /// Restore `original_before_patch` if the user has not diverged from `last_written`.
    Restore,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PatchValue {
    Bool(bool),
    Int(i64),
    String(String),
    Json(Value),
}

impl PatchValue {
    pub fn as_json(&self) -> Value {
        match self {
            Self::Bool(v) => Value::Bool(*v),
            Self::Int(v) => Value::Number((*v).into()),
            Self::String(v) => Value::String(v.clone()),
            Self::Json(v) => v.clone(),
        }
    }

    pub fn as_text_scalar(&self) -> String {
        match self {
            Self::Bool(v) => v.to_string(),
            Self::Int(v) => v.to_string(),
            Self::String(v) => v.clone(),
            Self::Json(Value::String(s)) => s.clone(),
            Self::Json(v) => v.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyPatchRule {
    /// Path segments (array rather than dotted string because keys like `key_key.inventory` contain dots).
    pub path: Vec<String>,
    pub value: PatchValue,
    /// Initial values treated as pack/vanilla defaults eligible for first-time adoption overwrite.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replaces: Vec<PatchValue>,
    /// Incrementing `force_rev` applies `value` once even if the user previously diverged.
    #[serde(default)]
    pub force_rev: u32,
    #[serde(default)]
    pub mode: PatchMode,
    #[serde(default)]
    pub on_remove: PatchOnRemove,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListPatchRule {
    pub path: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ensure: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchFileSpec {
    pub file: String,
    pub format: PatchFormat,
    #[serde(default = "default_true")]
    pub create_if_missing: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub set: Vec<KeyPatchRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lists: Vec<ListPatchRule>,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchKeyRecord {
    pub last_written: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_before_patch: Option<Value>,
    #[serde(default)]
    pub force_rev: u32,
    #[serde(default)]
    pub diverged: bool,
    #[serde(default)]
    pub on_remove: PatchOnRemove,
    pub last_applied_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PatchLedger {
    #[serde(default = "default_ledger_schema")]
    pub schema: u32,
    /// Map of relative file path -> (canonical key path string -> PatchKeyRecord).
    #[serde(default)]
    pub files: BTreeMap<String, BTreeMap<String, PatchKeyRecord>>,
}

const fn default_ledger_schema() -> u32 {
    1
}

impl PatchLedger {
    pub fn canonical_key(path: &[String]) -> String {
        serde_json::to_string(path).expect("string array serialization is infallible")
    }
}
