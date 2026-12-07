use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use futures_util::StreamExt;
use roxmltree::Document;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ss_meta::{LibraryEntry, MergedProfile, VersionManifestV2, VersionProfile, merge_profiles};
use ss_net::NetClient;
use ss_store::{FileLock, atomic_write, atomic_write_json};
use ss_types::{
    HashAlgorithm, HashSpec, LoaderFamily, LoaderSpec, MavenCoord, TargetPlatform, hash_file,
    safe_join, sha256_bytes,
};
use zip::ZipArchive;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoaderProgress {
    pub stage: String,
    pub completed: usize,
    pub total: usize,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct RuntimeLayout {
    pub libraries_dir: PathBuf,
    pub assets_dir: PathBuf,
    pub versions_dir: PathBuf,
    pub cache_dir: PathBuf,
}

impl RuntimeLayout {
    pub fn from_data_root(root: &Path) -> Self {
        Self {
            libraries_dir: root.join("libraries"),
            assets_dir: root.join("assets"),
            versions_dir: root.join("versions"),
            cache_dir: root.join("cache"),
        }
    }

    /// Targets an external `.minecraft` directory (e.g. Official Minecraft Launcher)
    /// while keeping installer caches and lockfiles inside our own launcher data directory.
    pub fn for_external_minecraft_dir(minecraft_dir: &Path, cache_dir: PathBuf) -> Self {
        Self {
            libraries_dir: minecraft_dir.join("libraries"),
            assets_dir: minecraft_dir.join("assets"),
            versions_dir: minecraft_dir.join("versions"),
            cache_dir,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PreparedRuntime {
    pub profile: MergedProfile,
    pub client_jar: PathBuf,
    pub log4j_config: Option<PathBuf>,
    pub world_data_version: Option<u32>,
}

/// Fetches Mojang's authoritative `version_manifest_v2.json`.
pub async fn fetch_mojang_manifest(net: &NetClient) -> Result<VersionManifestV2> {
    net.get_json(&net.endpoints.mojang_version_manifest).await
}

/// Lists available NeoForge versions for a given Minecraft version (e.g. `1.21.1` or `26.1.2`).
pub async fn list_neoforge_versions(net: &NetClient, mc_version: &str) -> Result<Vec<String>> {
    let url = format!(
        "{}/net/neoforged/neoforge/maven-metadata.xml",
        net.endpoints.neoforge_maven.trim_end_matches('/')
    );
    let xml = net.get_text(&url).await?;
    parse_neoforge_versions_xml(&xml, mc_version)
}

pub fn parse_neoforge_versions_xml(xml: &str, mc_version: &str) -> Result<Vec<String>> {
    let doc = Document::parse(xml).context("invalid NeoForge maven-metadata.xml")?;
    let parts: Vec<&str> = mc_version.split('.').collect();
    let prefix = match parts.as_slice() {
        ["1", minor, patch] => format!("{minor}.{patch}."),
        ["1", minor] => format!("{minor}.0."),
        [year, minor, patch] => format!("{year}.{minor}.{patch}."),
        [year, minor] => format!("{year}.{minor}.0."),
        _ => bail!("unsupported Minecraft version '{mc_version}' for NeoForge lookup"),
    };
    let mut out: Vec<String> = doc
        .descendants()
        .filter(|n| n.has_tag_name("version"))
        .filter_map(|n| n.text())
        .filter(|v| v.starts_with(&prefix))
        .map(ToOwned::to_owned)
        .collect();
    out.reverse();
    Ok(out)
}

/// Lists available Fabric loader versions for a given Minecraft version.
pub async fn list_fabric_versions(net: &NetClient, mc_version: &str) -> Result<Vec<String>> {
    let url = format!(
        "{}/v2/versions/loader/{mc_version}",
        net.endpoints.fabric_meta.trim_end_matches('/')
    );
    let rows: Vec<Value> = net.get_json(&url).await?;
    Ok(rows
        .into_iter()
        .filter_map(|r| r["loader"]["version"].as_str().map(ToOwned::to_owned))
        .collect())
}

/// Resolves and installs Minecraft vanilla + optional loader (NeoForge / Fabric / Quilt / Forge)
/// completely data-driven from official upstream manifests.
///
/// NOTE: `java_executable` is only invoked when executing NeoForge/Forge `install_profile.json`
/// client processors (on first install or version upgrade).
pub async fn prepare_runtime<F>(
    net: &NetClient,
    layout: &RuntimeLayout,
    minecraft_version: &str,
    loader: &LoaderSpec,
    java_executable: Option<&Path>,
    platform: TargetPlatform,
    concurrency: usize,
    on_progress: F,
) -> Result<PreparedRuntime>
where
    F: Fn(LoaderProgress) + Send + Sync + 'static,
{
    fs::create_dir_all(&layout.libraries_dir)?;
    fs::create_dir_all(&layout.assets_dir)?;
    fs::create_dir_all(&layout.versions_dir)?;
    let progress: Arc<dyn Fn(LoaderProgress) + Send + Sync> = Arc::new(on_progress);

    // 1. Fetch & cache vanilla Mojang version profile.
    progress(LoaderProgress {
        stage: format!("Resolving Minecraft {minecraft_version}"),
        completed: 0,
        total: 1,
        detail: "Fetching Mojang version profile".to_owned(),
    });
    let vanilla_profile = ensure_vanilla_profile(net, layout, minecraft_version).await?;

    // 2. Download vanilla client JAR (verified by SHA-1).
    let vanilla_jar_path = layout
        .versions_dir
        .join(minecraft_version)
        .join(format!("{minecraft_version}.jar"));
    if let Some(client_dl) = vanilla_profile
        .downloads
        .as_ref()
        .and_then(|d| d.client.as_ref())
    {
        let expected = client_dl
            .sha1
            .as_deref()
            .and_then(|s| HashSpec::sha1(s).ok());
        net.download_to_path(
            std::slice::from_ref(&client_dl.url),
            &vanilla_jar_path,
            expected.as_ref(),
            |_| {},
        )
        .await
        .with_context(|| format!("failed to download Minecraft {minecraft_version} client JAR"))?;
    }

    // 3. Resolve & install loader child profile if non-vanilla.
    let child_profile = match loader.family {
        LoaderFamily::Vanilla => None,
        LoaderFamily::NeoForge => {
            let ver = loader
                .version
                .as_deref()
                .ok_or_else(|| anyhow!("NeoForge loader requires an explicit version"))?;
            let java = java_executable.ok_or_else(|| {
                anyhow!(
                    "Java runtime must be provisioned before running NeoForge client processors"
                )
            })?;
            Some(
                ensure_neoforge_client(
                    net,
                    layout,
                    minecraft_version,
                    ver,
                    loader.installer_sha256.as_deref(),
                    &vanilla_jar_path,
                    java,
                    platform,
                    concurrency,
                    Arc::clone(&progress),
                )
                .await?,
            )
        }
        LoaderFamily::Forge => {
            let ver = loader
                .version
                .as_deref()
                .ok_or_else(|| anyhow!("Forge loader requires an explicit version"))?;
            let java = java_executable.ok_or_else(|| {
                anyhow!("Java runtime must be provisioned before running Forge client processors")
            })?;
            Some(
                ensure_forge_client(
                    net,
                    layout,
                    minecraft_version,
                    ver,
                    loader.installer_sha256.as_deref(),
                    &vanilla_jar_path,
                    java,
                    platform,
                    concurrency,
                    Arc::clone(&progress),
                )
                .await?,
            )
        }
        LoaderFamily::Fabric => {
            let ver = loader
                .version
                .as_deref()
                .ok_or_else(|| anyhow!("Fabric loader requires an explicit version"))?;
            Some(ensure_fabric_profile(net, layout, minecraft_version, ver).await?)
        }
        LoaderFamily::Quilt => {
            let ver = loader
                .version
                .as_deref()
                .ok_or_else(|| anyhow!("Quilt loader requires an explicit version"))?;
            Some(ensure_quilt_profile(net, layout, minecraft_version, ver).await?)
        }
    };

    // 4. Merge parent + child profiles data-driven.
    let merged = merge_profiles(
        &vanilla_profile,
        child_profile.as_ref(),
        platform,
        &net.endpoints.maven_central,
    )?;

    // Mirror official launcher: versions/<merged.id>/<merged.id>.jar points to vanilla jar
    // so NeoForge 21.1's `-DignoreList=client-extra,${version_name}.jar` matches cleanly.
    let final_client_jar = if merged.id == minecraft_version {
        vanilla_jar_path.clone()
    } else {
        let child_jar = layout
            .versions_dir
            .join(&merged.id)
            .join(format!("{}.jar", merged.id));
        if !child_jar.is_file() {
            if let Some(parent) = child_jar.parent() {
                fs::create_dir_all(parent)?;
            }
            if fs::hard_link(&vanilla_jar_path, &child_jar).is_err() {
                fs::copy(&vanilla_jar_path, &child_jar)?;
            }
        }
        child_jar
    };

    // 5. Download all merged libraries concurrently.
    download_merged_libraries(
        net,
        &layout.libraries_dir,
        &merged,
        concurrency,
        Arc::clone(&progress),
    )
    .await?;

    // 6. Download asset index & asset objects concurrently.
    if let Some(asset_idx) = &merged.asset_index {
        download_assets(
            net,
            &layout.assets_dir,
            asset_idx,
            concurrency,
            Arc::clone(&progress),
        )
        .await?;
    }

    // 7. Download log4j client config if declared.
    let log4j_config =
        if let Some(log_client) = merged.logging.as_ref().and_then(|l| l.client.as_ref()) {
            let log_dest = layout
                .assets_dir
                .join("log_configs")
                .join(&log_client.file.id);
            let expected = HashSpec::sha1(&log_client.file.sha1).ok();
            net.download_to_path(
                std::slice::from_ref(&log_client.file.url),
                &log_dest,
                expected.as_ref(),
                |_| {},
            )
            .await?;
            Some(log_dest)
        } else {
            None
        };

    let world_data_version = read_world_data_version_from_client_jar(&vanilla_jar_path);

    Ok(PreparedRuntime {
        profile: merged,
        client_jar: final_client_jar,
        log4j_config,
        world_data_version,
    })
}

/// Quickly resolves the required Java major version from Mojang's version JSON
/// BEFORE downloading libraries or running processors!
pub async fn resolve_required_java_major(
    net: &NetClient,
    layout: &RuntimeLayout,
    minecraft_version: &str,
) -> Result<u32> {
    let profile = ensure_vanilla_profile(net, layout, minecraft_version).await?;
    Ok(profile
        .java_version
        .map_or_else(|| infer_java_major(minecraft_version), |j| j.major_version))
}

fn infer_java_major(mc: &str) -> u32 {
    let parts: Vec<u32> = mc
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse().ok())
        .collect();
    match parts.as_slice() {
        [year, ..] if *year >= 26 => 25,
        [1, minor, patch, ..] if *minor > 20 || (*minor == 20 && *patch >= 5) => 21,
        [1, minor, ..] if *minor >= 18 => 17,
        _ => 8,
    }
}

pub async fn ensure_vanilla_profile(
    net: &NetClient,
    layout: &RuntimeLayout,
    minecraft_version: &str,
) -> Result<VersionProfile> {
    let profile_path = layout
        .versions_dir
        .join(minecraft_version)
        .join(format!("{minecraft_version}.json"));
    if profile_path.is_file() {
        let bytes = fs::read(&profile_path)?;
        return Ok(serde_json::from_slice(&bytes)?);
    }

    let manifest = fetch_mojang_manifest(net).await?;
    let entry = manifest
        .versions
        .iter()
        .find(|v| v.id == minecraft_version)
        .ok_or_else(|| {
            anyhow!("Minecraft version '{minecraft_version}' not found in Mojang manifest")
        })?;
    let expected = entry.sha1.as_deref().and_then(|s| HashSpec::sha1(s).ok());
    net.download_to_path(
        std::slice::from_ref(&entry.url),
        &profile_path,
        expected.as_ref(),
        |_| {},
    )
    .await?;
    let bytes = fs::read(&profile_path)?;
    Ok(serde_json::from_slice(&bytes)?)
}

async fn ensure_fabric_profile(
    net: &NetClient,
    layout: &RuntimeLayout,
    mc_version: &str,
    loader_version: &str,
) -> Result<VersionProfile> {
    let id = format!("fabric-loader-{loader_version}-{mc_version}");
    let path = layout.versions_dir.join(&id).join(format!("{id}.json"));
    if path.is_file() {
        return Ok(serde_json::from_slice(&fs::read(&path)?)?);
    }
    let url = format!(
        "{}/v2/versions/loader/{mc_version}/{loader_version}/profile/json",
        net.endpoints.fabric_meta.trim_end_matches('/')
    );
    let bytes = net.get_bytes(&url).await?;
    atomic_write(&path, &bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}

async fn ensure_quilt_profile(
    net: &NetClient,
    layout: &RuntimeLayout,
    mc_version: &str,
    loader_version: &str,
) -> Result<VersionProfile> {
    let id = format!("quilt-loader-{loader_version}-{mc_version}");
    let path = layout.versions_dir.join(&id).join(format!("{id}.json"));
    if path.is_file() {
        return Ok(serde_json::from_slice(&fs::read(&path)?)?);
    }
    let url = format!(
        "{}/v3/versions/loader/{mc_version}/{loader_version}/profile/json",
        net.endpoints.quilt_meta.trim_end_matches('/')
    );
    let bytes = net.get_bytes(&url).await?;
    atomic_write(&path, &bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}

#[derive(Debug, Clone, Deserialize)]
struct InstallProfile {
    pub minecraft: String,
    #[serde(default)]
    pub json: Option<String>,
    #[serde(default)]
    pub data: BTreeMap<String, SideValue>,
    #[serde(default)]
    pub processors: Vec<ProcessorSpec>,
    #[serde(default)]
    pub libraries: Vec<LibraryEntry>,
}

#[derive(Debug, Clone, Deserialize)]
struct SideValue {
    pub client: String,
}

#[derive(Debug, Clone, Deserialize)]
struct ProcessorSpec {
    #[serde(default)]
    pub sides: Vec<String>,
    pub jar: String,
    #[serde(default)]
    pub classpath: Vec<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub outputs: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProcessorInstallReceipt {
    schema: u32,
    profile_id: String,
    installer_sha256: String,
    installed_at: String,
    produced_files: BTreeMap<String, String>,
}

#[allow(clippy::too_many_arguments)]
async fn ensure_neoforge_client(
    net: &NetClient,
    layout: &RuntimeLayout,
    mc_version: &str,
    neoforge_version: &str,
    pinned_installer_sha256: Option<&str>,
    vanilla_jar: &Path,
    java_exe: &Path,
    platform: TargetPlatform,
    concurrency: usize,
    progress: Arc<dyn Fn(LoaderProgress) + Send + Sync>,
) -> Result<VersionProfile> {
    let installer_url = format!(
        "{}/net/neoforged/neoforge/{neoforge_version}/neoforge-{neoforge_version}-installer.jar",
        net.endpoints.neoforge_maven.trim_end_matches('/')
    );
    let expected_sha256 = match pinned_installer_sha256 {
        Some(sha) => Some(HashSpec::sha256(sha)?),
        None => {
            // Fetch official `.sha256` sidecar published on maven.neoforged.net.
            net.get_text(&format!("{installer_url}.sha256"))
                .await
                .ok()
                .and_then(|s| HashSpec::sha256(s.trim()).ok())
        }
    };
    install_profile_loader_client(
        net,
        layout,
        &format!("neoforge-{neoforge_version}"),
        mc_version,
        &installer_url,
        expected_sha256.as_ref(),
        &net.endpoints.neoforge_maven,
        vanilla_jar,
        java_exe,
        platform,
        concurrency,
        progress,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn ensure_forge_client(
    net: &NetClient,
    layout: &RuntimeLayout,
    mc_version: &str,
    forge_version: &str,
    pinned_installer_sha256: Option<&str>,
    vanilla_jar: &Path,
    java_exe: &Path,
    platform: TargetPlatform,
    concurrency: usize,
    progress: Arc<dyn Fn(LoaderProgress) + Send + Sync>,
) -> Result<VersionProfile> {
    let full_ver = if forge_version.starts_with(mc_version) {
        forge_version.to_owned()
    } else {
        format!("{mc_version}-{forge_version}")
    };
    let installer_url = format!(
        "{}/net/minecraftforge/forge/{full_ver}/forge-{full_ver}-installer.jar",
        net.endpoints.forge_maven.trim_end_matches('/')
    );
    let expected_sha256 = pinned_installer_sha256.map(HashSpec::sha256).transpose()?;
    install_profile_loader_client(
        net,
        layout,
        &format!("forge-{full_ver}"),
        mc_version,
        &installer_url,
        expected_sha256.as_ref(),
        &net.endpoints.forge_maven,
        vanilla_jar,
        java_exe,
        platform,
        concurrency,
        progress,
    )
    .await
}

/// Generic `install_profile.json` + `version.json` client installer handling BOTH
/// NeoForge 21.1.x, NeoForge 26.1.2.x+, and Forge 1.13+ with ZERO per-version hardcoding!
#[allow(clippy::too_many_arguments)]
async fn install_profile_loader_client(
    net: &NetClient,
    layout: &RuntimeLayout,
    lock_key: &str,
    expected_mc: &str,
    installer_url: &str,
    expected_installer_sha256: Option<&HashSpec>,
    default_maven_repo: &str,
    vanilla_jar: &Path,
    java_exe: &Path,
    platform: TargetPlatform,
    concurrency: usize,
    progress: Arc<dyn Fn(LoaderProgress) + Send + Sync>,
) -> Result<VersionProfile> {
    let locks_dir = layout.cache_dir.join("locks");
    fs::create_dir_all(&locks_dir)?;
    let _lock = FileLock::acquire(&locks_dir.join(format!("install-{lock_key}.lock")))?;
    let profile_dir = layout.versions_dir.join(lock_key);
    let version_json_path = profile_dir.join(format!("{lock_key}.json"));
    let receipt_path = profile_dir.join("install-receipt.json");

    // Fast path: if receipt exists and all produced files still verify, skip installer & processors!
    if version_json_path.is_file()
        && receipt_path.is_file()
        && let Ok(receipt) =
            serde_json::from_slice::<ProcessorInstallReceipt>(&fs::read(&receipt_path)?)
        && expected_installer_sha256
            .is_none_or(|exp| exp.value.eq_ignore_ascii_case(&receipt.installer_sha256))
        && receipt.produced_files.iter().all(|(rel, sha)| {
            let full = layout.libraries_dir.join(rel);
            full.is_file()
                && hash_file(HashAlgorithm::Sha256, &full)
                    .is_ok_and(|obs| obs.eq_ignore_ascii_case(sha))
        })
    {
        let version_bytes = fs::read(&version_json_path)?;
        let version_profile: VersionProfile = serde_json::from_slice(&version_bytes)?;
        if version_profile.id != lock_key {
            let canonical_path = layout
                .versions_dir
                .join(&version_profile.id)
                .join(format!("{}.json", version_profile.id));
            if !canonical_path.is_file() {
                atomic_write(&canonical_path, &version_bytes)?;
            }
        }
        return Ok(version_profile);
    }

    progress(LoaderProgress {
        stage: format!("Downloading {lock_key} installer"),
        completed: 0,
        total: 1,
        detail: installer_url.to_owned(),
    });
    let installer_cache_dir = layout.cache_dir.join("installers");
    fs::create_dir_all(&installer_cache_dir)?;
    let installer_jar = installer_cache_dir.join(format!("{lock_key}-installer.jar"));
    let dl = net
        .download_to_path(
            &[installer_url.to_owned()],
            &installer_jar,
            expected_installer_sha256,
            |_| {},
        )
        .await
        .with_context(|| format!("failed to download installer {installer_url}"))?;

    // Extract install_profile.json and version.json from the installer JAR.
    let (install_profile, version_json_bytes) = read_installer_manifests(&installer_jar)?;
    if install_profile.minecraft != expected_mc {
        bail!(
            "loader installer targets Minecraft {}, expected {expected_mc}",
            install_profile.minecraft
        );
    }
    let version_profile: VersionProfile = serde_json::from_slice(&version_json_bytes)?;

    // Download ALL libraries listed in BOTH install_profile.json AND version.json!
    let mut all_install_libs = install_profile.libraries.clone();
    all_install_libs.extend(version_profile.libraries.clone());
    download_installer_libraries(
        net,
        &layout.libraries_dir,
        &installer_jar,
        &all_install_libs,
        default_maven_repo,
        concurrency,
        Arc::clone(&progress),
    )
    .await?;

    // Resolve `data` variables for `"client"` side.
    let temp_extract = tempfile::tempdir().context("failed to create installer data temp dir")?;
    let mut data_vars = BTreeMap::<String, String>::new();
    let mut tracked_maven_outputs = Vec::<String>::new();

    for (key, side_val) in &install_profile.data {
        let raw = &side_val.client;
        let resolved = resolve_data_entry(
            raw,
            &layout.libraries_dir,
            &installer_jar,
            temp_extract.path(),
            &mut tracked_maven_outputs,
        )?;
        data_vars.insert(key.clone(), resolved);
    }

    // Built-in installer variables.
    let root_dir = layout
        .libraries_dir
        .parent()
        .unwrap_or(&layout.libraries_dir);
    data_vars.insert("SIDE".to_owned(), "client".to_owned());
    data_vars.insert("MINECRAFT_JAR".to_owned(), clean_path_str(vanilla_jar));
    data_vars.insert("MINECRAFT_VERSION".to_owned(), expected_mc.to_owned());
    data_vars.insert("ROOT".to_owned(), clean_path_str(root_dir));
    data_vars.insert("INSTALLER".to_owned(), clean_path_str(&installer_jar));
    data_vars.insert(
        "LIBRARY_DIR".to_owned(),
        clean_path_str(&layout.libraries_dir),
    );

    // Filter client processors and execute them sequentially using the managed Java runtime.
    let client_processors: Vec<&ProcessorSpec> = install_profile
        .processors
        .iter()
        .filter(|p| p.sides.is_empty() || p.sides.iter().any(|s| s == "client"))
        .collect();

    let total_procs = client_processors.len();
    for (idx, proc_spec) in client_processors.iter().enumerate() {
        // Check declared outputs (Forge / some NeoForge steps): skip if all exist with matching SHA-1!
        if !proc_spec.outputs.is_empty()
            && outputs_already_valid(&proc_spec.outputs, &data_vars, &layout.libraries_dir)?
        {
            continue;
        }

        progress(LoaderProgress {
            stage: format!("Installing {lock_key} ({}/{total_procs})", idx + 1),
            completed: idx,
            total: total_procs,
            detail: proc_spec.jar.clone(),
        });

        let jar_coord = MavenCoord::parse(&proc_spec.jar)?;
        let jar_path = layout.libraries_dir.join(jar_coord.relative_path());
        if !jar_path.is_file() {
            bail!(
                "processor JAR missing in libraries: {} ({})",
                proc_spec.jar,
                jar_path.display()
            );
        }
        let main_class = read_jar_main_class(&jar_path)?;

        let mut cp_parts = vec![clean_path_str(&jar_path)];
        for cp_coord_raw in &proc_spec.classpath {
            let c = MavenCoord::parse(cp_coord_raw)?;
            let p = clean_path_str(&layout.libraries_dir.join(c.relative_path()));
            if !cp_parts.contains(&p) {
                cp_parts.push(p);
            }
        }
        let cp = cp_parts.join(platform.classpath_separator());

        let mut resolved_args = Vec::with_capacity(proc_spec.args.len());
        for raw_arg in &proc_spec.args {
            resolved_args.push(substitute_processor_token(
                raw_arg,
                &data_vars,
                &layout.libraries_dir,
            )?);
        }

        let java = java_exe.to_path_buf();
        let mc = main_class.clone();
        let args_clone = resolved_args.clone();
        let output = tokio::task::spawn_blocking(move || {
            let mut cmd = Command::new(&java);
            cmd.arg("-cp")
                .arg(&cp)
                .arg(&mc)
                .args(&args_clone)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000);
            }
            cmd.output()
                .with_context(|| format!("failed to spawn processor {mc}"))
        })
        .await??;

        if !output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "loader processor '{}' ({main_class}) failed with {}: stderr={} stdout={}",
                proc_spec.jar,
                output.status,
                stderr.chars().take(1200).collect::<String>(),
                stdout.chars().take(1200).collect::<String>()
            );
        }

        if !proc_spec.outputs.is_empty()
            && !outputs_already_valid(&proc_spec.outputs, &data_vars, &layout.libraries_dir)?
        {
            bail!(
                "loader processor '{}' completed but declared output SHA-1 validation failed",
                proc_spec.jar
            );
        }
    }

    // Write version JSON + our own cryptographic install receipt recording produced outputs!
    let mut produced_files = BTreeMap::new();
    for rel in tracked_maven_outputs {
        let full = layout.libraries_dir.join(&rel);
        if full.is_file() {
            produced_files.insert(rel, hash_file(HashAlgorithm::Sha256, &full)?);
        }
    }
    atomic_write(&version_json_path, &version_json_bytes)?;
    if version_profile.id != lock_key {
        let canonical_path = layout
            .versions_dir
            .join(&version_profile.id)
            .join(format!("{}.json", version_profile.id));
        atomic_write(&canonical_path, &version_json_bytes)?;
    }
    let receipt = ProcessorInstallReceipt {
        schema: 1,
        profile_id: version_profile.id.clone(),
        installer_sha256: dl.sha256,
        installed_at: Utc::now().to_rfc3339(),
        produced_files,
    };
    atomic_write_json(&receipt_path, &receipt)?;

    Ok(version_profile)
}

fn read_installer_manifests(installer_jar: &Path) -> Result<(InstallProfile, Vec<u8>)> {
    let file = File::open(installer_jar)?;
    let mut archive = ZipArchive::new(file)?;
    let mut profile_bytes = Vec::new();
    archive
        .by_name("install_profile.json")
        .context("installer JAR missing install_profile.json")?
        .read_to_end(&mut profile_bytes)?;
    let install_profile: InstallProfile = serde_json::from_slice(&profile_bytes)?;
    let version_entry_name = install_profile
        .json
        .as_deref()
        .unwrap_or("/version.json")
        .trim_start_matches('/');
    let mut version_bytes = Vec::new();
    archive
        .by_name(version_entry_name)
        .with_context(|| format!("installer JAR missing {version_entry_name}"))?
        .read_to_end(&mut version_bytes)?;
    Ok((install_profile, version_bytes))
}

fn resolve_data_entry(
    raw: &str,
    libraries_dir: &Path,
    installer_jar: &Path,
    extract_dir: &Path,
    tracked_outputs: &mut Vec<String>,
) -> Result<String> {
    if raw.starts_with('[') && raw.ends_with(']') {
        let coord = MavenCoord::parse(raw)?;
        let rel = coord.relative_path();
        tracked_outputs.push(rel.clone());
        let full = libraries_dir.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent)?;
        }
        return Ok(clean_path_str(&full));
    }
    if raw.starts_with('\'') && raw.ends_with('\'') && raw.len() >= 2 {
        return Ok(raw[1..raw.len() - 1].to_owned());
    }
    if let Some(zip_path) = raw.strip_prefix('/') {
        let file = File::open(installer_jar)?;
        let mut archive = ZipArchive::new(file)?;
        let mut entry = archive
            .by_name(zip_path)
            .with_context(|| format!("installer JAR missing embedded data '{zip_path}'"))?;
        let dest = safe_join(extract_dir, zip_path)?;
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = File::create(&dest)?;
        io::copy(&mut entry, &mut out)?;
        return Ok(clean_path_str(&dest));
    }
    Ok(raw.to_owned())
}

/// Substitutes `[group:artifact:version[:classifier][@ext]]` and `{KEY}` placeholders
/// in `install_profile.json` processor args/outputs. Unknown `{KEY}` is a hard error.
pub fn substitute_processor_token(
    raw: &str,
    vars: &BTreeMap<String, String>,
    libraries_dir: &Path,
) -> Result<String> {
    if raw.starts_with('[') && raw.ends_with(']') {
        let coord = MavenCoord::parse(raw)?;
        let full = libraries_dir.join(coord.relative_path());
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent)?;
        }
        return Ok(clean_path_str(&full));
    }
    if raw.starts_with('\'') && raw.ends_with('\'') && raw.len() >= 2 {
        return Ok(raw[1..raw.len() - 1].to_owned());
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('}') else {
            bail!("unterminated placeholder in processor arg '{raw}'");
        };
        let key = &after[..end];
        let val = vars
            .get(key)
            .ok_or_else(|| anyhow!("unknown processor placeholder '{{{key}}}' in arg '{raw}'"))?;
        out.push_str(val);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn outputs_already_valid(
    outputs: &BTreeMap<String, String>,
    vars: &BTreeMap<String, String>,
    libraries_dir: &Path,
) -> Result<bool> {
    for (raw_path, raw_hash) in outputs {
        let path_str = substitute_processor_token(raw_path, vars, libraries_dir)?;
        let expected_sha1 = substitute_processor_token(raw_hash, vars, libraries_dir)?;
        let path = Path::new(&path_str);
        if !path.is_file() {
            return Ok(false);
        }
        let observed = hash_file(HashAlgorithm::Sha1, path)?;
        if !observed.eq_ignore_ascii_case(expected_sha1.trim().trim_matches('\'')) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Extracts `Main-Class` from a JAR's `META-INF/MANIFEST.MF`, properly unfolding
/// RFC-822 / JAR 72-byte continuation lines (lines starting with a single space).
pub fn read_jar_main_class(jar_path: &Path) -> Result<String> {
    let file = File::open(jar_path)?;
    let mut archive = ZipArchive::new(file)?;
    let mut raw = String::new();
    archive
        .by_name("META-INF/MANIFEST.MF")
        .with_context(|| format!("{} missing META-INF/MANIFEST.MF", jar_path.display()))?
        .read_to_string(&mut raw)?;
    parse_manifest_main_class(&raw)
        .ok_or_else(|| anyhow!("{} manifest has no Main-Class", jar_path.display()))
}

pub fn parse_manifest_main_class(manifest_text: &str) -> Option<String> {
    let unfolded = manifest_text.replace("\r\n", "\n").replace("\n ", "");
    for line in unfolded.lines() {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("Main-Class")
        {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

async fn download_installer_libraries(
    net: &NetClient,
    libraries_dir: &Path,
    installer_jar: &Path,
    libs: &[LibraryEntry],
    default_repo: &str,
    concurrency: usize,
    progress: Arc<dyn Fn(LoaderProgress) + Send + Sync>,
) -> Result<()> {
    // First extract any embedded `maven/...` artifacts from inside the installer jar.
    let mut tasks = Vec::<(String, PathBuf, Vec<String>, Option<HashSpec>)>::new();
    let mut seen = std::collections::BTreeSet::new();
    {
        let file = File::open(installer_jar)?;
        let mut archive = ZipArchive::new(file)?;
        for lib in libs {
            let coord = MavenCoord::parse(&lib.name).ok();
            let art = lib.downloads.as_ref().and_then(|d| d.artifact.as_ref());
            let rel = art
                .and_then(|a| a.path.clone())
                .or_else(|| coord.as_ref().map(MavenCoord::relative_path));
            let Some(rel) = rel else { continue };
            if !seen.insert(rel.clone()) {
                continue;
            }
            let dest = libraries_dir.join(&rel);
            let url = art
                .map(|a| a.url.as_str())
                .filter(|u| !u.is_empty())
                .map(ToOwned::to_owned);
            let sha1 = art
                .and_then(|a| a.sha1.as_deref())
                .and_then(|s| HashSpec::sha1(s).ok());

            if url.is_none() {
                // Embedded under `maven/<rel>` inside installer JAR, or produced by a processor.
                let embedded_name = format!("maven/{rel}");
                if let Ok(mut entry) = archive.by_name(&embedded_name) {
                    if let Some(parent) = dest.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    let mut bytes = Vec::new();
                    entry.read_to_end(&mut bytes)?;
                    atomic_write(&dest, &bytes)?;
                }
                continue;
            }

            let mut urls = Vec::new();
            if let Some(u) = url {
                urls.push(u);
            }
            if let Some(c) = &coord {
                let fallback = c.repo_url(default_repo);
                if !urls.contains(&fallback) {
                    urls.push(fallback);
                }
            }
            tasks.push((lib.name.clone(), dest, urls, sha1));
        }
    }

    let total = tasks.len();
    let done = Arc::new(AtomicUsize::new(0));
    let mut stream = futures_util::stream::iter(tasks)
        .map(|(name, dest, urls, sha1)| {
            let net = net.clone();
            let done = Arc::clone(&done);
            let progress = Arc::clone(&progress);
            async move {
                net.download_to_path(&urls, &dest, sha1.as_ref(), |_| {})
                    .await
                    .with_context(|| format!("failed to fetch loader library {name}"))?;
                let c = done.fetch_add(1, Ordering::Relaxed) + 1;
                progress(LoaderProgress {
                    stage: "Downloading loader libraries".to_owned(),
                    completed: c,
                    total,
                    detail: name,
                });
                Ok::<(), anyhow::Error>(())
            }
        })
        .buffer_unordered(concurrency.clamp(1, 24));
    while let Some(res) = stream.next().await {
        res?;
    }
    Ok(())
}

async fn download_merged_libraries(
    net: &NetClient,
    libraries_dir: &Path,
    profile: &MergedProfile,
    concurrency: usize,
    progress: Arc<dyn Fn(LoaderProgress) + Send + Sync>,
) -> Result<()> {
    let total = profile.libraries.len();
    let done = Arc::new(AtomicUsize::new(0));
    let mut stream = futures_util::stream::iter(profile.libraries.clone())
        .map(|lib| {
            let net = net.clone();
            let dest = libraries_dir.join(&lib.relative_path);
            let done = Arc::clone(&done);
            let progress = Arc::clone(&progress);
            async move {
                if let Some(url) = &lib.url {
                    let expected = lib.sha1.as_deref().and_then(|s| HashSpec::sha1(s).ok());
                    net.download_to_path(
                        std::slice::from_ref(url),
                        &dest,
                        expected.as_ref(),
                        |_| {},
                    )
                    .await
                    .with_context(|| format!("failed to download library {}", lib.name))?;
                }
                let c = done.fetch_add(1, Ordering::Relaxed) + 1;
                progress(LoaderProgress {
                    stage: "Downloading Minecraft libraries".to_owned(),
                    completed: c,
                    total,
                    detail: lib.name,
                });
                Ok::<(), anyhow::Error>(())
            }
        })
        .buffer_unordered(concurrency.clamp(1, 24));
    while let Some(res) = stream.next().await {
        res?;
    }
    Ok(())
}

async fn download_assets(
    net: &NetClient,
    assets_dir: &Path,
    asset_index: &ss_meta::AssetIndexRef,
    concurrency: usize,
    progress: Arc<dyn Fn(LoaderProgress) + Send + Sync>,
) -> Result<()> {
    let indexes_dir = assets_dir.join("indexes");
    let objects_dir = assets_dir.join("objects");
    fs::create_dir_all(&indexes_dir)?;
    fs::create_dir_all(&objects_dir)?;

    let index_path = indexes_dir.join(format!("{}.json", asset_index.id));
    let idx_sha1 = HashSpec::sha1(&asset_index.sha1).ok();
    net.download_to_path(
        std::slice::from_ref(&asset_index.url),
        &index_path,
        idx_sha1.as_ref(),
        |_| {},
    )
    .await
    .context("failed to download Minecraft asset index")?;

    let index_val: Value = serde_json::from_slice(&fs::read(&index_path)?)?;
    let objects = index_val["objects"]
        .as_object()
        .ok_or_else(|| anyhow!("asset index missing objects map"))?;

    let mut missing = Vec::<(String, PathBuf, String)>::new();
    let resources_base = net.endpoints.mojang_resources.trim_end_matches('/');
    for obj in objects.values() {
        let Some(hash) = obj["hash"].as_str() else {
            continue;
        };
        if hash.len() < 4 {
            continue;
        }
        let prefix = &hash[..2];
        let dest = objects_dir.join(prefix).join(hash);
        if dest.is_file() {
            continue;
        }
        missing.push((
            hash.to_owned(),
            dest,
            format!("{resources_base}/{prefix}/{hash}"),
        ));
    }

    if missing.is_empty() {
        return Ok(());
    }
    let total = missing.len();
    let done = Arc::new(AtomicUsize::new(0));
    let mut stream = futures_util::stream::iter(missing)
        .map(|(hash, dest, url)| {
            let net = net.clone();
            let done = Arc::clone(&done);
            let progress = Arc::clone(&progress);
            async move {
                let spec = HashSpec::sha1(&hash).ok();
                net.download_to_path(&[url], &dest, spec.as_ref(), |_| {})
                    .await?;
                let c = done.fetch_add(1, Ordering::Relaxed) + 1;
                if c == total || c.is_multiple_of(25) {
                    progress(LoaderProgress {
                        stage: "Downloading Minecraft assets".to_owned(),
                        completed: c,
                        total,
                        detail: format!("{c}/{total} assets"),
                    });
                }
                Ok::<(), anyhow::Error>(())
            }
        })
        .buffer_unordered(concurrency.clamp(1, 32));
    while let Some(res) = stream.next().await {
        res?;
    }
    Ok(())
}

/// Extracts legacy (pre-1.19) classifier native libraries into `natives_dir`.
pub fn extract_legacy_natives(
    libraries_dir: &Path,
    profile: &MergedProfile,
    natives_dir: &Path,
) -> Result<()> {
    fs::create_dir_all(natives_dir)?;
    for lib in &profile.libraries {
        if !lib.is_native_extract {
            continue;
        }
        let jar_path = libraries_dir.join(&lib.relative_path);
        if !jar_path.is_file() {
            continue;
        }
        let file = File::open(&jar_path)?;
        let mut archive = ZipArchive::new(file)?;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i)?;
            let name = entry.name().to_owned();
            if entry.is_dir()
                || name.starts_with("META-INF/")
                || lib.extract_excludes.iter().any(|ex| name.starts_with(ex))
            {
                continue;
            }
            let dest = safe_join(natives_dir, &name)?;
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out = File::create(&dest)?;
            io::copy(&mut entry, &mut out)?;
        }
    }
    Ok(())
}

/// Reads `world_version` from `version.json` embedded inside the vanilla Minecraft client JAR
/// so freshly generated `options.txt` files include `version:<world_version>`.
pub fn read_world_data_version_from_client_jar(client_jar: &Path) -> Option<u32> {
    let file = File::open(client_jar).ok()?;
    let mut archive = ZipArchive::new(file).ok()?;
    let mut text = String::new();
    archive
        .by_name("version.json")
        .ok()?
        .read_to_string(&mut text)
        .ok()?;
    let val: Value = serde_json::from_str(&text).ok()?;
    val["world_version"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
}

fn clean_path_str(path: &Path) -> String {
    let s = path.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return stripped.to_owned();
        }
    }
    s.into_owned()
}

pub fn sha256_of_file_opt(path: &Path) -> Option<String> {
    fs::read(path).ok().map(|b| sha256_bytes(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unfolds_72_byte_manifest_main_class_continuations() {
        let mf = "Manifest-Version: 1.0\r\nMain-Class: net.neoforged.installertools.\r\n ConsoleTool\r\n";
        assert_eq!(
            parse_manifest_main_class(mf).as_deref(),
            Some("net.neoforged.installertools.ConsoleTool")
        );
    }

    #[test]
    fn parses_neoforge_versions_for_1_21_1_and_26_1_2() {
        let xml = "<metadata><versioning><versions>\
            <version>21.1.244</version><version>21.1.264</version>\
            <version>26.1.2.80</version><version>26.1.2.82</version>\
            </versions></versioning></metadata>";
        assert_eq!(
            parse_neoforge_versions_xml(xml, "1.21.1").unwrap(),
            vec!["21.1.264", "21.1.244"]
        );
        assert_eq!(
            parse_neoforge_versions_xml(xml, "26.1.2").unwrap(),
            vec!["26.1.2.82", "26.1.2.80"]
        );
    }

    #[test]
    fn processor_token_substitution_rejects_unknown_keys() {
        let mut vars = BTreeMap::new();
        vars.insert("ROOT".to_owned(), "/data".to_owned());
        let libs = PathBuf::from("/data/libraries");
        assert_eq!(
            substitute_processor_token("{ROOT}/run.sh", &vars, &libs).unwrap(),
            "/data/run.sh"
        );
        assert_eq!(
            substitute_processor_token("'26.1.2-1'", &vars, &libs).unwrap(),
            "26.1.2-1"
        );
        assert!(substitute_processor_token("{UNKNOWN_VAR}", &vars, &libs).is_err());
    }
}
