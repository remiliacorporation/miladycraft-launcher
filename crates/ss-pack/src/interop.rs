use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::fs;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ss_net::{NetClient, curseforge_cdn_urls};
use ss_patch::parse_keybind_baseline_properties;
use ss_store::atomic_write;
use ss_types::pack::PACK_MANIFEST_SCHEMA;
use ss_types::{
    DistributionStatus, FilePolicy, HashAlgorithm, HashSpec, JavaRequirement, LoaderFamily,
    LoaderSpec, LockEntry, ManifestArtifact, ManifestV1, MemoryRecommendation, ModIntent, ModsFile,
    PackProject, PackSide, PatchFileSpec, ProviderMeta, VariantConfig, safe_join, sha256_bytes,
    validate_relative_path,
};
use zip::ZipArchive;

use crate::lock::{load_lock, load_project, save_lock, save_mods};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportReport {
    pub pack_name: String,
    pub minecraft: String,
    pub loader: LoaderSpec,
    pub mods_imported: usize,
    pub overrides_imported: usize,
    pub variants_imported: usize,
    pub patches_generated: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmoothstoneInstanceDescriptor {
    pub schema: u32,
    pub pack_id: String,
    pub name: String,
    pub version: String,
    pub channel: String,
    pub pointer_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_packwiz_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key_hex: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StandalonePackZipOptions<'a> {
    pub manifest: &'a ManifestV1,
    pub channel: &'a str,
    pub pointer_url: &'a str,
    pub legacy_packwiz_url: Option<&'a str>,
    pub public_key_hex: Option<&'a str>,
    pub bootstrap_jar_bytes: &'a [u8],
    pub icon_png_bytes: Option<&'a [u8]>,
    pub release_base_url: Option<&'a str>,
    pub output_zip: &'a Path,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrismInstanceSpec {
    pub name: String,
    pub minecraft: String,
    pub loader: LoaderSpec,
    pub memory_max_mb: Option<u32>,
    pub extra_jvm_args: Vec<String>,
    pub pre_launch_packwiz_url: Option<String>,
    #[serde(default)]
    pub smoothstone_binding: Option<SmoothstoneInstanceDescriptor>,
}

#[derive(Debug, Deserialize)]
struct PwPackFile {
    name: String,
    version: String,
    index: PwIndexRef,
    versions: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct PwIndexRef {
    file: String,
}

#[derive(Debug, Deserialize)]
struct PwIndexFile {
    #[serde(default)]
    files: Vec<PwIndexEntry>,
}

#[derive(Debug, Deserialize)]
struct PwIndexEntry {
    file: String,
    hash: String,
    #[serde(default)]
    metafile: bool,
    #[serde(default)]
    preserve: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct PwVariantFile {
    name: String,
    #[serde(default)]
    version_label: Option<String>,
    #[serde(default)]
    remove: BTreeSet<String>,
    #[serde(default, rename = "override")]
    replace: BTreeSet<String>,
}

/// Imports an existing Packwiz repository (`pack.toml`, `index.toml`, `*.pw.toml`,
/// configs/kubejs overrides, `variants/<name>/`, and `keybind-baseline.properties`)
/// into a clean `smoothstone-pack` authoring tree!
pub fn import_packwiz(packwiz_root: &Path, out_dir: &Path) -> Result<ImportReport> {
    let pack_toml_path = packwiz_root.join("pack.toml");
    let pw_pack: PwPackFile = toml::from_str(
        &fs::read_to_string(&pack_toml_path)
            .with_context(|| format!("failed to read {}", pack_toml_path.display()))?,
    )?;
    let index_path = safe_join(packwiz_root, &pw_pack.index.file)?;
    let pw_index: PwIndexFile = toml::from_str(&fs::read_to_string(&index_path)?)?;

    let minecraft = pw_pack
        .versions
        .get("minecraft")
        .cloned()
        .ok_or_else(|| anyhow!("pack.toml missing versions.minecraft"))?;
    let loader = extract_loader_spec(&pw_pack.versions);
    let java_major = default_java_major_for_mc(&minecraft);

    fs::create_dir_all(out_dir.join("overrides"))?;
    fs::create_dir_all(out_dir.join("patches"))?;

    let mut mods_file = ModsFile::default();
    let mut lock_map = BTreeMap::<String, LockEntry>::new();
    let mut file_policies = BTreeMap::<String, FilePolicy>::new();
    file_policies.insert("kubejs/**".to_owned(), FilePolicy::Replace);
    file_policies.insert("options.txt".to_owned(), FilePolicy::Seed);

    // Map old packwiz index path -> new mod ID so variant removals translate cleanly!
    let mut pw_path_to_mod_id = BTreeMap::<String, String>::new();
    let mut overrides_imported = 0_usize;
    let mut patches = Vec::<PatchFileSpec>::new();

    for entry in &pw_index.files {
        let rel = validate_relative_path(&entry.file)?;
        let src = safe_join(packwiz_root, &rel)?;
        if !src.is_file() {
            continue;
        }
        if entry.metafile {
            let text = fs::read_to_string(&src)?;
            let (id, intent, lock_entry) = parse_pw_metafile(&rel, &text)?;
            pw_path_to_mod_id.insert(rel, id.clone());
            mods_file.mods.insert(id.clone(), intent);
            lock_map.insert(id, lock_entry);
        } else {
            let bytes = fs::read(&src)?;
            // Auto-convert Miladycraft's keybind-baseline.properties into a native ss-patch!
            if rel.ends_with("keybind-baseline.properties")
                && let Ok(text) = std::str::from_utf8(&bytes)
                && let Ok(patch_spec) = parse_keybind_baseline_properties(text)
            {
                patches.push(patch_spec);
            }
            if entry.preserve {
                file_policies.insert(rel.clone(), FilePolicy::Seed);
            }
            let dest = safe_join(&out_dir.join("overrides"), &rel)?;
            atomic_write(&dest, &bytes)?;
            overrides_imported += 1;
        }
    }

    // Import Packwiz variants (`variants/<name>/variant.toml` + overlay files).
    let mut variants = BTreeMap::<String, VariantConfig>::new();
    let variants_dir = packwiz_root.join("variants");
    if variants_dir.is_dir() {
        for v_entry in fs::read_dir(&variants_dir)? {
            let v_entry = v_entry?;
            let v_path = v_entry.path();
            if !v_path.is_dir() {
                continue;
            }
            let variant_toml = v_path.join("variant.toml");
            if !variant_toml.is_file() {
                continue;
            }
            let v_slug = v_entry.file_name().to_string_lossy().into_owned();
            let v_meta: PwVariantFile = toml::from_str(&fs::read_to_string(&variant_toml)?)?;
            let mut remove_mods = BTreeSet::new();
            let mut remove_files = BTreeSet::new();
            for rem in &v_meta.remove {
                let norm = validate_relative_path(rem)?;
                if let Some(mod_id) = pw_path_to_mod_id.get(&norm) {
                    remove_mods.insert(mod_id.clone());
                } else {
                    remove_files.insert(norm);
                }
            }
            // Walk variant overlay directory for extra mods or override files.
            for ov_entry in walkdir::WalkDir::new(&v_path).follow_links(false) {
                let ov_entry = ov_entry?;
                if !ov_entry.file_type().is_file() {
                    continue;
                }
                let rel = ov_entry
                    .path()
                    .strip_prefix(&v_path)?
                    .to_string_lossy()
                    .replace('\\', "/");
                if matches!(
                    rel.as_str(),
                    "variant.toml" | "pack.toml" | "index.toml" | ".packwizignore"
                ) {
                    continue;
                }
                let safe_rel = validate_relative_path(&rel)?;
                if safe_rel.ends_with(".pw.toml") {
                    let text = fs::read_to_string(ov_entry.path())?;
                    let (base_id, mut intent, mut lock_entry) =
                        parse_pw_metafile(&safe_rel, &text)?;
                    if v_meta.replace.contains(&safe_rel) {
                        remove_mods.insert(base_id.clone());
                    }
                    let mod_id = if mods_file.mods.contains_key(&base_id) {
                        format!("{base_id}-{v_slug}")
                    } else {
                        base_id
                    };
                    intent.only = vec![v_slug.clone()];
                    lock_entry.id = mod_id.clone();
                    lock_entry.only = vec![v_slug.clone()];
                    mods_file.mods.insert(mod_id.clone(), intent);
                    lock_map.insert(mod_id, lock_entry);
                } else {
                    let dest = safe_join(
                        &out_dir.join("variants").join(&v_slug).join("overrides"),
                        &safe_rel,
                    )?;
                    atomic_write(&dest, &fs::read(ov_entry.path())?)?;
                }
            }
            variants.insert(
                v_slug,
                VariantConfig {
                    name: Some(v_meta.name),
                    version_suffix: v_meta.version_label,
                    minecraft: None,
                    loader: None,
                    quick_play: None,
                    remove_mods,
                    remove_files,
                },
            );
        }
    }

    let pack_id = slugify(&pw_pack.name);
    let project = PackProject {
        schema: 1,
        id: pack_id,
        name: pw_pack.name.clone(),
        version: pw_pack.version,
        description: Some(format!("Imported from Packwiz pack '{}'", pw_pack.name)),
        homepage: None,
        minecraft: minecraft.clone(),
        loader: loader.clone(),
        java: Some(JavaRequirement {
            major: java_major,
            min_version: None,
        }),
        memory: Some(MemoryRecommendation {
            recommended_mb: 5222,
            min_mb: 2048,
        }),
        quick_play: read_desired_server_addr(packwiz_root),
        file_policies,
        variants: variants.clone(),
    };

    atomic_write(
        &out_dir.join("smoothstone.toml"),
        toml::to_string_pretty(&project)?.as_bytes(),
    )?;
    save_mods(out_dir, &mods_file)?;
    save_lock(out_dir, &lock_map)?;

    // Ensure imported packs disable Minecraft's startup narrator/accessibility onboarding prompt
    // via 3-way merge (`force_rev = 0`, so players who turn narrator on in-game keep their choice).
    ensure_default_options_patch(&mut patches);

    let patches_generated = patches.len();
    if !patches.is_empty() {
        #[derive(Serialize)]
        struct PatchFileOut {
            patch: Vec<PatchFileSpec>,
        }
        let body = toml::to_string_pretty(&PatchFileOut { patch: patches })?;
        atomic_write(
            &out_dir.join("patches").join("keybinds.toml"),
            body.as_bytes(),
        )?;
    }

    Ok(ImportReport {
        pack_name: pw_pack.name,
        minecraft,
        loader,
        mods_imported: lock_map.len(),
        overrides_imported,
        variants_imported: variants.len(),
        patches_generated,
    })
}

/// Exports a `smoothstone-pack` project back to legacy Packwiz format for Prism compatibility.
pub fn export_packwiz(project_dir: &Path, variant: &str, out_dir: &Path) -> Result<usize> {
    let project = load_project(project_dir)?;
    let lock = load_lock(project_dir)?;
    let vcfg = project.variants.get(variant);
    fs::create_dir_all(out_dir)?;

    let mut index_entries = Vec::new();
    for entry in lock.values() {
        if !entry.applies_to_variant(variant) {
            continue;
        }
        if vcfg.is_some_and(|v| v.remove_mods.contains(&entry.id)) {
            continue;
        }
        let dest_path = Path::new(&entry.dest);
        let parent = dest_path.parent().map_or_else(
            || "mods".to_owned(),
            |p| p.to_string_lossy().replace('\\', "/"),
        );
        let filename = dest_path.file_name().map_or_else(
            || format!("{}.jar", entry.id),
            |n| n.to_string_lossy().into_owned(),
        );
        let meta_rel = format!("{parent}/{}.pw.toml", entry.id);

        let mut meta = toml::map::Map::new();
        meta.insert("name".to_owned(), toml::Value::String(entry.name.clone()));
        meta.insert("filename".to_owned(), toml::Value::String(filename));
        meta.insert(
            "side".to_owned(),
            toml::Value::String(entry.side.as_str().to_owned()),
        );
        let mut dl = toml::map::Map::new();
        if let Some(hash) = entry.preferred_hash_for_export() {
            dl.insert(
                "hash-format".to_owned(),
                toml::Value::String(hash.algorithm.as_str().to_owned()),
            );
            dl.insert("hash".to_owned(), toml::Value::String(hash.value));
        }
        if let Some(prov) = &entry.provider
            && let (Some(pid), Some(fid)) = (prov.curseforge_project, prov.curseforge_file)
        {
            dl.insert(
                "mode".to_owned(),
                toml::Value::String("metadata:curseforge".to_owned()),
            );
            let mut cf = toml::map::Map::new();
            cf.insert("project-id".to_owned(), toml::Value::Integer(pid as i64));
            cf.insert("file-id".to_owned(), toml::Value::Integer(fid as i64));
            let mut upd = toml::map::Map::new();
            upd.insert("curseforge".to_owned(), toml::Value::Table(cf));
            meta.insert("update".to_owned(), toml::Value::Table(upd));
        } else if let Some(url) = entry.sources.first() {
            dl.insert("url".to_owned(), toml::Value::String(url.clone()));
            if let Some(prov) = &entry.provider
                && let (Some(mid), Some(vid)) = (&prov.modrinth_project, &prov.modrinth_version)
            {
                let mut mr = toml::map::Map::new();
                mr.insert("mod-id".to_owned(), toml::Value::String(mid.clone()));
                mr.insert("version".to_owned(), toml::Value::String(vid.clone()));
                let mut upd = toml::map::Map::new();
                upd.insert("modrinth".to_owned(), toml::Value::Table(mr));
                meta.insert("update".to_owned(), toml::Value::Table(upd));
            }
        }
        meta.insert("download".to_owned(), toml::Value::Table(dl));

        let body = toml::to_string_pretty(&toml::Value::Table(meta))?;
        let full = safe_join(out_dir, &meta_rel)?;
        atomic_write(&full, body.as_bytes())?;
        index_entries.push((meta_rel, sha256_bytes(body.as_bytes()), true));
    }

    // Copy overrides
    let overrides = project_dir.join("overrides");
    if overrides.is_dir() {
        for e in walkdir::WalkDir::new(&overrides)
            .follow_links(false)
            .sort_by_file_name()
        {
            let e = e?;
            if !e.file_type().is_file() {
                continue;
            }
            let rel = e
                .path()
                .strip_prefix(&overrides)?
                .to_string_lossy()
                .replace('\\', "/");
            if vcfg.is_some_and(|v| v.remove_files.contains(&rel)) {
                continue;
            }
            let bytes = fs::read(e.path())?;
            let dest = safe_join(out_dir, &rel)?;
            atomic_write(&dest, &bytes)?;
            index_entries.push((rel, sha256_bytes(&bytes), false));
        }
    }

    index_entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut index_text = String::from("hash-format = \"sha256\"\n\n");
    for (file, hash, metafile) in &index_entries {
        let _ = writeln!(
            index_text,
            "[[files]]\nfile = \"{file}\"\nhash = \"{hash}\""
        );
        if *metafile {
            index_text.push_str("metafile = true\n");
        }
        index_text.push('\n');
    }
    atomic_write(&out_dir.join("index.toml"), index_text.as_bytes())?;
    let index_hash = sha256_bytes(index_text.as_bytes());

    let loader = vcfg
        .and_then(|v| v.loader.as_ref())
        .unwrap_or(&project.loader);
    let mut versions_toml = format!("minecraft = \"{}\"\n", project.minecraft);
    if loader.family != LoaderFamily::Vanilla
        && let Some(lv) = &loader.version
    {
        let _ = writeln!(versions_toml, "{} = \"{lv}\"", loader.family.as_str());
    }
    let pack_text = format!(
        "name = \"{}\"\nversion = \"{}\"\npack-format = \"packwiz:1.1.0\"\n\n[index]\nfile = \"index.toml\"\nhash-format = \"sha256\"\nhash = \"{index_hash}\"\n\n[versions]\n{versions_toml}",
        project.name, project.version
    );
    atomic_write(&out_dir.join("pack.toml"), pack_text.as_bytes())?;
    Ok(index_entries.len())
}

/// Imports a Modrinth `.mrpack` archive into a `smoothstone-pack` authoring directory.
pub fn import_mrpack(mrpack_path: &Path, out_dir: &Path) -> Result<ImportReport> {
    let file = fs::File::open(mrpack_path)?;
    let mut archive = ZipArchive::new(file)?;
    let mut index_text = String::new();
    archive
        .by_name("modrinth.index.json")
        .context(".mrpack missing modrinth.index.json")?
        .read_to_string(&mut index_text)?;
    let index: Value = serde_json::from_str(&index_text)?;

    let name = index["name"].as_str().unwrap_or("Modrinth Pack").to_owned();
    let version = index["versionId"].as_str().unwrap_or("1.0.0").to_owned();
    let deps = index["dependencies"]
        .as_object()
        .ok_or_else(|| anyhow!("mrpack missing dependencies"))?;
    let minecraft = deps
        .get("minecraft")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("mrpack missing minecraft dependency"))?
        .to_owned();
    let loader = if let Some(v) = deps.get("neoforge").and_then(Value::as_str) {
        LoaderSpec {
            family: LoaderFamily::NeoForge,
            version: Some(v.to_owned()),
            installer_sha256: None,
        }
    } else if let Some(v) = deps.get("fabric-loader").and_then(Value::as_str) {
        LoaderSpec {
            family: LoaderFamily::Fabric,
            version: Some(v.to_owned()),
            installer_sha256: None,
        }
    } else if let Some(v) = deps.get("quilt-loader").and_then(Value::as_str) {
        LoaderSpec {
            family: LoaderFamily::Quilt,
            version: Some(v.to_owned()),
            installer_sha256: None,
        }
    } else if let Some(v) = deps.get("forge").and_then(Value::as_str) {
        LoaderSpec {
            family: LoaderFamily::Forge,
            version: Some(v.to_owned()),
            installer_sha256: None,
        }
    } else {
        LoaderSpec::vanilla()
    };

    let mut mods_file = ModsFile::default();
    let mut lock_map = BTreeMap::new();
    if let Some(files) = index["files"].as_array() {
        for item in files {
            let rel = validate_relative_path(
                item["path"]
                    .as_str()
                    .ok_or_else(|| anyhow!("mrpack file missing path"))?,
            )?;
            let filename = Path::new(&rel)
                .file_name()
                .map_or_else(|| rel.clone(), |n| n.to_string_lossy().into_owned());
            let id = slugify(filename.trim_end_matches(".jar").trim_end_matches(".zip"));
            let urls: Vec<String> = item["downloads"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect();
            let sha1 = item["hashes"]["sha1"]
                .as_str()
                .and_then(|s| HashSpec::sha1(s).ok());
            let sha512 = item["hashes"]["sha512"]
                .as_str()
                .and_then(|s| HashSpec::new(HashAlgorithm::Sha512, s).ok());
            let side = match (
                item["env"]["client"].as_str(),
                item["env"]["server"].as_str(),
            ) {
                (Some("unsupported"), _) => PackSide::Server,
                (_, Some("unsupported")) => PackSide::Client,
                _ => PackSide::Both,
            };
            mods_file.mods.insert(
                id.clone(),
                ModIntent {
                    name: Some(filename.clone()),
                    url: urls.first().cloned(),
                    filename: Some(filename.clone()),
                    dest_dir: Path::new(&rel)
                        .parent()
                        .map(|p| p.to_string_lossy().replace('\\', "/")),
                    side,
                    hash: sha512.clone().or_else(|| sha1.clone()),
                    ..ModIntent::default()
                },
            );
            lock_map.insert(
                id.clone(),
                LockEntry {
                    id,
                    name: filename,
                    dest: rel,
                    side,
                    only: Vec::new(),
                    except: Vec::new(),
                    size: item["fileSize"].as_u64(),
                    sha256: None,
                    upstream_hash: sha512.or(sha1),
                    sources: urls,
                    distribution: DistributionStatus::Open,
                    provider: None,
                    optional: false,
                    default_enabled: true,
                },
            );
        }
    }

    let mut overrides_imported = 0_usize;
    for idx in 0..archive.len() {
        let mut entry = archive.by_index(idx)?;
        if entry.is_dir() {
            continue;
        }
        let raw_name = entry.name().to_owned();
        let stripped = raw_name
            .strip_prefix("overrides/")
            .or_else(|| raw_name.strip_prefix("client-overrides/"))
            .or_else(|| raw_name.strip_prefix("server-overrides/"));
        if let Some(rel) = stripped {
            let safe_rel = validate_relative_path(rel)?;
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes)?;
            let dest = safe_join(&out_dir.join("overrides"), &safe_rel)?;
            atomic_write(&dest, &bytes)?;
            overrides_imported += 1;
        }
    }

    let project = PackProject {
        schema: 1,
        id: slugify(&name),
        name: name.clone(),
        version,
        description: index["summary"].as_str().map(ToOwned::to_owned),
        homepage: None,
        minecraft: minecraft.clone(),
        loader: loader.clone(),
        java: Some(JavaRequirement {
            major: default_java_major_for_mc(&minecraft),
            min_version: None,
        }),
        memory: Some(MemoryRecommendation {
            recommended_mb: 4096,
            min_mb: 2048,
        }),
        quick_play: None,
        file_policies: BTreeMap::new(),
        variants: BTreeMap::new(),
    };
    fs::create_dir_all(out_dir)?;
    atomic_write(
        &out_dir.join("smoothstone.toml"),
        toml::to_string_pretty(&project)?.as_bytes(),
    )?;
    save_mods(out_dir, &mods_file)?;
    save_lock(out_dir, &lock_map)?;

    Ok(ImportReport {
        pack_name: name,
        minecraft,
        loader,
        mods_imported: lock_map.len(),
        overrides_imported,
        variants_imported: 0,
        patches_generated: 0,
    })
}

/// Exports a built `ManifestV1` (and optional overrides bundle) to a Modrinth `.mrpack` zip.
pub fn export_mrpack(
    manifest: &ManifestV1,
    overrides_dir: Option<&Path>,
    out_mrpack: &Path,
) -> Result<()> {
    let mut deps = serde_json::Map::new();
    deps.insert(
        "minecraft".to_owned(),
        Value::String(manifest.minecraft.clone()),
    );
    if let Some(lv) = &manifest.loader.version {
        let key = match manifest.loader.family {
            LoaderFamily::NeoForge => Some("neoforge"),
            LoaderFamily::Fabric => Some("fabric-loader"),
            LoaderFamily::Quilt => Some("quilt-loader"),
            LoaderFamily::Forge => Some("forge"),
            LoaderFamily::Vanilla => None,
        };
        if let Some(k) = key {
            deps.insert(k.to_owned(), Value::String(lv.clone()));
        }
    }
    let files: Vec<Value> = manifest
        .artifacts
        .iter()
        .map(|a| {
            let mut hashes = serde_json::Map::new();
            if let Some(h) = &a.upstream_hash {
                hashes.insert(
                    h.algorithm.as_str().to_owned(),
                    Value::String(h.value.clone()),
                );
            }
            if let Some(s) = &a.sha256 {
                hashes.insert("sha256".to_owned(), Value::String(s.clone()));
            }
            let (client_env, server_env) = match a.side {
                PackSide::Both => ("required", "required"),
                PackSide::Client => ("required", "unsupported"),
                PackSide::Server => ("unsupported", "required"),
            };
            json!({
                "path": a.dest,
                "hashes": hashes,
                "env": { "client": client_env, "server": server_env },
                "downloads": a.sources,
                "fileSize": a.size.unwrap_or(0)
            })
        })
        .collect();
    let index = json!({
        "formatVersion": 1,
        "game": "minecraft",
        "versionId": manifest.version,
        "name": manifest.name,
        "dependencies": deps,
        "files": files
    });

    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut cursor);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        writer.start_file("modrinth.index.json", opts)?;
        std::io::Write::write_all(&mut writer, &serde_json::to_vec_pretty(&index)?)?;
        if let Some(ov) = overrides_dir
            && ov.is_dir()
        {
            for entry in walkdir::WalkDir::new(ov)
                .follow_links(false)
                .sort_by_file_name()
            {
                let entry = entry?;
                if !entry.file_type().is_file() {
                    continue;
                }
                let rel = entry
                    .path()
                    .strip_prefix(ov)?
                    .to_string_lossy()
                    .replace('\\', "/");
                writer.start_file(format!("overrides/{rel}"), opts)?;
                std::io::Write::write_all(&mut writer, &fs::read(entry.path())?)?;
            }
        }
        writer.finish()?;
    }
    atomic_write(out_mrpack, &cursor.into_inner())
}

/// Inspects a MultiMC / Prism / standalone Miladycraft instance `.zip`
/// (`mmc-pack.json`, `instance.cfg`, and optional `.minecraft/smoothstone-instance.json`).
pub fn inspect_prism_zip(zip_path: &Path) -> Result<PrismInstanceSpec> {
    const MAX_METADATA_ENTRY_BYTES: u64 = 1024 * 1024;
    let file = fs::File::open(zip_path)?;
    let mut archive = ZipArchive::new(file)?;
    let mut mmc_pack = None;
    let mut instance_cfg = None;
    let mut ss_desc = None;
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        let name = entry.name().to_owned();
        if name == "mmc-pack.json" || name.ends_with("/mmc-pack.json") {
            let mut s = String::new();
            entry
                .take(MAX_METADATA_ENTRY_BYTES)
                .read_to_string(&mut s)?;
            mmc_pack = Some(s);
        } else if name == "instance.cfg" || name.ends_with("/instance.cfg") {
            let mut s = String::new();
            entry
                .take(MAX_METADATA_ENTRY_BYTES)
                .read_to_string(&mut s)?;
            instance_cfg = Some(s);
        } else if name == "smoothstone-instance.json"
            || name.ends_with("/smoothstone-instance.json")
        {
            let mut s = String::new();
            entry
                .take(MAX_METADATA_ENTRY_BYTES)
                .read_to_string(&mut s)?;
            ss_desc = serde_json::from_str::<SmoothstoneInstanceDescriptor>(&s).ok();
        }
    }
    let mmc_json: Value = serde_json::from_str(
        mmc_pack
            .as_deref()
            .ok_or_else(|| anyhow!("Prism/MultiMC zip missing mmc-pack.json"))?,
    )?;
    let mut minecraft = None;
    let mut loader = LoaderSpec::vanilla();
    if let Some(components) = mmc_json["components"].as_array() {
        for comp in components {
            let uid = comp["uid"].as_str().unwrap_or("");
            let ver = comp["version"].as_str().map(ToOwned::to_owned);
            match uid {
                "net.minecraft" => minecraft = ver,
                "net.neoforged" => {
                    loader = LoaderSpec {
                        family: LoaderFamily::NeoForge,
                        version: ver,
                        installer_sha256: None,
                    };
                }
                "net.fabricmc.fabric-loader" => {
                    loader = LoaderSpec {
                        family: LoaderFamily::Fabric,
                        version: ver,
                        installer_sha256: None,
                    };
                }
                "org.quiltmc.quilt-loader" => {
                    loader = LoaderSpec {
                        family: LoaderFamily::Quilt,
                        version: ver,
                        installer_sha256: None,
                    };
                }
                "net.minecraftforge" => {
                    loader = LoaderSpec {
                        family: LoaderFamily::Forge,
                        version: ver,
                        installer_sha256: None,
                    };
                }
                _ => {}
            }
        }
    }

    let mut name = zip_path.file_stem().map_or_else(
        || "Imported Instance".to_owned(),
        |s| s.to_string_lossy().into_owned(),
    );
    let mut memory_max_mb = None;
    let mut extra_jvm_args = Vec::new();
    let mut pre_launch_packwiz_url = None;
    if let Some(cfg) = instance_cfg {
        for line in cfg.lines() {
            if let Some((k, v)) = line.split_once('=') {
                match k.trim() {
                    "name" if !v.trim().is_empty() => name = v.trim().to_owned(),
                    "MaxMemAlloc" => memory_max_mb = v.trim().parse().ok(),
                    "JvmArgs" if !v.trim().is_empty() => {
                        extra_jvm_args = v.split_whitespace().map(ToOwned::to_owned).collect();
                    }
                    "PreLaunchCommand" => {
                        if let Some(found) = v
                            .split_whitespace()
                            .find(|tok| tok.starts_with("http") && tok.ends_with("pack.toml"))
                        {
                            pre_launch_packwiz_url = Some(found.trim_matches('"').to_owned());
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    Ok(PrismInstanceSpec {
        name,
        minecraft: minecraft.ok_or_else(|| anyhow!("mmc-pack.json missing net.minecraft"))?,
        loader,
        memory_max_mb,
        extra_jvm_args,
        pre_launch_packwiz_url,
        smoothstone_binding: ss_desc,
    })
}

/// Updates an existing MultiMC/Prism `mmc-pack.json` in place when a Smoothstone Pack manifest
/// bumps Minecraft or its mod loader version (fixing the classic Packwiz version-drift bug).
/// Returns `Ok(true)` if `mmc-pack.json` was updated on disk.
pub fn update_mmc_pack_versions(
    mmc_pack_path: &Path,
    minecraft: &str,
    loader: &LoaderSpec,
) -> Result<bool> {
    if !mmc_pack_path.is_file() {
        return Ok(false);
    }
    let bytes = fs::read(mmc_pack_path)
        .with_context(|| format!("failed to read {}", mmc_pack_path.display()))?;
    let trimmed = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    let mut doc: Value = serde_json::from_slice(trimmed)
        .with_context(|| format!("invalid JSON in {}", mmc_pack_path.display()))?;

    let components = doc
        .get_mut("components")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| anyhow!("{} missing components array", mmc_pack_path.display()))?;

    let mut changed = false;

    // 1. Update `net.minecraft` version.
    if let Some(mc_comp) = components
        .iter_mut()
        .find(|c| c.get("uid").and_then(Value::as_str) == Some("net.minecraft"))
    {
        if mc_comp.get("version").and_then(Value::as_str) != Some(minecraft) {
            mc_comp["version"] = json!(minecraft);
            mc_comp["cachedVersion"] = json!(minecraft);
            changed = true;
        }
    } else {
        components.push(json!({
            "cachedName": "Minecraft",
            "cachedVersion": minecraft,
            "important": true,
            "uid": "net.minecraft",
            "version": minecraft
        }));
        changed = true;
    }

    // 2. Update or replace mod-loader component cleanly.
    let loader_uids = [
        "net.neoforged",
        "net.minecraftforge",
        "net.fabricmc.fabric-loader",
        "org.quiltmc.quilt-loader",
    ];
    let target_loader = match (loader.family, loader.version.as_deref()) {
        (LoaderFamily::NeoForge, Some(v)) => Some(("net.neoforged", "NeoForge", v)),
        (LoaderFamily::Forge, Some(v)) => Some(("net.minecraftforge", "Forge", v)),
        (LoaderFamily::Fabric, Some(v)) => Some(("net.fabricmc.fabric-loader", "Fabric Loader", v)),
        (LoaderFamily::Quilt, Some(v)) => Some(("org.quiltmc.quilt-loader", "Quilt Loader", v)),
        _ => None,
    };

    if let Some((want_uid, want_name, want_ver)) = target_loader {
        let before_len = components.len();
        components.retain(|c| {
            let uid = c.get("uid").and_then(Value::as_str).unwrap_or("");
            !loader_uids.contains(&uid) || uid == want_uid
        });
        if components.len() != before_len {
            changed = true;
        }
        if let Some(existing) = components
            .iter_mut()
            .find(|c| c.get("uid").and_then(Value::as_str) == Some(want_uid))
        {
            if existing.get("version").and_then(Value::as_str) != Some(want_ver) {
                existing["version"] = json!(want_ver);
                existing["cachedVersion"] = json!(want_ver);
                existing["cachedRequires"] =
                    json!([{ "equals": minecraft, "uid": "net.minecraft" }]);
                changed = true;
            }
        } else {
            components.push(json!({
                "cachedName": want_name,
                "cachedRequires": [{ "equals": minecraft, "uid": "net.minecraft" }],
                "cachedVersion": want_ver,
                "uid": want_uid,
                "version": want_ver
            }));
            changed = true;
        }
    } else if loader.family == LoaderFamily::Vanilla {
        let before_len = components.len();
        components.retain(|c| {
            let uid = c.get("uid").and_then(Value::as_str).unwrap_or("");
            !loader_uids.contains(&uid)
        });
        if components.len() != before_len {
            changed = true;
        }
    }

    if changed {
        let out = serde_json::to_vec_pretty(&doc)?;
        atomic_write(mmc_pack_path, &out)?;
    }
    Ok(changed)
}

/// Exports a universal, broadly compatible standalone pack archive (`miladycraft-<version>.zip`)
/// powered by `smoothstone-pack` (via `smoothstone-bootstrap.jar`) — zero Packwiz, zero bundled
/// mod JARs, and guaranteed lockstep `mmc-pack.json` updates across Prism, MultiMC, ATLauncher,
/// GDLauncher, and Miladycraft Launcher.
pub fn export_standalone_pack_zip(opts: &StandalonePackZipOptions<'_>) -> Result<()> {
    let m = opts.manifest;
    let rec_mem = m.memory.as_ref().map_or(5222, |mem| mem.recommended_mb);
    let min_mem = m
        .memory
        .as_ref()
        .map_or(1740, |mem| mem.min_mb.min(rec_mem));

    let mut components = vec![json!({
        "cachedName": "Minecraft",
        "cachedVersion": m.minecraft,
        "important": true,
        "uid": "net.minecraft",
        "version": m.minecraft
    })];
    match (m.loader.family, m.loader.version.as_deref()) {
        (LoaderFamily::NeoForge, Some(v)) => components.push(json!({
            "cachedName": "NeoForge",
            "cachedRequires": [{ "equals": m.minecraft, "uid": "net.minecraft" }],
            "cachedVersion": v,
            "uid": "net.neoforged",
            "version": v
        })),
        (LoaderFamily::Forge, Some(v)) => components.push(json!({
            "cachedName": "Forge",
            "cachedRequires": [{ "equals": m.minecraft, "uid": "net.minecraft" }],
            "cachedVersion": v,
            "uid": "net.minecraftforge",
            "version": v
        })),
        (LoaderFamily::Fabric, Some(v)) => components.push(json!({
            "cachedName": "Fabric Loader",
            "cachedRequires": [{ "equals": m.minecraft, "uid": "net.minecraft" }],
            "cachedVersion": v,
            "uid": "net.fabricmc.fabric-loader",
            "version": v
        })),
        (LoaderFamily::Quilt, Some(v)) => components.push(json!({
            "cachedName": "Quilt Loader",
            "cachedRequires": [{ "equals": m.minecraft, "uid": "net.minecraft" }],
            "cachedVersion": v,
            "uid": "org.quiltmc.quilt-loader",
            "version": v
        })),
        _ => {}
    }
    let mmc_pack = json!({
        "components": components,
        "formatVersion": 1
    });

    let validate_token = |label: &str, value: &str| -> Result<()> {
        if value.is_empty()
            || value
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || c == '"' || c == '\'')
        {
            anyhow::bail!("invalid {label} for instance.cfg PreLaunchCommand: {value:?}");
        }
        Ok(())
    };
    if m.name.chars().any(char::is_control) {
        anyhow::bail!("pack name contains control characters");
    }
    validate_token("pointer_url", opts.pointer_url)?;
    validate_token("channel", opts.channel)?;

    let mut prelaunch = format!(
        "\"$INST_JAVA\" -jar smoothstone-bootstrap.jar --pointer {} --channel {} --mmc-pack ../mmc-pack.json",
        opts.pointer_url, opts.channel
    );
    if let Some(fallback) = opts.legacy_packwiz_url.filter(|s| !s.trim().is_empty()) {
        validate_token("legacy_packwiz_url", fallback)?;
        let _ = write!(prelaunch, " --fallback {fallback}");
    }
    if let Some(pk) = opts.public_key_hex.filter(|s| !s.trim().is_empty()) {
        validate_token("public_key_hex", pk)?;
        let _ = write!(prelaunch, " --public-key {pk}");
    }
    if let Some(rel_base) = opts.release_base_url.filter(|s| !s.trim().is_empty()) {
        validate_token("release_base_url", rel_base)?;
        let _ = write!(prelaunch, " --release-base-url {rel_base}");
    }

    // Use Java 17/21/25-universal G1GC flags here so third-party launchers still running Java 21
    // don't fail on Java-25-only flags (Miladycraft Launcher adds Compact Object Headers automatically on Java 25).
    // Intentionally omit `ConfigVersion=1.2` so Prism Launcher uses its literal legacy INI parser
    // (matching MultiMC) and preserves quotes/spacing in `PreLaunchCommand`.
    let jvm_args = "-XX:+UseG1GC -XX:+UnlockExperimentalVMOptions -XX:G1NewSizePercent=20 -XX:G1ReservePercent=20 -XX:MaxGCPauseMillis=50 -XX:G1HeapRegionSize=32M";
    let icon_key = if opts.icon_png_bytes.is_some() {
        m.pack_id.as_str()
    } else {
        "default"
    };
    let instance_cfg = format!(
        "[General]\n\
         InstanceType=OneSix\n\
         iconKey={icon_key}\n\
         name={}\n\
         OverrideMemory=true\n\
         MinMemAlloc={min_mem}\n\
         MaxMemAlloc={rec_mem}\n\
         OverrideJavaArgs=true\n\
         JvmArgs={jvm_args}\n\
         OverrideCommands=true\n\
         PreLaunchCommand={prelaunch}\n",
        m.name
    );

    let descriptor = SmoothstoneInstanceDescriptor {
        schema: 1,
        pack_id: m.pack_id.clone(),
        name: m.name.clone(),
        version: m.version.clone(),
        channel: opts.channel.to_owned(),
        pointer_url: opts.pointer_url.to_owned(),
        legacy_packwiz_url: opts.legacy_packwiz_url.map(ToOwned::to_owned),
        public_key_hex: opts.public_key_hex.map(ToOwned::to_owned),
    };
    let default_options = format!(
        "version:{}\nnarrator:0\nnarratorHotkey:false\nonboardAccessibility:false\n",
        default_data_version_for_mc(&m.minecraft)
    );

    let mut cursor = std::io::Cursor::new(Vec::<u8>::new());
    {
        let mut writer = zip::ZipWriter::new(&mut cursor);
        let zip_opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .last_modified_time(zip::DateTime::from_date_and_time(1980, 1, 1, 0, 0, 0)?);

        writer.start_file("mmc-pack.json", zip_opts)?;
        std::io::Write::write_all(&mut writer, &serde_json::to_vec_pretty(&mmc_pack)?)?;

        writer.start_file("instance.cfg", zip_opts)?;
        std::io::Write::write_all(&mut writer, instance_cfg.as_bytes())?;

        if let Some(png) = opts.icon_png_bytes {
            writer.start_file(format!("{}.png", m.pack_id), zip_opts)?;
            std::io::Write::write_all(&mut writer, png)?;
        }

        writer.start_file(".minecraft/smoothstone-instance.json", zip_opts)?;
        std::io::Write::write_all(&mut writer, &serde_json::to_vec_pretty(&descriptor)?)?;

        writer.start_file(".minecraft/options.txt", zip_opts)?;
        std::io::Write::write_all(&mut writer, default_options.as_bytes())?;

        writer.start_file(".minecraft/smoothstone-bootstrap.jar", zip_opts)?;
        std::io::Write::write_all(&mut writer, opts.bootstrap_jar_bytes)?;

        writer.finish()?;
    }

    atomic_write(opts.output_zip, &cursor.into_inner())
}

/// Bridges an existing remote Packwiz `pack.toml` URL (such as `https://update.miladycraft.net/pack.toml`)
/// directly into an in-memory `ManifestV1` so the launcher works seamlessly on live Packwiz repos today!
pub async fn fetch_legacy_packwiz_as_manifest(
    net: &NetClient,
    pack_toml_url: &str,
) -> Result<(ManifestV1, String)> {
    let base_url = url::Url::parse(pack_toml_url)
        .with_context(|| format!("invalid Packwiz URL '{pack_toml_url}'"))?;
    let pack_text = net.get_text(pack_toml_url).await?;
    let pw_pack: PwPackFile = toml::from_str(&pack_text)?;
    let index_url = base_url.join(&pw_pack.index.file)?;
    let index_text = net.get_text(index_url.as_str()).await?;
    let pack_sha256 = sha256_bytes(format!("{pack_text}\n{index_text}").as_bytes());
    let pw_index: PwIndexFile = toml::from_str(&index_text)?;

    let minecraft = pw_pack
        .versions
        .get("minecraft")
        .cloned()
        .ok_or_else(|| anyhow!("remote pack.toml missing versions.minecraft"))?;
    let loader = extract_loader_spec(&pw_pack.versions);

    let mut meta_entries = Vec::new();
    let mut direct_entries = Vec::new();
    for entry in pw_index.files {
        if entry.metafile {
            meta_entries.push(entry);
        } else {
            direct_entries.push(entry);
        }
    }

    // Fetch all `.pw.toml` metafiles concurrently (bounded to 24 in-flight).
    let fetched_metas = futures_util::stream::iter(meta_entries)
        .map(|entry| {
            let net = net.clone();
            let base = base_url.clone();
            async move {
                let rel = validate_relative_path(&entry.file)?;
                let url = base.join(&rel)?;
                let text = net.get_text(url.as_str()).await?;
                let (_, _, lock_entry) = parse_pw_metafile(&rel, &text)?;
                Ok::<ManifestArtifact, anyhow::Error>(ManifestArtifact {
                    id: lock_entry.id,
                    name: lock_entry.name,
                    dest: lock_entry.dest,
                    side: lock_entry.side,
                    size: lock_entry.size,
                    sha256: lock_entry.sha256,
                    upstream_hash: lock_entry.upstream_hash,
                    sources: lock_entry.sources,
                    distribution: lock_entry.distribution,
                    optional: lock_entry.optional,
                    default_enabled: lock_entry.default_enabled,
                })
            }
        })
        .buffer_unordered(24);
    let mut artifacts: Vec<ManifestArtifact> = Vec::new();
    let mut stream = fetched_metas;
    while let Some(res) = stream.next().await {
        artifacts.push(res?);
    }

    // Represent direct indexed files (configs, kubejs, etc.) as direct HTTP artifacts.
    let mut patches = Vec::new();
    for entry in direct_entries {
        let rel = validate_relative_path(&entry.file)?;
        let url = base_url.join(&rel)?;
        if rel.ends_with("keybind-baseline.properties")
            && let Ok(text) = net.get_text(url.as_str()).await
            && let Ok(spec) = parse_keybind_baseline_properties(&text)
        {
            patches.push(spec);
        }
        // Skip overwriting user options.txt directly when we have a keybind patch or preserve flag.
        if rel == "options.txt" {
            continue;
        }
        let sha256 = HashSpec::sha256(&entry.hash).ok().map(|h| h.value);
        artifacts.push(ManifestArtifact {
            id: format!("file:{rel}"),
            name: rel.clone(),
            dest: rel.clone(),
            side: if rel.starts_with("config/default_files/")
                || rel.starts_with("config/desiredservers/")
            {
                PackSide::Client
            } else {
                PackSide::Both
            },
            size: None,
            sha256,
            upstream_hash: None,
            sources: vec![url.to_string()],
            distribution: DistributionStatus::Direct,
            optional: false,
            default_enabled: true,
        });
    }
    artifacts.sort_by(|a, b| a.id.cmp(&b.id));
    ensure_default_options_patch(&mut patches);

    let manifest = ManifestV1 {
        schema: PACK_MANIFEST_SCHEMA.to_owned(),
        pack_id: slugify(&pw_pack.name),
        name: pw_pack.name,
        version: pw_pack.version,
        variant: "legacy-packwiz".to_owned(),
        minecraft: minecraft.clone(),
        loader,
        java: Some(JavaRequirement {
            major: default_java_major_for_mc(&minecraft),
            min_version: None,
        }),
        memory: Some(MemoryRecommendation {
            recommended_mb: 5222,
            min_mb: 2048,
        }),
        quick_play: None,
        requires: vec!["manifest.v1".to_owned()],
        artifacts,
        overrides_bundle: None,
        override_files: Vec::new(),
        patches,
    };
    Ok((manifest, pack_sha256))
}

fn parse_pw_metafile(index_rel: &str, text: &str) -> Result<(String, ModIntent, LockEntry)> {
    let val: toml::Value = toml::from_str(text)?;
    let name = val
        .get("name")
        .and_then(toml::Value::as_str)
        .unwrap_or(index_rel)
        .to_owned();
    let filename = val
        .get("filename")
        .and_then(toml::Value::as_str)
        .ok_or_else(|| anyhow!("metafile {index_rel} missing filename"))?
        .to_owned();
    let side = match val
        .get("side")
        .and_then(toml::Value::as_str)
        .unwrap_or("both")
    {
        "client" => PackSide::Client,
        "server" => PackSide::Server,
        _ => PackSide::Both,
    };
    let pin = val
        .get("pin")
        .and_then(toml::Value::as_bool)
        .unwrap_or(false);
    let optional = val
        .get("option")
        .and_then(|o| o.get("optional"))
        .and_then(toml::Value::as_bool)
        .unwrap_or(false);
    let default_enabled = val
        .get("option")
        .and_then(|o| o.get("default"))
        .and_then(toml::Value::as_bool)
        .unwrap_or(true);

    let dest_dir = Path::new(index_rel)
        .parent()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "mods".to_owned());
    let dest = validate_relative_path(&format!("{dest_dir}/{filename}"))?;
    let id = Path::new(index_rel)
        .file_name()
        .map_or_else(|| slugify(&name), |n| n.to_string_lossy().into_owned())
        .trim_end_matches(".pw.toml")
        .to_owned();

    let dl = val.get("download").and_then(toml::Value::as_table);
    let upstream_hash = dl.and_then(|t| {
        let algo = HashAlgorithm::parse(t.get("hash-format")?.as_str()?).ok()?;
        let hex = t.get("hash")?.as_str()?;
        HashSpec::new(algo, hex).ok()
    });
    let sha256 = upstream_hash
        .as_ref()
        .filter(|h| h.algorithm == HashAlgorithm::Sha256)
        .map(|h| h.value.clone());

    let mut sources = Vec::new();
    let mut provider = ProviderMeta::default();
    let mut cf = None;
    let mut cf_file = None;
    let mut mr = None;
    let mut mr_version = None;
    let mut direct_url = None;

    if let Some(url) = dl.and_then(|t| t.get("url")).and_then(toml::Value::as_str)
        && !url.is_empty()
    {
        sources.push(url.to_owned());
        direct_url = Some(url.to_owned());
    }
    if let Some(cf_tbl) = val
        .get("update")
        .and_then(|u| u.get("curseforge"))
        .and_then(toml::Value::as_table)
    {
        let pid = cf_tbl
            .get("project-id")
            .and_then(toml::Value::as_integer)
            .and_then(|v| u64::try_from(v).ok());
        let fid = cf_tbl
            .get("file-id")
            .and_then(toml::Value::as_integer)
            .and_then(|v| u64::try_from(v).ok());
        cf = pid;
        cf_file = fid;
        provider.curseforge_project = pid;
        provider.curseforge_file = fid;
        if let Some(file_id) = fid {
            for cdn in curseforge_cdn_urls(file_id, &filename) {
                if !sources.contains(&cdn) {
                    sources.push(cdn);
                }
            }
        }
    }
    if let Some(mr_tbl) = val
        .get("update")
        .and_then(|u| u.get("modrinth"))
        .and_then(toml::Value::as_table)
    {
        mr = mr_tbl
            .get("mod-id")
            .and_then(toml::Value::as_str)
            .map(ToOwned::to_owned);
        mr_version = mr_tbl
            .get("version")
            .and_then(toml::Value::as_str)
            .map(ToOwned::to_owned);
        provider.modrinth_project.clone_from(&mr);
        provider.modrinth_version.clone_from(&mr_version);
    }

    let distribution = if direct_url.is_some() && cf.is_none() && mr.is_none() {
        DistributionStatus::Direct
    } else {
        DistributionStatus::Open
    };

    let intent = ModIntent {
        name: Some(name.clone()),
        cf,
        cf_file,
        mr,
        mr_version,
        url: direct_url,
        filename: Some(filename),
        dest_dir: if dest_dir == "mods" {
            None
        } else {
            Some(dest_dir)
        },
        side,
        pin,
        optional,
        default_enabled,
        hash: upstream_hash.clone(),
        ..ModIntent::default()
    };
    let lock_entry = LockEntry {
        id: id.clone(),
        name,
        dest,
        side,
        only: Vec::new(),
        except: Vec::new(),
        size: None,
        sha256,
        upstream_hash,
        sources,
        distribution,
        provider: Some(provider),
        optional,
        default_enabled,
    };
    Ok((id, intent, lock_entry))
}

fn extract_loader_spec(versions: &BTreeMap<String, String>) -> LoaderSpec {
    for (key, family) in [
        ("neoforge", LoaderFamily::NeoForge),
        ("fabric", LoaderFamily::Fabric),
        ("quilt", LoaderFamily::Quilt),
        ("forge", LoaderFamily::Forge),
    ] {
        if let Some(ver) = versions.get(key) {
            return LoaderSpec {
                family,
                version: Some(ver.clone()),
                installer_sha256: None,
            };
        }
    }
    LoaderSpec::vanilla()
}

pub fn default_java_major_for_mc(mc: &str) -> u32 {
    let parts: Vec<u32> = mc
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<u32>().ok())
        .collect();
    match parts.as_slice() {
        [year, ..] if *year >= 26 => 25,
        [1, minor, patch, ..] if *minor > 20 || (*minor == 20 && *patch >= 5) => 21,
        [1, minor, ..] if *minor >= 18 => 17,
        [1, 17, ..] => 16,
        _ => 8,
    }
}

/// Returns a safe Minecraft `options.txt` DataVersion (`version:<N>`) for `mc`.
///
/// Minecraft's `Options.dataFix()` treats a missing `version:` header as DataVersion `0`
/// (pre-1.13 LWJGL2) and runs `OptionsKeyLwjgl3Fix`, which throws `NumberFormatException`
/// on modern `key.keyboard.*` entries and resets the entire `options.txt` back to vanilla
/// defaults (re-enabling the narrator onboarding prompt).
pub fn default_data_version_for_mc(mc: &str) -> u32 {
    let parts: Vec<u32> = mc
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<u32>().ok())
        .collect();
    match parts.as_slice() {
        [year, ..] if *year >= 26 => 4786,
        [1, 21, 0, ..] | [1, 21] => 3953,
        [1, 21, 1, ..] => 3955,
        [1, 21, 2, ..] => 4080,
        [1, 21, 3, ..] => 4082,
        [1, 21, 4, ..] => 4189,
        [1, 21, 5, ..] => 4325,
        [1, 21, 6..=8, ..] => 4435,
        [1, 21, 9..=10, ..] => 4554,
        [1, 21, patch, ..] if *patch >= 11 => 4671,
        [1, 20, patch, ..] if *patch >= 5 => 3837,
        [1, 20, ..] => 3465,
        [1, 19, ..] => 3105,
        [1, 18, ..] => 2860,
        [1, 17, ..] => 2724,
        [1, 16, ..] => 2566,
        [1, 15, ..] => 2225,
        [1, 14, ..] => 1952,
        [1, 13, ..] => 1519,
        [1, minor, ..] if *minor < 13 => 1343,
        _ => 3955,
    }
}

fn ensure_default_options_patch(patches: &mut Vec<PatchFileSpec>) {
    let default_rules: [(&str, &str, &[&str]); 3] = [
        ("narrator", "0", &[]),
        ("narratorHotkey", "false", &["true"]),
        ("onboardAccessibility", "false", &["true"]),
    ];
    let spec = if let Some(existing) = patches.iter_mut().find(|p| p.file == "options.txt") {
        existing
    } else {
        patches.push(PatchFileSpec {
            file: "options.txt".to_owned(),
            format: ss_types::PatchFormat::McOptions,
            create_if_missing: true,
            set: Vec::new(),
            lists: Vec::new(),
        });
        patches.last_mut().expect("just pushed options.txt patch")
    };
    for (key, val, replaces) in default_rules {
        if !spec
            .set
            .iter()
            .any(|r| r.path.len() == 1 && r.path[0] == key)
        {
            spec.set.push(ss_types::KeyPatchRule {
                path: vec![key.to_owned()],
                value: ss_types::PatchValue::String(val.to_owned()),
                replaces: replaces
                    .iter()
                    .map(|s| ss_types::PatchValue::String((*s).to_owned()))
                    .collect(),
                force_rev: 0,
                mode: ss_types::PatchMode::default(),
                on_remove: ss_types::PatchOnRemove::Keep,
            });
        }
    }
}

fn read_desired_server_addr(packwiz_root: &Path) -> Option<String> {
    let path = packwiz_root.join("config/desiredservers/desiredservers.json");
    let text = fs::read_to_string(path).ok()?;
    let val: Value = serde_json::from_str(&text).ok()?;
    val.as_array()?
        .first()?
        .get("serverIP")?
        .as_str()
        .map(ToOwned::to_owned)
}

fn slugify(raw: &str) -> String {
    raw.to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

trait LockEntryHashExt {
    fn preferred_hash_for_export(&self) -> Option<HashSpec>;
}

impl LockEntryHashExt for LockEntry {
    fn preferred_hash_for_export(&self) -> Option<HashSpec> {
        if let Some(u) = &self.upstream_hash {
            return Some(u.clone());
        }
        self.sha256
            .as_deref()
            .and_then(|s| HashSpec::sha256(s).ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_mmc_pack_versions_upgrades_neoforge_and_minecraft_atomically() {
        let tmp = tempfile::tempdir().unwrap();
        let mmc_path = tmp.path().join("mmc-pack.json");
        let stale = json!({
            "components": [
                {
                    "cachedName": "Minecraft",
                    "cachedVersion": "1.21.1",
                    "important": true,
                    "uid": "net.minecraft",
                    "version": "1.21.1"
                },
                {
                    "cachedName": "NeoForge",
                    "cachedRequires": [{ "equals": "1.21.1", "uid": "net.minecraft" }],
                    "cachedVersion": "21.1.244",
                    "uid": "net.neoforged",
                    "version": "21.1.244"
                }
            ],
            "formatVersion": 1
        });
        fs::write(&mmc_path, serde_json::to_vec_pretty(&stale).unwrap()).unwrap();

        let target_loader = LoaderSpec {
            family: LoaderFamily::NeoForge,
            version: Some("21.1.264".to_owned()),
            installer_sha256: None,
        };
        assert!(update_mmc_pack_versions(&mmc_path, "1.21.1", &target_loader).unwrap());
        // Second call with same versions is a no-op!
        assert!(!update_mmc_pack_versions(&mmc_path, "1.21.1", &target_loader).unwrap());

        let updated: Value = serde_json::from_slice(&fs::read(&mmc_path).unwrap()).unwrap();
        assert_eq!(updated["components"][1]["version"], "21.1.264");
        assert_eq!(updated["components"][1]["cachedVersion"], "21.1.264");

        // Upgrade both Minecraft and NeoForge to 26.1.2 cleanly!
        let nf26 = LoaderSpec {
            family: LoaderFamily::NeoForge,
            version: Some("26.1.2.82".to_owned()),
            installer_sha256: None,
        };
        assert!(update_mmc_pack_versions(&mmc_path, "26.1.2", &nf26).unwrap());
        let v26: Value = serde_json::from_slice(&fs::read(&mmc_path).unwrap()).unwrap();
        assert_eq!(v26["components"][0]["version"], "26.1.2");
        assert_eq!(v26["components"][1]["version"], "26.1.2.82");
        // Loader with missing version must NOT strip existing loader component!
        let nf_no_ver = LoaderSpec {
            family: LoaderFamily::NeoForge,
            version: None,
            installer_sha256: None,
        };
        assert!(!update_mmc_pack_versions(&mmc_path, "26.1.2", &nf_no_ver).unwrap());
        let still_nf: Value = serde_json::from_slice(&fs::read(&mmc_path).unwrap()).unwrap();
        assert_eq!(still_nf["components"][1]["uid"], "net.neoforged");

        // Switching explicitly to Vanilla DOES remove the loader component.
        assert!(update_mmc_pack_versions(&mmc_path, "26.1.2", &LoaderSpec::vanilla()).unwrap());
        let van: Value = serde_json::from_slice(&fs::read(&mmc_path).unwrap()).unwrap();
        assert_eq!(van["components"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn export_and_inspect_standalone_pack_zip_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let out_zip = tmp.path().join("miladycraft-1.6.0.zip");
        let manifest = ManifestV1 {
            schema: PACK_MANIFEST_SCHEMA.to_owned(),
            pack_id: "miladycraft".to_owned(),
            name: "Miladycraft".to_owned(),
            version: "1.6.0".to_owned(),
            variant: "smp".to_owned(),
            minecraft: "1.21.1".to_owned(),
            loader: LoaderSpec {
                family: LoaderFamily::NeoForge,
                version: Some("21.1.264".to_owned()),
                installer_sha256: None,
            },
            java: Some(JavaRequirement {
                major: 25,
                min_version: None,
            }),
            memory: Some(MemoryRecommendation {
                recommended_mb: 5222,
                min_mb: 1740,
            }),
            quick_play: None,
            requires: Vec::new(),
            artifacts: Vec::new(),
            overrides_bundle: None,
            override_files: Vec::new(),
            patches: Vec::new(),
        };

        export_standalone_pack_zip(&StandalonePackZipOptions {
            manifest: &manifest,
            channel: "smp",
            pointer_url: "https://update.miladycraft.net/channels/smp.json",
            legacy_packwiz_url: Some("https://update.miladycraft.net/pack.toml"),
            public_key_hex: Some("aa".repeat(32).as_str()),
            bootstrap_jar_bytes: b"PK\x03\x04fake-jar",
            icon_png_bytes: Some(b"\x89PNGfake"),
            release_base_url: None,
            output_zip: &out_zip,
        })
        .unwrap();

        let spec = inspect_prism_zip(&out_zip).unwrap();
        assert_eq!(spec.name, "Miladycraft");
        assert_eq!(spec.minecraft, "1.21.1");
        assert_eq!(spec.loader.family, LoaderFamily::NeoForge);
        assert_eq!(spec.loader.version.as_deref(), Some("21.1.264"));
        assert_eq!(spec.memory_max_mb, Some(5222));
        // Must NOT emit Java-25-only CompactObjectHeaders into third-party instance.cfg!
        assert!(
            !spec
                .extra_jvm_args
                .iter()
                .any(|a| a.contains("UseCompactObjectHeaders"))
        );
        let binding = spec
            .smoothstone_binding
            .expect("smoothstone-instance.json parsed");
        assert_eq!(binding.pack_id, "miladycraft");
        assert_eq!(binding.channel, "smp");
        assert_eq!(
            binding.pointer_url,
            "https://update.miladycraft.net/channels/smp.json"
        );
        assert_eq!(
            binding.legacy_packwiz_url.as_deref(),
            Some("https://update.miladycraft.net/pack.toml")
        );

        let mut archive = ZipArchive::new(fs::File::open(&out_zip).unwrap()).unwrap();
        let mut cfg_text = String::new();
        archive
            .by_name("instance.cfg")
            .unwrap()
            .read_to_string(&mut cfg_text)
            .unwrap();
        assert!(cfg_text.contains("smoothstone-bootstrap.jar"));
        assert!(cfg_text.contains("--channel smp"));
        assert!(
            !cfg_text.contains("ConfigVersion=1.2"),
            "ConfigVersion=1.2 makes Prism's Qt INI parser mangle PreLaunchCommand quotes"
        );
        assert!(!cfg_text.contains("packwiz-installer-bootstrap.jar"));

        let mut opts_text = String::new();
        archive
            .by_name(".minecraft/options.txt")
            .unwrap()
            .read_to_string(&mut opts_text)
            .unwrap();
        assert!(opts_text.starts_with("version:3955\n"));
        assert!(opts_text.contains("narrator:0"));
        assert!(opts_text.contains("onboardAccessibility:false"));
        assert_eq!(default_data_version_for_mc("1.21.1"), 3955);
        assert_eq!(default_data_version_for_mc("1.21.4"), 4189);
        assert_eq!(default_data_version_for_mc("26.1.2"), 4786);
    }
}
