use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use ss_types::{Arch, JvmTuningPreset, MavenCoord, Os, TargetPlatform};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionManifestV2 {
    pub latest: LatestVersions,
    pub versions: Vec<VersionManifestEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LatestVersions {
    pub release: String,
    pub snapshot: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionManifestEntry {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub url: String,
    #[serde(default)]
    pub sha1: Option<String>,
    #[serde(rename = "releaseTime", default)]
    pub release_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct VersionProfile {
    pub id: String,
    #[serde(rename = "inheritsFrom", default)]
    pub inherits_from: Option<String>,
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
    #[serde(rename = "mainClass", default)]
    pub main_class: Option<String>,
    #[serde(default)]
    pub assets: Option<String>,
    #[serde(rename = "assetIndex", default)]
    pub asset_index: Option<AssetIndexRef>,
    #[serde(default)]
    pub downloads: Option<VersionDownloads>,
    #[serde(rename = "javaVersion", default)]
    pub java_version: Option<JavaVersionSpec>,
    #[serde(default)]
    pub libraries: Vec<LibraryEntry>,
    #[serde(default)]
    pub arguments: Option<LaunchArguments>,
    #[serde(rename = "minecraftArguments", default)]
    pub minecraft_arguments: Option<String>,
    #[serde(default)]
    pub logging: Option<LoggingSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetIndexRef {
    pub id: String,
    pub sha1: String,
    pub size: u64,
    #[serde(rename = "totalSize", default)]
    pub total_size: u64,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct VersionDownloads {
    pub client: Option<DownloadArtifact>,
    pub server: Option<DownloadArtifact>,
    pub client_mappings: Option<DownloadArtifact>,
    pub server_mappings: Option<DownloadArtifact>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadArtifact {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub sha1: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JavaVersionSpec {
    #[serde(default)]
    pub component: Option<String>,
    #[serde(rename = "majorVersion")]
    pub major_version: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryEntry {
    pub name: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub downloads: Option<LibraryDownloads>,
    #[serde(default)]
    pub rules: Vec<Rule>,
    #[serde(default)]
    pub natives: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub extract: Option<ExtractSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LibraryDownloads {
    #[serde(default)]
    pub artifact: Option<DownloadArtifact>,
    #[serde(default)]
    pub classifiers: BTreeMap<String, DownloadArtifact>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ExtractSpec {
    #[serde(default)]
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rule {
    pub action: String,
    #[serde(default)]
    pub os: Option<OsRule>,
    #[serde(default)]
    pub features: Option<BTreeMap<String, bool>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OsRule {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub arch: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LaunchArguments {
    #[serde(default)]
    pub game: Vec<ArgumentItem>,
    #[serde(default)]
    pub jvm: Vec<ArgumentItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ArgumentItem {
    Simple(String),
    Conditional {
        rules: Vec<Rule>,
        value: StringOrList,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StringOrList {
    One(String),
    Many(Vec<String>),
}

impl StringOrList {
    pub fn into_vec(self) -> Vec<String> {
        match self {
            Self::One(s) => vec![s],
            Self::Many(v) => v,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoggingSpec {
    pub client: Option<ClientLoggingSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientLoggingSpec {
    pub argument: String,
    pub file: LoggingFileSpec,
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoggingFileSpec {
    pub id: String,
    pub sha1: String,
    pub size: u64,
    pub url: String,
}

#[derive(Debug, Clone, Default)]
pub struct LaunchFeatures {
    pub is_demo_user: bool,
    pub has_custom_resolution: bool,
    pub has_quick_plays_support: bool,
    pub is_quick_play_singleplayer: bool,
    pub is_quick_play_multiplayer: bool,
    pub is_quick_play_realms: bool,
}

impl LaunchFeatures {
    pub fn get(&self, name: &str) -> bool {
        match name {
            "is_demo_user" => self.is_demo_user,
            "has_custom_resolution" => self.has_custom_resolution,
            "has_quick_plays_support" => self.has_quick_plays_support,
            "is_quick_play_singleplayer" => self.is_quick_play_singleplayer,
            "is_quick_play_multiplayer" => self.is_quick_play_multiplayer,
            "is_quick_play_realms" => self.is_quick_play_realms,
            _ => false,
        }
    }
}

/// Evaluates Mojang rules: empty => allow; otherwise default deny, last matching rule wins.
pub fn evaluate_rules(rules: &[Rule], platform: TargetPlatform, features: &LaunchFeatures) -> bool {
    if rules.is_empty() {
        return true;
    }
    let mut allowed = false;
    for rule in rules {
        if rule_matches(rule, platform, features) {
            allowed = rule.action == "allow";
        }
    }
    allowed
}

fn rule_matches(rule: &Rule, platform: TargetPlatform, features: &LaunchFeatures) -> bool {
    if let Some(os) = &rule.os {
        if let Some(name) = &os.name
            && !name.eq_ignore_ascii_case(platform.mojang_os_name())
        {
            return false;
        }
        if let Some(arch) = &os.arch {
            let matches_arch = match arch.to_ascii_lowercase().as_str() {
                "x86" => platform.arch == Arch::X86,
                "x64" | "x86_64" | "amd64" => platform.arch == Arch::X64,
                "arm64" | "aarch64" => platform.arch == Arch::Arm64,
                _ => false,
            };
            if !matches_arch {
                return false;
            }
        }
    }
    if let Some(req_features) = &rule.features {
        for (name, expected) in req_features {
            if features.get(name) != *expected {
                return false;
            }
        }
    }
    true
}

/// Resolved concrete library artifact ready to download & place on the classpath.
#[derive(Debug, Clone)]
pub struct ResolvedLibrary {
    pub name: String,
    pub dedup_key: String,
    pub relative_path: String,
    pub url: Option<String>,
    pub sha1: Option<String>,
    pub size: Option<u64>,
    pub is_native_extract: bool,
    pub extract_excludes: Vec<String>,
}

/// Merges a child loader profile (`inheritsFrom`) onto its vanilla parent profile.
///
/// Rules:
/// - Child scalars win (`id`, `mainClass`, `javaVersion` if set).
/// - `arguments.jvm` and `arguments.game` concatenate parent then child.
/// - Libraries are filtered by OS/arch rules FIRST, then deduplicated by
///   `group:artifact[:classifier]` with the child winning (never blindly picking
///   the highest version, since loaders pin downward intentionally).
/// - On Linux `arm64`, automatically adds `natives-linux-arm64` LWJGL artifacts
///   from Maven Central since Mojang's manifests omit Linux ARM64 natives.
pub fn merge_profiles(
    parent: &VersionProfile,
    child: Option<&VersionProfile>,
    platform: TargetPlatform,
    maven_central_base: &str,
) -> Result<MergedProfile> {
    let features = LaunchFeatures::default();
    let mut libs_by_key = BTreeMap::<String, ResolvedLibrary>::new();
    let mut lib_order = Vec::<String>::new();

    let mut insert_libs = |entries: &[LibraryEntry], default_repo: &str, from_child: bool| {
        for entry in entries {
            if !evaluate_rules(&entry.rules, platform, &features) {
                continue;
            }
            for resolved in resolve_library_entry(entry, platform, default_repo) {
                if !libs_by_key.contains_key(&resolved.dedup_key) {
                    lib_order.push(resolved.dedup_key.clone());
                } else if from_child
                    && let Some(prev) = libs_by_key.get(&resolved.dedup_key)
                    && prev.name != resolved.name
                {
                    tracing::debug!(
                        key = %resolved.dedup_key,
                        parent = %prev.name,
                        child = %resolved.name,
                        "loader profile overrode parent library version"
                    );
                }
                libs_by_key.insert(resolved.dedup_key.clone(), resolved);
            }
        }
    };

    insert_libs(&parent.libraries, "https://libraries.minecraft.net", false);
    if let Some(ch) = child {
        insert_libs(&ch.libraries, "https://libraries.minecraft.net", true);
    }

    // Linux aarch64 LWJGL native patch table: add `natives-linux-arm64` for every LWJGL artifact.
    if platform.os == Os::Linux && platform.arch == Arch::Arm64 {
        let mut arm64_additions = Vec::new();
        for key in &lib_order {
            if let Some(lib) = libs_by_key.get(key)
                && let Ok(coord) = MavenCoord::parse(&lib.name)
                && coord.group == "org.lwjgl"
                && coord.classifier.is_none()
            {
                let native_coord = MavenCoord {
                    group: coord.group.clone(),
                    artifact: coord.artifact.clone(),
                    version: coord.version.clone(),
                    classifier: Some("natives-linux-arm64".to_owned()),
                    extension: "jar".to_owned(),
                };
                let dedup = native_coord.dedup_key();
                if !libs_by_key.contains_key(&dedup) {
                    arm64_additions.push(ResolvedLibrary {
                        name: format!(
                            "{}:{}:{}:natives-linux-arm64",
                            native_coord.group, native_coord.artifact, native_coord.version
                        ),
                        dedup_key: dedup,
                        relative_path: native_coord.relative_path(),
                        url: Some(native_coord.repo_url(maven_central_base)),
                        sha1: None,
                        size: None,
                        is_native_extract: false,
                        extract_excludes: Vec::new(),
                    });
                }
            }
        }
        for add in arm64_additions {
            lib_order.push(add.dedup_key.clone());
            libs_by_key.insert(add.dedup_key.clone(), add);
        }
    }

    let libraries: Vec<ResolvedLibrary> = lib_order
        .into_iter()
        .filter_map(|k| libs_by_key.remove(&k))
        .collect();

    let id = child.map_or_else(|| parent.id.clone(), |c| c.id.clone());
    let main_class = child
        .and_then(|c| c.main_class.clone())
        .or_else(|| parent.main_class.clone())
        .ok_or_else(|| anyhow!("merged profile '{id}' has no mainClass"))?;
    let java_major = child
        .and_then(|c| c.java_version.as_ref())
        .or(parent.java_version.as_ref())
        .map_or(21, |j| j.major_version);
    let assets = child
        .and_then(|c| c.assets.clone())
        .or_else(|| parent.assets.clone())
        .unwrap_or_else(|| "legacy".to_owned());
    let asset_index = child
        .and_then(|c| c.asset_index.clone())
        .or_else(|| parent.asset_index.clone());
    let logging = child
        .and_then(|c| c.logging.clone())
        .or_else(|| parent.logging.clone());
    let client_download = parent.downloads.as_ref().and_then(|d| d.client.clone());

    let mut jvm_args = Vec::new();
    let mut game_args = Vec::new();
    let legacy_mc_args = child
        .and_then(|c| c.minecraft_arguments.clone())
        .or_else(|| parent.minecraft_arguments.clone());

    if let Some(p_args) = &parent.arguments {
        jvm_args.extend(p_args.jvm.clone());
        game_args.extend(p_args.game.clone());
    }
    if let Some(c_args) = child.and_then(|c| c.arguments.as_ref()) {
        jvm_args.extend(c_args.jvm.clone());
        game_args.extend(c_args.game.clone());
    }

    Ok(MergedProfile {
        id,
        vanilla_id: parent.id.clone(),
        main_class,
        java_major,
        assets,
        asset_index,
        client_download,
        logging,
        libraries,
        jvm_args,
        game_args,
        legacy_mc_args,
    })
}

#[derive(Debug, Clone)]
pub struct MergedProfile {
    pub id: String,
    pub vanilla_id: String,
    pub main_class: String,
    pub java_major: u32,
    pub assets: String,
    pub asset_index: Option<AssetIndexRef>,
    pub client_download: Option<DownloadArtifact>,
    pub logging: Option<LoggingSpec>,
    pub libraries: Vec<ResolvedLibrary>,
    pub jvm_args: Vec<ArgumentItem>,
    pub game_args: Vec<ArgumentItem>,
    pub legacy_mc_args: Option<String>,
}

fn resolve_library_entry(
    entry: &LibraryEntry,
    platform: TargetPlatform,
    default_repo: &str,
) -> Vec<ResolvedLibrary> {
    let mut out = Vec::new();
    let parsed = MavenCoord::parse(&entry.name).ok();

    if let Some(dl) = &entry.downloads {
        if let Some(art) = &dl.artifact {
            let rel_path = art
                .path
                .clone()
                .or_else(|| parsed.as_ref().map(MavenCoord::relative_path))
                .unwrap_or_default();
            let dedup = parsed
                .as_ref()
                .map_or_else(|| entry.name.clone(), MavenCoord::dedup_key);
            if !rel_path.is_empty() {
                out.push(ResolvedLibrary {
                    name: entry.name.clone(),
                    dedup_key: dedup,
                    relative_path: rel_path,
                    url: (!art.url.is_empty()).then(|| art.url.clone()),
                    sha1: art.sha1.clone(),
                    size: art.size,
                    is_native_extract: false,
                    extract_excludes: Vec::new(),
                });
            }
        }
        // Handle legacy pre-1.19 `natives` classifiers map.
        if let Some(natives_map) = &entry.natives
            && let Some(raw_classifier) = natives_map.get(platform.mojang_os_name())
        {
            let arch_bits = if platform.arch == Arch::X86 {
                "32"
            } else {
                "64"
            };
            let classifier = raw_classifier.replace("${arch}", arch_bits);
            if let Some(nat_art) = dl.classifiers.get(&classifier)
                && let Some(rel) = nat_art.path.clone()
            {
                out.push(ResolvedLibrary {
                    name: format!("{}:{classifier}", entry.name),
                    dedup_key: format!(
                        "{}:{classifier}",
                        parsed
                            .as_ref()
                            .map_or_else(|| entry.name.clone(), MavenCoord::dedup_key)
                    ),
                    relative_path: rel,
                    url: (!nat_art.url.is_empty()).then(|| nat_art.url.clone()),
                    sha1: nat_art.sha1.clone(),
                    size: nat_art.size,
                    is_native_extract: true,
                    extract_excludes: entry
                        .extract
                        .as_ref()
                        .map(|e| e.exclude.clone())
                        .unwrap_or_default(),
                });
            }
        }
    } else if let Some(coord) = parsed {
        // Fabric/Quilt style library entry: `name` + `url` base repo.
        let repo = entry.url.as_deref().unwrap_or(default_repo);
        out.push(ResolvedLibrary {
            name: entry.name.clone(),
            dedup_key: coord.dedup_key(),
            relative_path: coord.relative_path(),
            url: Some(coord.repo_url(repo)),
            sha1: None,
            size: None,
            is_native_extract: false,
            extract_excludes: Vec::new(),
        });
    }
    out
}

#[derive(Debug, Clone)]
pub struct LaunchContext {
    pub instance_name: String,
    pub game_dir: PathBuf,
    pub libraries_dir: PathBuf,
    pub assets_dir: PathBuf,
    pub natives_dir: PathBuf,
    pub client_jar: PathBuf,
    pub log4j_config: Option<PathBuf>,
    pub memory_min_mb: u32,
    pub memory_max_mb: u32,
    pub java_major: u32,
    pub jvm_preset: JvmTuningPreset,
    pub extra_jvm_args: Vec<String>,
    pub extra_game_args: Vec<String>,
    pub player_name: String,
    pub player_uuid: String,
    pub access_token: String,
    pub xuid: String,
    pub user_type: String,
    pub window_width: Option<u32>,
    pub window_height: Option<u32>,
    pub quick_play_server: Option<String>,
    pub demo_mode: bool,
    pub platform: TargetPlatform,
}

#[derive(Debug, Clone)]
pub struct BuiltLaunchArgs {
    pub jvm_args: Vec<String>,
    pub main_class: String,
    pub game_args: Vec<String>,
    pub classpath_entries: Vec<PathBuf>,
}

/// Builds the user-level JVM flags (heap bounds, Java 24/25+ compatibility flags,
/// garbage-collector preset, and optional extra flags) shared by both direct launches
/// and Official Minecraft Launcher profile handoff.
pub fn build_user_jvm_flags(
    memory_min_mb: u32,
    memory_max_mb: u32,
    java_major: u32,
    jvm_preset: JvmTuningPreset,
    extra_jvm_args: &[String],
) -> Vec<String> {
    let mut flags = vec![
        format!("-Xms{memory_min_mb}M"),
        format!("-Xmx{memory_max_mb}M"),
    ];
    append_java_compat_and_tuning_flags(&mut flags, java_major, jvm_preset);
    for extra in extra_jvm_args {
        let trimmed = extra.trim();
        if !trimmed.is_empty() {
            flags.push(trimmed.to_owned());
        }
    }
    flags
}

fn append_java_compat_and_tuning_flags(
    jvm_args: &mut Vec<String>,
    java_major: u32,
    jvm_preset: JvmTuningPreset,
) {
    // Automatic Java 24/25+ compatibility flags so older profiles (e.g. Minecraft 1.21.1 +
    // NeoForge 21.1.264) run cleanly on Java 25 without duplicating flags already declared by 26.1.2+.
    if java_major >= 24 {
        for compat in [
            "--sun-misc-unsafe-memory-access=allow",
            "--enable-native-access=ALL-UNNAMED",
        ] {
            push_unique_arg(jvm_args, compat);
        }
    }

    // Built-in client GC & Java 25 Compact Object Headers (JEP 519) tuning presets.
    // Default (`ClientBalanced`) uses lean, low-pause G1GC + Compact Object Headers so
    // modded Minecraft runs smoothly even on 8 GB RAM consumer laptops (~5.1 GiB heap).
    match jvm_preset {
        JvmTuningPreset::Standard => {}
        JvmTuningPreset::ClientBalanced => {
            if java_major >= 17 {
                push_unique_arg(jvm_args, "-XX:+UseG1GC");
                push_unique_arg(jvm_args, "-XX:+UnlockExperimentalVMOptions");
                push_unique_arg(jvm_args, "-XX:G1NewSizePercent=20");
                push_unique_arg(jvm_args, "-XX:G1ReservePercent=20");
                push_unique_arg(jvm_args, "-XX:MaxGCPauseMillis=50");
                push_unique_arg(jvm_args, "-XX:G1HeapRegionSize=32M");
            }
            if java_major >= 25 {
                push_unique_arg(jvm_args, "-XX:+UseCompactObjectHeaders");
            }
        }
        JvmTuningPreset::GenerationalZgc => {
            if java_major >= 21 {
                push_unique_arg(jvm_args, "-XX:+UseZGC");
                if java_major < 24 {
                    push_unique_arg(jvm_args, "-XX:+ZGenerational");
                }
            }
            if java_major >= 25 {
                push_unique_arg(jvm_args, "-XX:+UseCompactObjectHeaders");
            }
        }
    }
}

/// Expands all Mojang/NeoForge/Fabric arguments and variables into the exact
/// ordered JVM arguments, mainClass, and game arguments for launch.
pub fn build_launch_args(profile: &MergedProfile, ctx: &LaunchContext) -> BuiltLaunchArgs {
    let features = LaunchFeatures {
        is_demo_user: ctx.demo_mode,
        has_custom_resolution: ctx.window_width.is_some() && ctx.window_height.is_some(),
        has_quick_plays_support: ctx.quick_play_server.is_some(),
        is_quick_play_singleplayer: false,
        is_quick_play_multiplayer: ctx.quick_play_server.is_some(),
        is_quick_play_realms: false,
    };

    let mut classpath_entries = Vec::new();
    let mut seen_cp = BTreeSet::new();
    for lib in &profile.libraries {
        if lib.is_native_extract {
            continue;
        }
        let full = ctx.libraries_dir.join(&lib.relative_path);
        if seen_cp.insert(full.clone()) {
            classpath_entries.push(full);
        }
    }
    if seen_cp.insert(ctx.client_jar.clone()) {
        classpath_entries.push(ctx.client_jar.clone());
    }

    let cp_sep = ctx.platform.classpath_separator();
    let classpath_str = classpath_entries
        .iter()
        .map(|p| path_str(p))
        .collect::<Vec<_>>()
        .join(cp_sep);

    let mut vars = BTreeMap::<String, String>::new();
    vars.insert("auth_player_name".to_owned(), ctx.player_name.clone());
    vars.insert("version_name".to_owned(), profile.id.clone());
    vars.insert("game_directory".to_owned(), path_str(&ctx.game_dir));
    vars.insert("assets_root".to_owned(), path_str(&ctx.assets_dir));
    vars.insert("game_assets".to_owned(), path_str(&ctx.assets_dir));
    vars.insert("assets_index_name".to_owned(), profile.assets.clone());
    vars.insert("auth_uuid".to_owned(), ctx.player_uuid.clone());
    vars.insert("auth_access_token".to_owned(), ctx.access_token.clone());
    vars.insert("auth_session".to_owned(), ctx.access_token.clone());
    vars.insert("clientid".to_owned(), "miladycraft-launcher".to_owned());
    vars.insert("auth_xuid".to_owned(), ctx.xuid.clone());
    vars.insert("user_type".to_owned(), ctx.user_type.clone());
    vars.insert("user_properties".to_owned(), "{}".to_owned());
    vars.insert("version_type".to_owned(), "release".to_owned());
    vars.insert("natives_directory".to_owned(), path_str(&ctx.natives_dir));
    vars.insert("library_directory".to_owned(), path_str(&ctx.libraries_dir));
    vars.insert("classpath_separator".to_owned(), cp_sep.to_owned());
    vars.insert("launcher_name".to_owned(), "MiladycraftLauncher".to_owned());
    vars.insert(
        "launcher_version".to_owned(),
        env!("CARGO_PKG_VERSION").to_owned(),
    );
    vars.insert("classpath".to_owned(), classpath_str);
    if let (Some(w), Some(h)) = (ctx.window_width, ctx.window_height) {
        vars.insert("resolution_width".to_owned(), w.to_string());
        vars.insert("resolution_height".to_owned(), h.to_string());
    }
    if let Some(server) = &ctx.quick_play_server {
        vars.insert("quickPlayMultiplayer".to_owned(), server.clone());
        vars.insert(
            "quickPlayPath".to_owned(),
            path_str(&ctx.game_dir.join("quickPlay/log.json")),
        );
    }

    let mut jvm_args = Vec::new();
    jvm_args.push(format!("-Xms{}M", ctx.memory_min_mb));
    jvm_args.push(format!("-Xmx{}M", ctx.memory_max_mb));
    if ctx.platform.os == Os::MacOs {
        jvm_args.push(format!("-Xdock:name={}", ctx.instance_name));
    }
    if let Some(log_path) = &ctx.log4j_config
        && let Some(log_spec) = profile.logging.as_ref().and_then(|l| l.client.as_ref())
    {
        jvm_args.push(log_spec.argument.replace("${path}", &path_str(log_path)));
    }

    if profile.jvm_args.is_empty() {
        // Legacy pre-1.13 vanilla profile without explicit arguments.jvm.
        if ctx.platform.os == Os::MacOs {
            jvm_args.push("-XstartOnFirstThread".to_owned());
        }
        jvm_args.push(format!(
            "-Djava.library.path={}",
            path_str(&ctx.natives_dir)
        ));
        jvm_args.push("-cp".to_owned());
        jvm_args.push(vars["classpath"].clone());
    } else {
        for item in &profile.jvm_args {
            expand_arg_item(item, ctx.platform, &features, &vars, &mut jvm_args);
        }
    }

    append_java_compat_and_tuning_flags(&mut jvm_args, ctx.java_major, ctx.jvm_preset);

    for extra in &ctx.extra_jvm_args {
        if !extra.trim().is_empty() {
            jvm_args.push(substitute_vars(extra, &vars));
        }
    }

    let mut game_args = Vec::new();
    if !profile.game_args.is_empty() {
        for item in &profile.game_args {
            expand_arg_item(item, ctx.platform, &features, &vars, &mut game_args);
        }
    } else if let Some(legacy) = &profile.legacy_mc_args {
        for token in legacy.split_whitespace() {
            game_args.push(substitute_vars(token, &vars));
        }
        if let Some(server) = &ctx.quick_play_server {
            let (host, port) = server
                .rsplit_once(':')
                .unwrap_or((server.as_str(), "25565"));
            game_args.push("--server".to_owned());
            game_args.push(host.to_owned());
            game_args.push("--port".to_owned());
            game_args.push(port.to_owned());
        }
    }
    for extra in &ctx.extra_game_args {
        if !extra.trim().is_empty() {
            game_args.push(substitute_vars(extra, &vars));
        }
    }

    BuiltLaunchArgs {
        jvm_args,
        main_class: profile.main_class.clone(),
        game_args,
        classpath_entries,
    }
}

fn push_unique_arg(args: &mut Vec<String>, flag: &str) {
    if !args.iter().any(|a| a == flag) {
        args.push(flag.to_owned());
    }
}

fn expand_arg_item(
    item: &ArgumentItem,
    platform: TargetPlatform,
    features: &LaunchFeatures,
    vars: &BTreeMap<String, String>,
    out: &mut Vec<String>,
) {
    match item {
        ArgumentItem::Simple(s) => out.push(substitute_vars(s, vars)),
        ArgumentItem::Conditional { rules, value } => {
            if evaluate_rules(rules, platform, features) {
                for s in value.clone().into_vec() {
                    out.push(substitute_vars(&s, vars));
                }
            }
        }
    }
}

fn substitute_vars(template: &str, vars: &BTreeMap<String, String>) -> String {
    let mut out = template.to_owned();
    for (k, v) in vars {
        let placeholder = format!("${{{k}}}");
        if out.contains(&placeholder) {
            out = out.replace(&placeholder, v);
        }
    }
    out
}

fn path_str(path: &Path) -> String {
    let raw = path.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            return stripped.to_owned();
        }
    }
    raw.into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_neoforge_21_1_and_26_1_2_data_driven_without_special_cases() {
        let mc_26: VersionProfile = serde_json::from_str(
            r#"{
                "id": "26.1.2",
                "mainClass": "net.minecraft.client.main.Main",
                "assets": "26",
                "javaVersion": { "majorVersion": 25 },
                "arguments": {
                    "jvm": [
                        "--sun-misc-unsafe-memory-access=allow",
                        "--enable-native-access=ALL-UNNAMED",
                        "-cp", "${classpath}"
                    ],
                    "game": ["--username", "${auth_player_name}", "--version", "${version_name}"]
                },
                "libraries": [
                    { "name": "org.ow2.asm:asm:9.7" },
                    { "name": "org.lwjgl:lwjgl:3.4.1" }
                ]
            }"#,
        )
        .unwrap();
        let nf_26: VersionProfile = serde_json::from_str(
            r#"{
                "id": "neoforge-26.1.2.82",
                "inheritsFrom": "26.1.2",
                "mainClass": "net.neoforged.fml.startup.Client",
                "arguments": {
                    "jvm": ["-DlibraryDirectory=${library_directory}"],
                    "game": ["--fml.neoForgeVersion", "26.1.2.82"]
                },
                "libraries": [
                    { "name": "org.ow2.asm:asm:9.9.1" }
                ]
            }"#,
        )
        .unwrap();

        let merged = merge_profiles(
            &mc_26,
            Some(&nf_26),
            TargetPlatform {
                os: Os::Linux,
                arch: Arch::Arm64,
            },
            "https://repo1.maven.org/maven2",
        )
        .unwrap();

        assert_eq!(merged.main_class, "net.neoforged.fml.startup.Client");
        assert_eq!(merged.java_major, 25);
        // Child ASM 9.9.1 overrides parent ASM 9.7
        assert!(
            merged
                .libraries
                .iter()
                .any(|l| l.name == "org.ow2.asm:asm:9.9.1")
        );
        assert!(
            !merged
                .libraries
                .iter()
                .any(|l| l.name == "org.ow2.asm:asm:9.7")
        );
        // Linux ARM64 LWJGL native injected automatically!
        assert!(
            merged
                .libraries
                .iter()
                .any(|l| l.name == "org.lwjgl:lwjgl:3.4.1:natives-linux-arm64")
        );

        let args = build_launch_args(
            &merged,
            &LaunchContext {
                instance_name: "Test 26.1.2".to_owned(),
                game_dir: PathBuf::from("/game"),
                libraries_dir: PathBuf::from("/libs"),
                assets_dir: PathBuf::from("/assets"),
                natives_dir: PathBuf::from("/natives"),
                client_jar: PathBuf::from("/versions/neoforge-26.1.2.82/neoforge-26.1.2.82.jar"),
                log4j_config: None,
                memory_min_mb: 2048,
                memory_max_mb: 4096,
                java_major: 25,
                jvm_preset: JvmTuningPreset::Standard,
                extra_jvm_args: Vec::new(),
                extra_game_args: Vec::new(),
                player_name: "Onno".to_owned(),
                player_uuid: "0000".to_owned(),
                access_token: "tok".to_owned(),
                xuid: "0".to_owned(),
                user_type: "msa".to_owned(),
                window_width: None,
                window_height: None,
                quick_play_server: None,
                demo_mode: false,
                platform: TargetPlatform {
                    os: Os::Linux,
                    arch: Arch::Arm64,
                },
            },
        );
        assert!(
            args.jvm_args
                .contains(&"--sun-misc-unsafe-memory-access=allow".to_owned())
        );
        assert!(
            args.jvm_args
                .contains(&"--enable-native-access=ALL-UNNAMED".to_owned())
        );
        assert!(
            args.jvm_args
                .contains(&"-DlibraryDirectory=/libs".to_owned())
        );
        assert!(args.game_args.contains(&"--fml.neoForgeVersion".to_owned()));
    }

    #[test]
    fn user_jvm_flags_match_java_25_client_balanced_tuning() {
        let flags = build_user_jvm_flags(
            2048,
            5222,
            25,
            JvmTuningPreset::ClientBalanced,
            &["-Dmiladycraft.test=1".to_owned()],
        );
        assert_eq!(flags[0], "-Xms2048M");
        assert_eq!(flags[1], "-Xmx5222M");
        assert!(flags.contains(&"--sun-misc-unsafe-memory-access=allow".to_owned()));
        assert!(flags.contains(&"--enable-native-access=ALL-UNNAMED".to_owned()));
        assert!(flags.contains(&"-XX:+UseG1GC".to_owned()));
        assert!(flags.contains(&"-XX:+UseCompactObjectHeaders".to_owned()));
        assert!(flags.contains(&"-Dmiladycraft.test=1".to_owned()));
    }
}
