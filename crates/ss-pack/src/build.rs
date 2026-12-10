use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::Deserialize;
use ss_store::{atomic_write, atomic_write_json};
use ss_types::pack::{CHANNEL_POINTER_SCHEMA, PACK_MANIFEST_SCHEMA};
use ss_types::{
    BundleRef, ChannelPointerV1, FilePolicy, ManifestArtifact, ManifestV1, OverrideFileEntry,
    PackProject, PackSide, PatchFileSpec, detect_case_collisions, sha256_bytes,
    validate_relative_path,
};
use walkdir::WalkDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime as ZipDateTime, ZipWriter};

use crate::lock::{load_lock, load_project};
use crate::signing::sign_pointer;

#[derive(Debug, Clone)]
pub struct BuildOptions {
    pub project_dir: PathBuf,
    pub output_dir: PathBuf,
    pub variant: String,
    pub base_url: String,
    pub seq: u64,
    pub min_launcher: Option<String>,
    pub changelog_summary: Option<String>,
    pub signing_key_hex: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BuildOutput {
    pub manifest_sha256: String,
    pub manifest_path: PathBuf,
    pub bundle_path: Option<PathBuf>,
    pub pointer_path: PathBuf,
    pub manifest: ManifestV1,
    pub pointer: ChannelPointerV1,
}

#[derive(Debug, Deserialize)]
struct PatchFileContainer {
    #[serde(default)]
    patch: Vec<PatchFileSpec>,
}

/// Deterministically builds one variant into `manifests/<sha256>.json`,
/// `bundles/<sha256>.zip`, and `channels/<variant>.json`.
pub fn build_variant(opts: &BuildOptions) -> Result<BuildOutput> {
    let project = load_project(&opts.project_dir)?;
    let lock = load_lock(&opts.project_dir)?;
    let variant_cfg = project.variants.get(&opts.variant);

    let name = variant_cfg
        .and_then(|v| v.name.clone())
        .unwrap_or_else(|| project.name.clone());
    let version = match variant_cfg.and_then(|v| v.version_suffix.as_deref()) {
        Some(suffix) if !suffix.is_empty() => format!("{}+{suffix}", project.version),
        _ => project.version.clone(),
    };
    let minecraft = variant_cfg
        .and_then(|v| v.minecraft.clone())
        .unwrap_or_else(|| project.minecraft.clone());
    let loader = variant_cfg
        .and_then(|v| v.loader.clone())
        .unwrap_or_else(|| project.loader.clone());
    let quick_play = variant_cfg
        .and_then(|v| v.quick_play.clone())
        .or_else(|| project.quick_play.clone());

    let mut artifacts = Vec::new();
    for entry in lock.values() {
        if !entry.applies_to_variant(&opts.variant) {
            continue;
        }
        if variant_cfg.is_some_and(|v| v.remove_mods.contains(&entry.id)) {
            continue;
        }
        let dest = validate_relative_path(&entry.dest)?;
        artifacts.push(ManifestArtifact {
            id: entry.id.clone(),
            name: entry.name.clone(),
            dest,
            side: entry.side,
            size: entry.size,
            sha256: entry.sha256.clone(),
            upstream_hash: entry.upstream_hash.clone(),
            sources: entry.sources.clone(),
            distribution: entry.distribution,
            optional: entry.optional,
            default_enabled: entry.default_enabled,
        });
    }
    artifacts.sort_by(|a, b| a.id.cmp(&b.id));

    // Collect overrides: base `overrides/` then `variants/<variant>/overrides/`.
    let mut override_bytes = BTreeMap::<String, Vec<u8>>::new();
    collect_override_dir(&opts.project_dir.join("overrides"), &mut override_bytes)?;
    if let Some(vcfg) = variant_cfg {
        for removed in &vcfg.remove_files {
            override_bytes.remove(&validate_relative_path(removed)?);
        }
    }
    collect_override_dir(
        &opts
            .project_dir
            .join("variants")
            .join(&opts.variant)
            .join("overrides"),
        &mut override_bytes,
    )?;

    // Check cross-platform case collisions across artifacts + overrides.
    let all_paths: Vec<&str> = artifacts
        .iter()
        .map(|a| a.dest.as_str())
        .chain(override_bytes.keys().map(String::as_str))
        .collect();
    let collisions = detect_case_collisions(all_paths);
    if !collisions.is_empty() {
        bail!(
            "case-insensitive path collision detected: {} vs {}",
            collisions[0].0,
            collisions[0].1
        );
    }

    let base_url = opts.base_url.trim_end_matches('/');
    let mut override_files = Vec::new();
    let (overrides_bundle, bundle_path) = if override_bytes.is_empty() {
        (None, None)
    } else {
        let zip_bytes = build_deterministic_zip(&override_bytes)?;
        let bundle_sha = sha256_bytes(&zip_bytes);
        let bundle_rel = format!("bundles/{bundle_sha}.zip");
        let bundle_full = opts.output_dir.join(&bundle_rel);
        atomic_write(&bundle_full, &zip_bytes)?;
        for (rel, bytes) in &override_bytes {
            let policy = resolve_file_policy(&project, rel);
            let side = infer_override_side(rel);
            override_files.push(OverrideFileEntry {
                path: rel.clone(),
                sha256: sha256_bytes(bytes),
                size: bytes.len() as u64,
                side,
                policy,
            });
        }
        (
            Some(BundleRef {
                sha256: bundle_sha.clone(),
                size: zip_bytes.len() as u64,
                url: format!("{base_url}/{bundle_rel}"),
            }),
            Some(bundle_full),
        )
    };

    // Collect structured patches: `patches/*.toml` then `variants/<variant>/patches/*.toml`.
    let mut patches = collect_patches(&opts.project_dir.join("patches"))?;
    let variant_patches = collect_patches(
        &opts
            .project_dir
            .join("variants")
            .join(&opts.variant)
            .join("patches"),
    )?;
    merge_patches(&mut patches, variant_patches);

    let manifest = ManifestV1 {
        schema: PACK_MANIFEST_SCHEMA.to_owned(),
        pack_id: project.id.clone(),
        name,
        version: version.clone(),
        variant: opts.variant.clone(),
        minecraft,
        loader,
        java: project.java.clone(),
        memory: project.memory.clone(),
        quick_play,
        requires: vec!["manifest.v1".to_owned(), "patch.v1".to_owned()],
        artifacts,
        overrides_bundle,
        override_files,
        patches,
    };

    let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
    let manifest_sha256 = sha256_bytes(&manifest_bytes);
    let manifest_rel = format!("manifests/{manifest_sha256}.json");
    let manifest_path = opts.output_dir.join(&manifest_rel);
    atomic_write(&manifest_path, &manifest_bytes)?;

    let mut pointer = ChannelPointerV1 {
        schema: CHANNEL_POINTER_SCHEMA.to_owned(),
        channel: opts.variant.clone(),
        seq: opts.seq,
        published_at: Utc::now().to_rfc3339(),
        pack_version: version,
        manifest_sha256: manifest_sha256.clone(),
        manifest_url: format!("{base_url}/{manifest_rel}"),
        min_launcher: opts.min_launcher.clone(),
        requires: manifest.requires.clone(),
        changelog_summary: opts.changelog_summary.clone(),
        signature_ed25519: None,
    };
    if let Some(secret) = &opts.signing_key_hex {
        sign_pointer(&mut pointer, secret)?;
    }

    let pointer_path = opts
        .output_dir
        .join("channels")
        .join(format!("{}.json", opts.variant));
    atomic_write_json(&pointer_path, &pointer)?;

    Ok(BuildOutput {
        manifest_sha256,
        manifest_path,
        bundle_path,
        pointer_path,
        manifest,
        pointer,
    })
}

fn collect_override_dir(dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in WalkDir::new(dir).follow_links(false).sort_by_file_name() {
        let entry = entry?;
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(dir)?
            .to_string_lossy()
            .replace('\\', "/");
        let safe_rel = validate_relative_path(&rel)?;
        let bytes = fs::read(entry.path())
            .with_context(|| format!("failed to read override {}", entry.path().display()))?;
        out.insert(safe_rel, bytes);
    }
    Ok(())
}

fn build_deterministic_zip(files: &BTreeMap<String, Vec<u8>>) -> Result<Vec<u8>> {
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut cursor);
        let fixed_time = ZipDateTime::from_date_and_time(2026, 1, 1, 0, 0, 0)
            .expect("valid fixed zip timestamp");
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .last_modified_time(fixed_time)
            .unix_permissions(0o644);
        for (path, bytes) in files {
            writer.start_file(path, options)?;
            writer.write_all(bytes)?;
        }
        writer.finish()?;
    }
    Ok(cursor.into_inner())
}

fn collect_patches(dir: &Path) -> Result<Vec<PatchFileSpec>> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut files: Vec<PathBuf> = fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("toml"))
        .collect();
    files.sort();
    for path in files {
        let text = fs::read_to_string(&path)?;
        let container: PatchFileContainer = toml::from_str(&text)
            .with_context(|| format!("failed to parse patch file {}", path.display()))?;
        for spec in container.patch {
            validate_relative_path(&spec.file)?;
            out.push(spec);
        }
    }
    Ok(out)
}

fn merge_patches(base: &mut Vec<PatchFileSpec>, overlay: Vec<PatchFileSpec>) {
    for ov in overlay {
        if let Some(existing) = base.iter_mut().find(|p| p.file == ov.file) {
            for rule in ov.set {
                if let Some(slot) = existing.set.iter_mut().find(|r| r.path == rule.path) {
                    *slot = rule;
                } else {
                    existing.set.push(rule);
                }
            }
            for list_rule in ov.lists {
                existing.lists.push(list_rule);
            }
        } else {
            base.push(ov);
        }
    }
}

fn resolve_file_policy(project: &PackProject, rel: &str) -> FilePolicy {
    if let Some(policy) = project.file_policies.get(rel) {
        return *policy;
    }
    for (prefix, policy) in &project.file_policies {
        if let Some(dir) = prefix.strip_suffix("/**")
            && (rel == dir || rel.starts_with(&format!("{dir}/")))
        {
            return *policy;
        }
    }
    if rel.starts_with("kubejs/")
        || rel.starts_with("moonlight-global-datapacks/")
        || rel.starts_with("config/system_milady/")
        || rel == "config/system_milady-startup.toml"
        || rel == "config/system_milady_crowd-startup.toml"
        || rel == "config/milady_replay-common.toml"
        || rel == "config/simplebackups-common.toml"
        || rel == "config/ftbchunks-world.snbt"
        || rel == "config/camerapture.server.json"
        || rel == "config/netspi_extras.json"
        || rel.starts_with("config/netspi_extras/")
        || rel == "config/tipsmod.json"
        || rel == "config/fml.toml"
    {
        FilePolicy::Replace
    } else if rel == "options.txt" || rel.starts_with("config/default_files/") {
        FilePolicy::Seed
    } else {
        FilePolicy::Track
    }
}

fn infer_override_side(rel: &str) -> PackSide {
    if rel == "options.txt"
        || rel.starts_with("shaderpacks/")
        || rel.starts_with("resourcepacks/")
        || rel.starts_with("config/default_files/")
        || rel.starts_with("config/desiredservers/")
    {
        PackSide::Client
    } else {
        PackSide::Both
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ss_types::LoaderSpec;

    fn sample_project() -> PackProject {
        PackProject {
            schema: 1,
            id: "miladycraft".to_owned(),
            name: "Miladycraft".to_owned(),
            version: "1.0.0".to_owned(),
            description: None,
            homepage: None,
            minecraft: "1.21.1".to_owned(),
            loader: LoaderSpec::vanilla(),
            java: None,
            memory: None,
            quick_play: None,
            file_policies: BTreeMap::new(),
            variants: BTreeMap::new(),
        }
    }

    #[test]
    fn resolve_file_policy_replaces_pack_governed_boot_and_tips_configs() {
        let project = sample_project();
        assert_eq!(
            resolve_file_policy(&project, "config/tipsmod.json"),
            FilePolicy::Replace
        );
        assert_eq!(
            resolve_file_policy(&project, "config/fml.toml"),
            FilePolicy::Replace
        );
        assert_eq!(
            resolve_file_policy(&project, "config/netspi_extras.json"),
            FilePolicy::Replace
        );
        assert_eq!(
            resolve_file_policy(&project, "config/netspi_extras/resourcepacks/netspi.zip"),
            FilePolicy::Replace
        );
        assert_eq!(
            resolve_file_policy(&project, "options.txt"),
            FilePolicy::Seed
        );
        assert_eq!(
            resolve_file_policy(&project, "config/some-user-mod.toml"),
            FilePolicy::Track
        );
    }
}
