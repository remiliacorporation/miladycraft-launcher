use std::collections::BTreeSet;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ss_types::{
    KeyPatchRule, PatchFileSpec, PatchFormat, PatchKeyRecord, PatchLedger, PatchMode,
    PatchOnRemove, PatchValue,
};

pub mod formats;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PatchActionKind {
    CreatedKey,
    UpdatedKey,
    AdoptedExisting,
    PreservedUserEdit,
    ConvergedToPack,
    ForcedUpdate,
    EnforcedUpdate,
    RestoredRemoved,
    DroppedRemoved,
    ListUpdated,
    SkippedMissingFile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchAction {
    pub file: String,
    pub path: Vec<String>,
    pub kind: PatchActionKind,
    pub previous: Option<Value>,
    pub current: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchApplyReport {
    pub file: String,
    pub modified: bool,
    pub updated_bytes: Option<Vec<u8>>,
    pub actions: Vec<PatchAction>,
}

/// Applies one `PatchFileSpec` against optional existing file bytes using key-level
/// three-way merge against `ledger`. Never mutates disk directly.
pub fn apply_patch_bytes(
    current_bytes: Option<&[u8]>,
    spec: &PatchFileSpec,
    ledger: &mut PatchLedger,
    world_data_version: Option<u32>,
) -> Result<PatchApplyReport> {
    if current_bytes.is_none() && !spec.create_if_missing {
        return Ok(PatchApplyReport {
            file: spec.file.clone(),
            modified: false,
            updated_bytes: None,
            actions: vec![PatchAction {
                file: spec.file.clone(),
                path: Vec::new(),
                kind: PatchActionKind::SkippedMissingFile,
                previous: None,
                current: None,
            }],
        });
    }

    let missing_mc_version_header = spec.format == PatchFormat::McOptions
        && world_data_version.is_some()
        && current_bytes
            .and_then(|b| std::str::from_utf8(b).ok())
            .is_some_and(|s| formats::LineKvDoc::parse(s, ':').get("version").is_none());

    let mut doc = formats::FormatDocument::parse(spec.format, current_bytes, world_data_version)
        .with_context(|| format!("failed to parse {} as {:?}", spec.file, spec.format))?;
    let file_ledger = ledger.files.entry(spec.file.clone()).or_default();
    let now = Utc::now().to_rfc3339();
    let mut actions = Vec::new();
    let mut modified = current_bytes.is_none() || missing_mc_version_header;
    let mut active_keys = BTreeSet::new();

    for rule in &spec.set {
        let key_id = PatchLedger::canonical_key(&rule.path);
        active_keys.insert(key_id.clone());
        let desired = rule.value.as_json();
        let current = doc.get(&rule.path);

        if rule.mode == PatchMode::Enforce {
            if !current
                .as_ref()
                .is_some_and(|c| semantically_equal(spec.format, c, &desired))
            {
                doc.set(&rule.path, &desired)?;
                modified = true;
                actions.push(PatchAction {
                    file: spec.file.clone(),
                    path: rule.path.clone(),
                    kind: PatchActionKind::EnforcedUpdate,
                    previous: current.clone(),
                    current: Some(desired.clone()),
                });
            }
            file_ledger.insert(
                key_id,
                PatchKeyRecord {
                    last_written: desired,
                    original_before_patch: file_ledger
                        .get(&PatchLedger::canonical_key(&rule.path))
                        .and_then(|r| r.original_before_patch.clone())
                        .or(current),
                    force_rev: rule.force_rev,
                    diverged: false,
                    on_remove: rule.on_remove,
                    last_applied_at: now.clone(),
                },
            );
            continue;
        }

        match file_ledger.get(&key_id).cloned() {
            None => match current {
                None => {
                    doc.set(&rule.path, &desired)?;
                    modified = true;
                    actions.push(PatchAction {
                        file: spec.file.clone(),
                        path: rule.path.clone(),
                        kind: PatchActionKind::CreatedKey,
                        previous: None,
                        current: Some(desired.clone()),
                    });
                    file_ledger.insert(
                        key_id,
                        PatchKeyRecord {
                            last_written: desired,
                            original_before_patch: None,
                            force_rev: rule.force_rev,
                            diverged: false,
                            on_remove: rule.on_remove,
                            last_applied_at: now.clone(),
                        },
                    );
                }
                Some(cur) if semantically_equal(spec.format, &cur, &desired) => {
                    actions.push(PatchAction {
                        file: spec.file.clone(),
                        path: rule.path.clone(),
                        kind: PatchActionKind::AdoptedExisting,
                        previous: Some(cur.clone()),
                        current: Some(desired.clone()),
                    });
                    file_ledger.insert(
                        key_id,
                        PatchKeyRecord {
                            last_written: desired,
                            original_before_patch: Some(cur),
                            force_rev: rule.force_rev,
                            diverged: false,
                            on_remove: rule.on_remove,
                            last_applied_at: now.clone(),
                        },
                    );
                }
                Some(cur)
                    if rule
                        .replaces
                        .iter()
                        .any(|r| semantically_equal(spec.format, &cur, &r.as_json())) =>
                {
                    doc.set(&rule.path, &desired)?;
                    modified = true;
                    actions.push(PatchAction {
                        file: spec.file.clone(),
                        path: rule.path.clone(),
                        kind: PatchActionKind::UpdatedKey,
                        previous: Some(cur.clone()),
                        current: Some(desired.clone()),
                    });
                    file_ledger.insert(
                        key_id,
                        PatchKeyRecord {
                            last_written: desired,
                            original_before_patch: Some(cur),
                            force_rev: rule.force_rev,
                            diverged: false,
                            on_remove: rule.on_remove,
                            last_applied_at: now.clone(),
                        },
                    );
                }
                Some(cur) => {
                    // User already has a customized value not in `replaces`: respect it.
                    actions.push(PatchAction {
                        file: spec.file.clone(),
                        path: rule.path.clone(),
                        kind: PatchActionKind::PreservedUserEdit,
                        previous: Some(cur.clone()),
                        current: Some(cur.clone()),
                    });
                    file_ledger.insert(
                        key_id,
                        PatchKeyRecord {
                            last_written: desired,
                            original_before_patch: Some(cur),
                            force_rev: rule.force_rev,
                            diverged: true,
                            on_remove: rule.on_remove,
                            last_applied_at: now.clone(),
                        },
                    );
                }
            },
            Some(mut rec) => {
                if rule.force_rev > rec.force_rev {
                    if !current
                        .as_ref()
                        .is_some_and(|c| semantically_equal(spec.format, c, &desired))
                    {
                        doc.set(&rule.path, &desired)?;
                        modified = true;
                    }
                    actions.push(PatchAction {
                        file: spec.file.clone(),
                        path: rule.path.clone(),
                        kind: PatchActionKind::ForcedUpdate,
                        previous: current,
                        current: Some(desired.clone()),
                    });
                    rec.last_written = desired;
                    rec.force_rev = rule.force_rev;
                    rec.diverged = false;
                    rec.on_remove = rule.on_remove;
                    rec.last_applied_at = now.clone();
                    file_ledger.insert(key_id, rec);
                } else {
                    match current {
                        None => {
                            // Key disappeared (e.g., mod temporarily removed/re-saved): re-add without flipping divergence.
                            doc.set(&rule.path, &desired)?;
                            modified = true;
                            actions.push(PatchAction {
                                file: spec.file.clone(),
                                path: rule.path.clone(),
                                kind: PatchActionKind::CreatedKey,
                                previous: None,
                                current: Some(desired.clone()),
                            });
                            rec.last_written = desired;
                            rec.on_remove = rule.on_remove;
                            rec.last_applied_at = now.clone();
                            file_ledger.insert(key_id, rec);
                        }
                        Some(cur) if semantically_equal(spec.format, &cur, &desired) => {
                            if rec.diverged {
                                actions.push(PatchAction {
                                    file: spec.file.clone(),
                                    path: rule.path.clone(),
                                    kind: PatchActionKind::ConvergedToPack,
                                    previous: Some(cur),
                                    current: Some(desired.clone()),
                                });
                            }
                            rec.last_written = desired;
                            rec.diverged = false;
                            rec.on_remove = rule.on_remove;
                            rec.last_applied_at = now.clone();
                            file_ledger.insert(key_id, rec);
                        }
                        Some(cur)
                            if !rec.diverged
                                && semantically_equal(spec.format, &cur, &rec.last_written) =>
                        {
                            // Unmodified since our last write: pack bump propagates automatically.
                            doc.set(&rule.path, &desired)?;
                            modified = true;
                            actions.push(PatchAction {
                                file: spec.file.clone(),
                                path: rule.path.clone(),
                                kind: PatchActionKind::UpdatedKey,
                                previous: Some(cur),
                                current: Some(desired.clone()),
                            });
                            rec.last_written = desired;
                            rec.on_remove = rule.on_remove;
                            rec.last_applied_at = now.clone();
                            file_ledger.insert(key_id, rec);
                        }
                        Some(cur) => {
                            // User modified the value: preserve it and mark diverged.
                            actions.push(PatchAction {
                                file: spec.file.clone(),
                                path: rule.path.clone(),
                                kind: PatchActionKind::PreservedUserEdit,
                                previous: Some(cur.clone()),
                                current: Some(cur),
                            });
                            rec.diverged = true;
                            rec.on_remove = rule.on_remove;
                            rec.last_applied_at = now.clone();
                            file_ledger.insert(key_id, rec);
                        }
                    }
                }
            }
        }
    }

    // Handle keys removed from this patch spec.
    let stale_keys: Vec<String> = file_ledger
        .keys()
        .filter(|k| !active_keys.contains(*k))
        .cloned()
        .collect();
    for key_id in stale_keys {
        if let Some(rec) = file_ledger.remove(&key_id) {
            let path: Vec<String> = serde_json::from_str(&key_id).unwrap_or_default();
            if rec.on_remove == PatchOnRemove::Restore
                && !rec.diverged
                && let Some(orig) = rec.original_before_patch
                && let Some(cur) = doc.get(&path)
                && semantically_equal(spec.format, &cur, &rec.last_written)
            {
                doc.set(&path, &orig)?;
                modified = true;
                actions.push(PatchAction {
                    file: spec.file.clone(),
                    path,
                    kind: PatchActionKind::RestoredRemoved,
                    previous: Some(cur),
                    current: Some(orig),
                });
            } else {
                actions.push(PatchAction {
                    file: spec.file.clone(),
                    path,
                    kind: PatchActionKind::DroppedRemoved,
                    previous: None,
                    current: None,
                });
            }
        }
    }

    // Apply set-semantics list rules (ensure / remove).
    for list_rule in &spec.lists {
        if doc.apply_list_rule(&list_rule.path, &list_rule.ensure, &list_rule.remove)? {
            modified = true;
            actions.push(PatchAction {
                file: spec.file.clone(),
                path: list_rule.path.clone(),
                kind: PatchActionKind::ListUpdated,
                previous: None,
                current: doc.get(&list_rule.path),
            });
        }
    }

    let updated_bytes = if modified { Some(doc.render()?) } else { None };

    Ok(PatchApplyReport {
        file: spec.file.clone(),
        modified,
        updated_bytes,
        actions,
    })
}

/// Converts a Miladycraft `keybind-baseline.properties` file into a native
/// `options.txt` key-level `PatchFileSpec`.
pub fn parse_keybind_baseline_properties(text: &str) -> Result<PatchFileSpec> {
    let mut rules = Vec::new();
    let mut force_rev = 0_u32;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('!') {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        if key == "baseline.version" {
            // Stable small revision bump if baseline version changes; default 0 allows user overrides.
            let _ = val;
            force_rev = 0;
            continue;
        }
        if key.starts_with("key_") {
            rules.push(KeyPatchRule {
                path: vec![key.to_owned()],
                value: PatchValue::String(val.to_owned()),
                replaces: vec![PatchValue::String("key.keyboard.unknown".to_owned())],
                force_rev,
                mode: PatchMode::Default,
                on_remove: PatchOnRemove::Keep,
            });
        }
    }
    if rules.is_empty() {
        bail!("keybind baseline contained no key_* entries");
    }
    Ok(PatchFileSpec {
        file: "options.txt".to_owned(),
        format: PatchFormat::McOptions,
        create_if_missing: true,
        set: rules,
        lists: Vec::new(),
    })
}

/// Semantic equality across config formats so game re-serialization
/// (`1` vs `1.0`, SNBT suffixes `1b` vs `1`, properties escapes) never looks
/// like a user divergence.
pub fn semantically_equal(format: PatchFormat, a: &Value, b: &Value) -> bool {
    if a == b {
        return true;
    }
    if let (Some(fa), Some(fb)) = (as_f64(a), as_f64(b)) {
        return (fa - fb).abs() <= 1e-9;
    }
    if let (Some(sa), Some(sb)) = (as_scalar_string(a), as_scalar_string(b)) {
        let na = normalize_scalar(format, &sa);
        let nb = normalize_scalar(format, &sb);
        if na == nb {
            return true;
        }
        if let (Ok(fa), Ok(fb)) = (na.parse::<f64>(), nb.parse::<f64>()) {
            return (fa - fb).abs() <= 1e-9;
        }
    }
    false
}

fn as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

fn as_scalar_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn normalize_scalar(format: PatchFormat, raw: &str) -> String {
    let trimmed = raw.trim();
    match format {
        PatchFormat::Snbt => {
            let unquoted = trimmed
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(trimmed);
            let stripped_suffix = if unquoted.len() > 1
                && unquoted.chars().last().is_some_and(|c| {
                    matches!(c, 'b' | 'B' | 's' | 'S' | 'l' | 'L' | 'f' | 'F' | 'd' | 'D')
                })
                && unquoted[..unquoted.len() - 1]
                    .chars()
                    .all(|c| c.is_ascii_digit() || matches!(c, '-' | '.' | '+'))
            {
                &unquoted[..unquoted.len() - 1]
            } else {
                unquoted
            };
            stripped_suffix.to_owned()
        }
        PatchFormat::Properties => trimmed
            .replace("\\:", ":")
            .replace("\\=", "=")
            .replace("\\\\", "\\"),
        PatchFormat::McOptions | PatchFormat::Toml | PatchFormat::Json => trimmed.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ss_types::ListPatchRule;

    #[test]
    fn options_txt_key_patch_preserves_graphics_audio_and_user_edits() {
        let initial = concat!(
            "version:3955\n",
            "gamma:0.8\n",
            "renderDistance:16\n",
            "lastServer:38.246.35.98:25565\n",
            "key_key.attack:key.mouse.left\n",
            "key_key.dance:key.keyboard.unknown\n",
            "key_key.voice:key.keyboard.v:CONTROL\n",
            "resourcePacks:[\"vanilla\"]\n",
        );

        let mut ledger = PatchLedger::default();
        let spec_v1 = PatchFileSpec {
            file: "options.txt".to_owned(),
            format: PatchFormat::McOptions,
            create_if_missing: true,
            set: vec![
                KeyPatchRule {
                    path: vec!["key_key.dance".to_owned()],
                    value: PatchValue::String("key.keyboard.g".to_owned()),
                    replaces: vec![PatchValue::String("key.keyboard.unknown".to_owned())],
                    force_rev: 0,
                    mode: PatchMode::Default,
                    on_remove: PatchOnRemove::Keep,
                },
                KeyPatchRule {
                    path: vec!["key_key.voice".to_owned()],
                    value: PatchValue::String("key.keyboard.k".to_owned()),
                    replaces: vec![PatchValue::String("key.keyboard.unknown".to_owned())],
                    force_rev: 0,
                    mode: PatchMode::Default,
                    on_remove: PatchOnRemove::Keep,
                },
            ],
            lists: vec![ListPatchRule {
                path: vec!["resourcePacks".to_owned()],
                ensure: vec!["file/milady.zip".to_owned()],
                remove: Vec::new(),
            }],
        };

        let r1 =
            apply_patch_bytes(Some(initial.as_bytes()), &spec_v1, &mut ledger, Some(3955)).unwrap();
        assert!(r1.modified);
        let text1 = String::from_utf8(r1.updated_bytes.unwrap()).unwrap();
        assert!(text1.contains("gamma:0.8\n"));
        assert!(text1.contains("renderDistance:16\n"));
        assert!(text1.contains("lastServer:38.246.35.98:25565\n"));
        // key_key.dance was unknown (in replaces) -> updated to g
        assert!(text1.contains("key_key.dance:key.keyboard.g\n"));
        // key_key.voice was user-customized with modifier -> preserved!
        assert!(text1.contains("key_key.voice:key.keyboard.v:CONTROL\n"));
        // resourcePacks ensured without removing vanilla
        assert!(text1.contains("resourcePacks:[\"vanilla\",\"file/milady.zip\"]\n"));

        // Pack bumps key_key.dance from g -> h; user never touched it -> propagates!
        let mut spec_v2 = spec_v1.clone();
        spec_v2.set[0].value = PatchValue::String("key.keyboard.h".to_owned());
        let r2 =
            apply_patch_bytes(Some(text1.as_bytes()), &spec_v2, &mut ledger, Some(3955)).unwrap();
        assert!(r2.modified);
        let text2 = String::from_utf8(r2.updated_bytes.unwrap()).unwrap();
        assert!(text2.contains("key_key.dance:key.keyboard.h\n"));
        assert!(text2.contains("key_key.voice:key.keyboard.v:CONTROL\n"));

        // User now customizes key_key.dance to z; pack later bumps to j -> user wins!
        let user_edited = text2.replace(
            "key_key.dance:key.keyboard.h",
            "key_key.dance:key.keyboard.z",
        );
        let mut spec_v3 = spec_v2.clone();
        spec_v3.set[0].value = PatchValue::String("key.keyboard.j".to_owned());
        let r3 = apply_patch_bytes(
            Some(user_edited.as_bytes()),
            &spec_v3,
            &mut ledger,
            Some(3955),
        )
        .unwrap();
        assert!(!r3.modified);
        assert!(
            r3.actions.iter().any(
                |a| a.kind == PatchActionKind::PreservedUserEdit && a.path == ["key_key.dance"]
            )
        );

        // Pack explicitly increments force_rev = 1 -> overrides once and logs previous value!
        let mut spec_v4 = spec_v3.clone();
        spec_v4.set[0].force_rev = 1;
        let r4 = apply_patch_bytes(
            Some(user_edited.as_bytes()),
            &spec_v4,
            &mut ledger,
            Some(3955),
        )
        .unwrap();
        assert!(r4.modified);
        let text4 = String::from_utf8(r4.updated_bytes.unwrap()).unwrap();
        assert!(text4.contains("key_key.dance:key.keyboard.j\n"));
    }

    #[test]
    fn toml_patch_preserves_comments_and_formatting() {
        let initial = "# Important user comment\n[display]\n# keep me\nfov = 90\nvsync = false\n";
        let mut ledger = PatchLedger::default();
        let spec = PatchFileSpec {
            file: "config/example.toml".to_owned(),
            format: PatchFormat::Toml,
            create_if_missing: true,
            set: vec![KeyPatchRule {
                path: vec!["display".to_owned(), "vsync".to_owned()],
                value: PatchValue::Bool(true),
                replaces: vec![PatchValue::Bool(false)],
                force_rev: 0,
                mode: PatchMode::Default,
                on_remove: PatchOnRemove::Keep,
            }],
            lists: Vec::new(),
        };
        let report = apply_patch_bytes(Some(initial.as_bytes()), &spec, &mut ledger, None).unwrap();
        let rendered = String::from_utf8(report.updated_bytes.unwrap()).unwrap();
        assert!(rendered.contains("# Important user comment"));
        assert!(rendered.contains("# keep me"));
        assert!(rendered.contains("fov = 90"));
        assert!(rendered.contains("vsync = true"));
    }

    #[test]
    fn creates_options_txt_with_world_version_header() {
        let mut ledger = PatchLedger::default();
        let spec = PatchFileSpec {
            file: "options.txt".to_owned(),
            format: PatchFormat::McOptions,
            create_if_missing: true,
            set: vec![KeyPatchRule {
                path: vec!["key_key.dance".to_owned()],
                value: PatchValue::String("key.keyboard.g".to_owned()),
                replaces: Vec::new(),
                force_rev: 0,
                mode: PatchMode::Default,
                on_remove: PatchOnRemove::Keep,
            }],
            lists: Vec::new(),
        };
        let report = apply_patch_bytes(None, &spec, &mut ledger, Some(3955)).unwrap();
        let text = String::from_utf8(report.updated_bytes.unwrap()).unwrap();
        assert!(text.starts_with("version:3955\n"));
        assert!(text.contains("key_key.dance:key.keyboard.g\n"));
    }

    #[test]
    fn heals_existing_options_txt_missing_version_header() {
        let broken = "narrator:0\nnarratorHotkey:false\nonboardAccessibility:false\n";
        let mut ledger = PatchLedger::default();
        let spec = PatchFileSpec {
            file: "options.txt".to_owned(),
            format: PatchFormat::McOptions,
            create_if_missing: true,
            set: vec![KeyPatchRule {
                path: vec!["narrator".to_owned()],
                value: PatchValue::String("0".to_owned()),
                replaces: Vec::new(),
                force_rev: 0,
                mode: PatchMode::Default,
                on_remove: PatchOnRemove::Keep,
            }],
            lists: Vec::new(),
        };
        let report =
            apply_patch_bytes(Some(broken.as_bytes()), &spec, &mut ledger, Some(3955)).unwrap();
        assert!(report.modified);
        let text = String::from_utf8(report.updated_bytes.unwrap()).unwrap();
        assert!(text.starts_with("version:3955\n"));
        assert!(text.contains("narrator:0\n"));
        assert!(text.contains("onboardAccessibility:false\n"));
    }
}
