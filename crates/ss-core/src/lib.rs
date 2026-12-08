use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use ss_auth::{AuthDiagnostics, AuthManager, DeviceCodeChallenge, PendingBrowserAuth};
use ss_java::{JavaManager, JavaRuntimeInfo, plan_memory};
use ss_launch::{CrashDiagnosis, LogLevel, LogRecord, diagnose_crash, spawn_minecraft};
use ss_loaders::{
    RuntimeLayout, extract_legacy_natives, prepare_runtime, resolve_required_java_major,
};
use ss_meta::{LaunchContext, build_launch_args, build_user_jvm_flags};
use ss_net::{Endpoints, NetClient};
use ss_pack::{
    SyncOptions, apply_sync, audit_owned_files, fetch_remote_pack, import_mrpack, import_packwiz,
    inspect_prism_zip,
};
use ss_store::{ContentStore, atomic_write, atomic_write_json};
use ss_types::{
    AccountProfile, FlagshipChannel, FlagshipProfile, GlobalSettings, InstalledModEntry,
    InstanceConfig, InstancePackBinding, InstanceSummary, JvmTuningPreset, LoaderFamily,
    LoaderSpec, PackSide, PackSyncState, PatchLedger, TargetPlatform, safe_join,
};
use ss_vault::{EncryptedFileVault, TokenVault};
use tokio::sync::{Mutex, mpsc};

pub mod official_launcher;
pub mod reminet;
pub use official_launcher::{
    OFFICIAL_MINECRAFT_DOWNLOAD_URL, OfficialInstallProgress, OfficialLaunchReceipt,
    OfficialLauncherKind, OfficialLauncherTarget, OfficialMinecraftProfile, OfficialProfileSpec,
    backup_and_reset_official_profiles, detect_managed_official_launcher, detect_official_launcher,
    detect_official_launcher_with_managed, detect_official_minecraft_profile,
    ensure_official_launcher_installed, is_official_launcher_running, official_minecraft_dir,
    reveal_official_launcher_in_file_manager, spawn_official_launcher,
    spawn_official_launcher_target, spawn_official_launcher_with_managed, upsert_official_profile,
    write_official_quick_play_version_json,
};
pub use reminet::{
    PendingReminetLogin, ReminetExchangeParams, ReminetHandoffReceipt, ReminetLinkStatus,
    clear_reminet_handoff, compute_account_binding_nonce, parse_manual_callback_code,
    read_reminet_status, resolve_minecraft_profile_by_username,
};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RemoteLauncherConfig {
    #[serde(default)]
    pub msa_client_id: Option<String>,
    #[serde(default)]
    pub latest_version: Option<String>,
    #[serde(default)]
    pub download_url: Option<String>,
}

/// Embedded flagship profile (`flagship.toml`) bundled into the binary.
pub const EMBEDDED_FLAGSHIP_TOML: &str = include_str!("../../../flagship.toml");

/// Embedded Miladycraft icon PNG bytes.
pub const EMBEDDED_FLAGSHIP_ICON_PNG: &[u8] =
    include_bytes!("../../../assets/miladycraft-icon.png");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum LauncherEvent {
    Progress {
        instance_id: String,
        stage: String,
        fraction: f32,
        detail: String,
    },
    PackSynced {
        instance_id: String,
        pack_version: String,
        downloaded: usize,
        cached: usize,
        patch_actions: usize,
    },
    GameStarted {
        instance_id: String,
        pid: Option<u32>,
    },
    GameLog {
        instance_id: String,
        record: LogRecord,
    },
    GameExited {
        instance_id: String,
        exit_code: i32,
        diagnosis: Option<CrashDiagnosis>,
    },
    Error {
        instance_id: Option<String>,
        message: String,
    },
}

#[derive(Debug, Clone, Default)]
pub struct PlayOptions {
    pub skip_pack_update: bool,
    pub allow_offline: bool,
    pub quick_play_override: Option<String>,
    pub force_demo: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepairReport {
    pub pack_version: String,
    pub missing_restored: usize,
    pub corrupted_repaired: usize,
    pub downloaded_artifacts: usize,
    pub cached_artifacts: usize,
}

#[derive(Debug, Clone)]
pub struct CreateInstanceRequest {
    pub name: String,
    pub minecraft: String,
    pub loader: LoaderSpec,
    pub memory_max_mb: Option<u32>,
    pub quick_play_server: Option<String>,
}

/// Core headless engine owning storage, flagship bootstrapping, instances,
/// pack syncing, auth, Java provisioning, and running game processes.
pub struct LauncherCore {
    pub data_root: PathBuf,
    pub flagship: FlagshipProfile,
    pub store: ContentStore,
    pub layout: RuntimeLayout,
    pub net: NetClient,
    pub java: JavaManager,
    pub auth: AuthManager,
    running_pids: Arc<Mutex<BTreeMap<String, tokio::sync::oneshot::Sender<()>>>>,
}

impl LauncherCore {
    /// Opens the launcher at the OS-appropriate data directory (never inside OneDrive),
    /// or portable `<exe_dir>/data` if `portable.txt` sits next to the executable,
    /// or `SMOOTHSTONE_DATA_DIR` when overridden.
    pub fn open_default() -> Result<Self> {
        let data_root = resolve_default_data_root()?;
        Self::open_at(data_root, Endpoints::production(), None)
    }

    /// Opens the launcher with explicit optional `--data-dir` / `--portable` overrides.
    pub fn open_with_overrides(data_dir: Option<&Path>, portable: bool) -> Result<Self> {
        let data_root = resolve_data_root(data_dir, portable)?;
        Self::open_at(data_root, Endpoints::production(), None)
    }

    /// Returns true if `data_root` is running in portable mode (beside the executable).
    pub fn is_portable_mode(&self) -> bool {
        portable_data_dir().is_some_and(|p| p == self.data_root)
    }

    pub fn open_at(
        data_root: PathBuf,
        endpoints: Endpoints,
        vault_override: Option<Arc<dyn TokenVault>>,
    ) -> Result<Self> {
        fs::create_dir_all(&data_root)?;
        fs::create_dir_all(data_root.join("instances"))?;
        let flagship = FlagshipProfile::parse_toml(EMBEDDED_FLAGSHIP_TOML)?;
        let store = ContentStore::open(data_root.join("store"))?;
        let layout = RuntimeLayout::from_data_root(&data_root);
        let net = NetClient::new(endpoints)?;
        let java = JavaManager::new(data_root.join("runtimes"));
        let vault: Arc<dyn TokenVault> = match vault_override {
            Some(v) => v,
            None => Arc::new(EncryptedFileVault::open(data_root.join("vault"))?),
        };
        let auth = AuthManager::new(data_root.join("accounts.json"), vault, net.clone());

        let core = Self {
            data_root,
            flagship,
            store,
            layout,
            net,
            java,
            auth,
            running_pids: Arc::new(Mutex::new(BTreeMap::new())),
        };
        core.ensure_flagship_instances()?;
        Ok(core)
    }

    pub fn settings_path(&self) -> PathBuf {
        self.data_root.join("settings.json")
    }

    pub fn load_settings(&self) -> Result<GlobalSettings> {
        let path = self.settings_path();
        if !path.is_file() {
            return Ok(GlobalSettings::default());
        }
        Ok(serde_json::from_slice(&fs::read(path)?)?)
    }

    pub fn save_settings(&self, settings: &GlobalSettings) -> Result<()> {
        atomic_write_json(&self.settings_path(), settings)
    }

    pub fn remote_config_path(&self) -> PathBuf {
        self.data_root.join("remote-config.json")
    }

    pub fn load_cached_remote_config(&self) -> RemoteLauncherConfig {
        let path = self.remote_config_path();
        fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice::<RemoteLauncherConfig>(&b).ok())
            .unwrap_or_default()
    }

    /// Best-effort HTTPS check against `flagship.remote_config_url` (e.g.
    /// `https://update.miladycraft.net/launcher.json`). Allows already-shipped launchers to
    /// flip seamlessly to direct Microsoft OAuth2 PKCE the moment Remilia's Entra Client ID
    /// is approved, without requiring players to re-download the binary.
    pub async fn refresh_remote_config(&self) -> Option<RemoteLauncherConfig> {
        let url = self
            .flagship
            .remote_config_url
            .as_deref()
            .map(str::trim)
            .filter(|u| u.starts_with("https://"))?;
        let fetched = tokio::time::timeout(
            std::time::Duration::from_secs(6),
            self.net.get_json::<RemoteLauncherConfig>(url),
        )
        .await
        .ok()?
        .ok()?;
        let sanitized = RemoteLauncherConfig {
            msa_client_id: fetched
                .msa_client_id
                .as_deref()
                .map(str::trim)
                .filter(|id| uuid::Uuid::parse_str(id).is_ok())
                .map(ToOwned::to_owned),
            latest_version: fetched.latest_version,
            download_url: fetched.download_url,
        };
        let _ = atomic_write_json(&self.remote_config_path(), &sanitized);
        Some(sanitized)
    }

    /// Resolves effective Microsoft Entra Client ID:
    /// 1. `MILADYCRAFT_MSA_CLIENT_ID` (or `SMOOTHSTONE_MSA_CLIENT_ID`) runtime env var
    /// 2. User setting in `settings.json`
    /// 3. Compile-time `MILADYCRAFT_MSA_CLIENT_ID` (or `SMOOTHSTONE_MSA_CLIENT_ID`)
    /// 4. Embedded `flagship.toml` `msa_client_id`
    /// 5. Cached remote `launcher.json` `msa_client_id` (validated UUID)
    pub fn effective_msa_client_id(&self) -> Option<String> {
        for var in ["MILADYCRAFT_MSA_CLIENT_ID", "SMOOTHSTONE_MSA_CLIENT_ID"] {
            if let Ok(env_id) = std::env::var(var)
                && !env_id.trim().is_empty()
            {
                return Some(env_id.trim().to_owned());
            }
        }
        if let Ok(settings) = self.load_settings()
            && let Some(id) = settings.msa_client_id
            && !id.trim().is_empty()
        {
            return Some(id.trim().to_owned());
        }
        if let Some(built_in) =
            option_env!("MILADYCRAFT_MSA_CLIENT_ID").or(option_env!("SMOOTHSTONE_MSA_CLIENT_ID"))
            && !built_in.trim().is_empty()
        {
            return Some(built_in.trim().to_owned());
        }
        if !self.flagship.msa_client_id.trim().is_empty() {
            return Some(self.flagship.msa_client_id.trim().to_owned());
        }
        if let Some(remote_id) = self.load_cached_remote_config().msa_client_id
            && uuid::Uuid::parse_str(remote_id.trim()).is_ok()
        {
            return Some(remote_id.trim().to_owned());
        }
        None
    }

    /// Reads the active public Minecraft username & UUID from `.minecraft/launcher_accounts*.json`
    /// (display metadata only — never reads tokens).
    pub fn detected_official_profile(&self) -> Option<OfficialMinecraftProfile> {
        let dir = official_minecraft_dir().ok()?;
        detect_official_minecraft_profile(&dir)
    }

    /// Returns the best known active Minecraft identity: direct launcher account first,
    /// falling back to the read-only public profile detected in `.minecraft`.
    pub fn active_minecraft_identity(&self) -> Option<OfficialMinecraftProfile> {
        if let Ok(Some(acct)) = self.active_account() {
            let uuid = reminet::normalize_mc_uuid(&acct.uuid).unwrap_or(acct.uuid);
            return Some(OfficialMinecraftProfile {
                uuid,
                username: acct.username,
            });
        }
        self.detected_official_profile()
    }

    pub fn reminet_status(&self, instance_id: &str) -> ReminetLinkStatus {
        let uuid = self.active_minecraft_identity().map(|p| p.uuid);
        read_reminet_status(&self.game_dir(instance_id), uuid.as_deref())
    }

    pub async fn resolve_minecraft_profile(
        &self,
        username: &str,
    ) -> Result<OfficialMinecraftProfile> {
        resolve_minecraft_profile_by_username(&self.net, username).await
    }

    pub async fn begin_reminet_login(
        &self,
        instance_id: &str,
        mc_uuid: &str,
        force_login: bool,
    ) -> Result<PendingReminetLogin> {
        reminet::begin_reminet_login(&self.net, &self.game_dir(instance_id), mc_uuid, force_login)
            .await
    }

    pub async fn complete_reminet_login(
        &self,
        instance_id: &str,
        params: &ReminetExchangeParams,
        code: &str,
    ) -> Result<ReminetHandoffReceipt> {
        reminet::complete_reminet_login(&self.net, &self.game_dir(instance_id), params, code).await
    }

    /// Ensures the Official Minecraft Launcher is available (reusing an existing system install
    /// unless `force_managed` is set, or automatically downloading Mojang's official zero-admin
    /// standalone launcher into `<data_root>/official-launcher/`).
    pub async fn ensure_official_launcher(
        &self,
        force_managed: bool,
        event_tx: mpsc::UnboundedSender<LauncherEvent>,
    ) -> Result<OfficialLauncherTarget> {
        ensure_official_launcher_installed(&self.net, &self.data_root, force_managed, move |p| {
            let frac = if p.total_bytes > 0 {
                (p.downloaded_bytes as f32 / p.total_bytes as f32).clamp(0.05, 0.98)
            } else {
                0.5
            };
            let _ = event_tx.send(LauncherEvent::Progress {
                instance_id: "official-launcher".to_owned(),
                stage: p.stage,
                fraction: frac,
                detail: String::new(),
            });
        })
        .await
    }

    pub fn instance_dir(&self, id: &str) -> PathBuf {
        self.data_root.join("instances").join(id)
    }

    pub fn game_dir(&self, id: &str) -> PathBuf {
        self.instance_dir(id).join("minecraft")
    }

    /// Ensures the default flagship channel instance (`miladycraft-smp`) exists out of the box.
    pub fn ensure_flagship_instances(&self) -> Result<()> {
        if let Some(default_ch) = self.flagship.default_channel_spec() {
            self.ensure_flagship_channel_instance(default_ch)?;
        }
        Ok(())
    }

    pub fn ensure_flagship_channel_instance(&self, ch: &FlagshipChannel) -> Result<InstanceConfig> {
        let seed_dir = portable_base_dir();
        self.ensure_flagship_channel_instance_with_seed_dir(ch, seed_dir.as_deref())
    }

    pub fn ensure_flagship_channel_instance_with_seed_dir(
        &self,
        ch: &FlagshipChannel,
        seed_dir: Option<&Path>,
    ) -> Result<InstanceConfig> {
        let id = format!("miladycraft-{}", ch.id);
        let dir = self.instance_dir(&id);
        let cfg_path = dir.join("instance.json");
        if cfg_path.is_file() {
            match self.load_instance(&id) {
                Ok(existing) => {
                    let _ = fs::create_dir_all(self.game_dir(&id));
                    self.ensure_flagship_default_options(&id, ch, &existing.minecraft);
                    return Ok(existing);
                }
                Err(err) if is_recoverable_instance_error(&err) => {
                    let backup_name = format!(
                        "instance.json.corrupt-{}",
                        Utc::now().format("%Y%m%dT%H%M%SZ")
                    );
                    let backup_path = dir.join(&backup_name);
                    let _ = fs::rename(&cfg_path, &backup_path);
                    tracing::warn!(
                        path = %cfg_path.display(),
                        backup = %backup_path.display(),
                        error = %err,
                        "corrupted flagship instance.json backed up; recreating cleanly"
                    );
                }
                Err(err) => return Err(err),
            }
        }
        fs::create_dir_all(self.game_dir(&id))?;
        let pub_key = (!self.flagship.channel_public_key_hex.trim().is_empty())
            .then(|| self.flagship.channel_public_key_hex.trim().to_owned());

        let mut minecraft = ch.minecraft_version.clone();
        let mut loader = LoaderSpec {
            family: ch.loader_family,
            version: ch.loader_version.clone(),
            installer_sha256: None,
        };
        let mut recommended_mem = ch.recommended_memory_mb;

        // If a standalone `miladycraft-<version>.zip` sits beside the executable (default public
        // channel only), seed initial Minecraft/loader/memory metadata from it dynamically instead
        // of hardcoding versions — strictly validating version strings and clamping RAM, and NEVER
        // letting an untrusted sibling archive override trusted channel pointer URLs.
        if !ch.internal
            && ch.id == self.flagship.default_channel
            && let Some(seed_zip) = seed_dir.and_then(find_sibling_pack_seed_in)
            && let Ok(spec) = inspect_prism_zip(&seed_zip)
        {
            if is_safe_version_token(&spec.minecraft) {
                minecraft = spec.minecraft;
            }
            if spec
                .loader
                .version
                .as_deref()
                .is_none_or(is_safe_version_token)
            {
                loader = spec.loader;
            }
            if let Some(mem) = spec.memory_max_mb {
                recommended_mem = mem.clamp(2048, 16384);
            }
            tracing::info!(
                seed = %seed_zip.display(),
                mc = %minecraft,
                loader = ?loader.family,
                "seeded flagship instance versions from sibling standalone pack zip"
            );
        }

        let cfg = InstanceConfig {
            schema: 1,
            id: id.clone(),
            name: ch.name.clone(),
            flagship: true,
            minecraft,
            loader,
            java_major: Some(ch.java_major),
            java_override: None,
            memory_max_mb: Some(recommended_mem),
            memory_min_mb: None,
            jvm_preset: JvmTuningPreset::ClientBalanced,
            extra_jvm_args: Vec::new(),
            extra_game_args: Vec::new(),
            window_width: None,
            window_height: None,
            quick_play_server: ch.quick_play_server.clone(),
            quick_play_enabled: false,
            pack: Some(InstancePackBinding {
                pack_id: "miladycraft".to_owned(),
                channel: ch.id.clone(),
                pointer_url: ch.pointer_url.clone(),
                legacy_packwiz_url: ch.legacy_packwiz_url.clone(),
                public_key_hex: pub_key,
                auto_update: true,
            }),
            last_played_at: None,
            total_play_seconds: 0,
            notes: Some(ch.description.clone()),
        };

        self.ensure_flagship_default_options(&id, ch, &cfg.minecraft);
        self.save_instance(&cfg)?;

        // Clear any surviving pointer ETag when recreating a missing/corrupt instance.json so the
        // next pack check reconciles actual Minecraft/loader versions instead of hitting HTTP 304.
        if let Ok(mut state) = self.load_pack_state(&id)
            && state.pointer_etag.take().is_some()
        {
            let _ = atomic_write_json(&dir.join("pack-state.json"), &state);
        }

        Ok(cfg)
    }

    fn resolve_world_data_version(&self, mc_version: &str) -> u32 {
        let jar_path = self
            .layout
            .versions_dir
            .join(mc_version)
            .join(format!("{mc_version}.jar"));
        ss_loaders::read_world_data_version_from_client_jar(&jar_path)
            .unwrap_or_else(|| ss_pack::default_data_version_for_mc(mc_version))
    }

    fn ensure_options_version_header(game_dir: &Path, data_version: u32) {
        let opts_path = game_dir.join("options.txt");
        let Ok(text) = fs::read_to_string(&opts_path) else {
            return;
        };
        let has_version = text.lines().any(|line| {
            line.split_once(':')
                .is_some_and(|(k, v)| k.trim() == "version" && !v.trim().is_empty())
        });
        if !has_version {
            let patched = format!("version:{data_version}\n{text}");
            let _ = atomic_write(&opts_path, patched.as_bytes());
        }
    }

    fn ensure_flagship_default_options(&self, id: &str, ch: &FlagshipChannel, mc_version: &str) {
        // Seed options.txt from a sibling flagship instance (e.g. SMP -> DEV) on first creation,
        // or write clean defaults with a valid Minecraft DataVersion header plus narrator &
        // accessibility onboarding disabled so Minecraft never runs OptionsKeyLwjgl3Fix reset
        // and players don't get the loud startup narration prompt.
        let game_dir = self.game_dir(id);
        let target_opts = game_dir.join("options.txt");
        let dv = self.resolve_world_data_version(mc_version);
        if !target_opts.is_file() {
            for sibling in &self.flagship.channels {
                if sibling.id == ch.id {
                    continue;
                }
                let sib_opts = self
                    .game_dir(&format!("miladycraft-{}", sibling.id))
                    .join("options.txt");
                if sib_opts.is_file() {
                    let _ = fs::copy(&sib_opts, &target_opts);
                    break;
                }
            }
        }
        if target_opts.is_file() {
            Self::ensure_options_version_header(&game_dir, dv);
        } else {
            let default_opts = format!(
                "version:{dv}\nnarrator:0\nnarratorHotkey:false\nonboardAccessibility:false\n"
            );
            let _ = atomic_write(&target_opts, default_opts.as_bytes());
        }
    }

    /// Loads an instance config, automatically recreating missing or JSON-corrupted flagship
    /// instances (`miladycraft-smp`, `miladycraft-dev`) while backing up unreadable files.
    pub fn ensure_instance_ready(&self, instance_id: &str) -> Result<InstanceConfig> {
        match self.load_instance(instance_id) {
            Ok(cfg) => {
                fs::create_dir_all(self.game_dir(instance_id))?;
                Ok(cfg)
            }
            Err(err) if is_recoverable_instance_error(&err) => {
                if let Some(ch_id) = instance_id.strip_prefix("miladycraft-")
                    && let Some(ch) = self.flagship.channel(ch_id).cloned()
                {
                    tracing::warn!(
                        instance = instance_id,
                        error = %err,
                        "flagship instance missing or unreadable; recreating automatically"
                    );
                    return self.ensure_flagship_channel_instance(&ch);
                }
                Err(err)
            }
            Err(err) => Err(err),
        }
    }

    pub fn load_instance(&self, id: &str) -> Result<InstanceConfig> {
        let path = self.instance_dir(id).join("instance.json");
        let bytes = fs::read(&path)
            .with_context(|| format!("failed to read instance config {}", path.display()))?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub fn save_instance(&self, cfg: &InstanceConfig) -> Result<()> {
        let dir = self.instance_dir(&cfg.id);
        fs::create_dir_all(dir.join("minecraft"))?;
        atomic_write_json(&dir.join("instance.json"), cfg)
    }

    pub fn list_instances(&self) -> Result<Vec<InstanceConfig>> {
        let root = self.data_root.join("instances");
        if !root.is_dir() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            let cfg_path = entry.path().join("instance.json");
            if cfg_path.is_file()
                && let Ok(cfg) = serde_json::from_slice::<InstanceConfig>(&fs::read(&cfg_path)?)
            {
                out.push(cfg);
            }
        }
        out.sort_by(|a, b| b.flagship.cmp(&a.flagship).then(a.name.cmp(&b.name)));
        Ok(out)
    }

    pub async fn list_instance_summaries(&self) -> Result<Vec<InstanceSummary>> {
        let running = self.running_pids.lock().await;
        let instances = self.list_instances()?;
        let mut summaries = Vec::with_capacity(instances.len());
        for inst in instances {
            let sync_state = self.load_pack_state(&inst.id).unwrap_or_default();
            let mods = self.list_instance_mods(&inst.id).unwrap_or_default();
            summaries.push(InstanceSummary {
                running: running.contains_key(&inst.id),
                channel: inst.pack.as_ref().map(|p| p.channel.clone()),
                pack_version: sync_state.applied_pack_version,
                mod_count: mods.len(),
                id: inst.id,
                name: inst.name,
                flagship: inst.flagship,
                minecraft: inst.minecraft,
                loader: inst.loader,
                last_played_at: inst.last_played_at,
            });
        }
        Ok(summaries)
    }

    pub fn create_instance(&self, req: &CreateInstanceRequest) -> Result<InstanceConfig> {
        let slug = unique_instance_id(&self.data_root.join("instances"), &req.name);
        let cfg = InstanceConfig {
            schema: 1,
            id: slug,
            name: req.name.trim().to_owned(),
            flagship: false,
            minecraft: req.minecraft.trim().to_owned(),
            loader: req.loader.clone(),
            java_major: None,
            java_override: None,
            memory_max_mb: req.memory_max_mb,
            memory_min_mb: None,
            jvm_preset: JvmTuningPreset::ClientBalanced,
            extra_jvm_args: Vec::new(),
            extra_game_args: Vec::new(),
            window_width: None,
            window_height: None,
            quick_play_server: req.quick_play_server.clone(),
            quick_play_enabled: false,
            pack: None,
            last_played_at: None,
            total_play_seconds: 0,
            notes: None,
        };
        self.save_instance(&cfg)?;
        Ok(cfg)
    }

    pub fn delete_instance(&self, id: &str) -> Result<()> {
        let dir = self.instance_dir(id);
        if dir.is_dir() {
            fs::remove_dir_all(&dir)?;
        }
        Ok(())
    }

    pub fn import_prism_zip_instance(&self, zip_path: &Path) -> Result<InstanceConfig> {
        let spec = inspect_prism_zip(zip_path)?;
        if !is_safe_version_token(&spec.minecraft) {
            bail!("invalid Minecraft version '{}' in archive", spec.minecraft);
        }
        if let Some(lv) = spec.loader.version.as_deref()
            && !is_safe_version_token(lv)
        {
            bail!("invalid loader version '{lv}' in archive");
        }
        let mut cfg = self.create_instance(&CreateInstanceRequest {
            name: spec.name,
            minecraft: spec.minecraft,
            loader: spec.loader,
            memory_max_mb: spec.memory_max_mb.map(|m| m.clamp(1024, 32768)),
            quick_play_server: None,
        })?;
        cfg.extra_jvm_args = spec.extra_jvm_args;
        if let Some(binding) = spec.smoothstone_binding {
            if !is_allowed_remote_url(&binding.pointer_url) {
                bail!(
                    "refusing non-HTTPS pack pointer URL '{}' in imported archive",
                    binding.pointer_url
                );
            }
            if let Some(legacy) = binding.legacy_packwiz_url.as_deref()
                && !legacy.trim().is_empty()
                && !is_allowed_remote_url(legacy)
            {
                bail!("refusing non-HTTPS legacy Packwiz URL '{legacy}' in imported archive");
            }
            cfg.pack = Some(InstancePackBinding {
                pack_id: binding.pack_id,
                channel: binding.channel,
                pointer_url: binding.pointer_url,
                legacy_packwiz_url: binding.legacy_packwiz_url,
                public_key_hex: binding.public_key_hex,
                auto_update: true,
            });
        } else if let Some(pw_url) = spec.pre_launch_packwiz_url {
            if !is_allowed_remote_url(&pw_url) {
                bail!("refusing non-HTTPS Packwiz URL '{pw_url}' in imported archive");
            }
            cfg.pack = Some(InstancePackBinding {
                pack_id: cfg.id.clone(),
                channel: "imported".to_owned(),
                pointer_url: String::new(),
                legacy_packwiz_url: Some(pw_url),
                public_key_hex: None,
                auto_update: true,
            });
        }
        self.save_instance(&cfg)?;
        Ok(cfg)
    }

    pub fn import_mrpack_as_instance(&self, mrpack_path: &Path) -> Result<InstanceConfig> {
        let tmp = tempfile::tempdir()?;
        let report = import_mrpack(mrpack_path, tmp.path())?;
        let cfg = self.create_instance(&CreateInstanceRequest {
            name: report.pack_name,
            minecraft: report.minecraft,
            loader: report.loader,
            memory_max_mb: Some(4096),
            quick_play_server: None,
        })?;
        // Copy overrides immediately into the instance game directory.
        let overrides = tmp.path().join("overrides");
        if overrides.is_dir() {
            copy_dir_recursive(&overrides, &self.game_dir(&cfg.id))?;
        }
        Ok(cfg)
    }

    pub fn import_local_packwiz_as_instance(&self, packwiz_dir: &Path) -> Result<InstanceConfig> {
        let tmp = tempfile::tempdir()?;
        let report = import_packwiz(packwiz_dir, tmp.path())?;
        let cfg = self.create_instance(&CreateInstanceRequest {
            name: report.pack_name,
            minecraft: report.minecraft,
            loader: report.loader,
            memory_max_mb: Some(6144),
            quick_play_server: None,
        })?;
        let overrides = tmp.path().join("overrides");
        if overrides.is_dir() {
            copy_dir_recursive(&overrides, &self.game_dir(&cfg.id))?;
        }
        Ok(cfg)
    }

    pub fn load_pack_state(&self, instance_id: &str) -> Result<PackSyncState> {
        ss_pack::sync::load_sync_state(&self.instance_dir(instance_id))
    }

    pub fn load_patch_ledger(&self, instance_id: &str) -> Result<PatchLedger> {
        ss_pack::sync::load_patch_ledger(&self.instance_dir(instance_id))
    }

    pub fn list_instance_mods(&self, instance_id: &str) -> Result<Vec<InstalledModEntry>> {
        let mods_dir = self.game_dir(instance_id).join("mods");
        if !mods_dir.is_dir() {
            return Ok(Vec::new());
        }
        let state = self.load_pack_state(instance_id).unwrap_or_default();
        let mut entries = Vec::new();
        for entry in fs::read_dir(&mods_dir)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let filename = entry.file_name().to_string_lossy().into_owned();
            let lower_name = filename.to_ascii_lowercase();
            let enabled = if Path::new(&filename)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("jar"))
            {
                true
            } else if lower_name.ends_with(".jar.disabled") {
                false
            } else {
                continue;
            };
            let base_jar = filename.strip_suffix(".disabled").unwrap_or(&filename);
            let rel = format!("mods/{base_jar}");
            let owned = state.owned_files.get(&rel);
            let size_bytes = fs::metadata(&path).map_or(0, |m| m.len());
            entries.push(InstalledModEntry {
                filename,
                path,
                enabled,
                pack_managed: owned.is_some(),
                mod_id: owned.and_then(|o| o.mod_id.clone()),
                size_bytes,
            });
        }
        entries.sort_by(|a, b| {
            a.filename
                .to_ascii_lowercase()
                .cmp(&b.filename.to_ascii_lowercase())
        });
        Ok(entries)
    }

    /// Toggles a mod `.jar` <-> `.jar.disabled` and records pack mod IDs in
    /// `pack-state.json` so user disable choices survive future pack version bumps!
    pub fn toggle_instance_mod(&self, instance_id: &str, filename: &str) -> Result<bool> {
        let mods_dir = self.game_dir(instance_id).join("mods");
        let src = safe_join(&mods_dir, filename)?;
        if !src.is_file() {
            bail!("mod file '{filename}' not found");
        }
        let (new_name, now_enabled, base_jar) =
            if let Some(stripped) = filename.strip_suffix(".disabled") {
                (stripped.to_owned(), true, stripped.to_owned())
            } else {
                (format!("{filename}.disabled"), false, filename.to_owned())
            };
        let dest = safe_join(&mods_dir, &new_name)?;
        ss_store::rename_with_retry(&src, &dest)?;

        let mut state = self.load_pack_state(instance_id).unwrap_or_default();
        let rel = format!("mods/{base_jar}");
        if let Some(mod_id) = state.owned_files.get(&rel).and_then(|o| o.mod_id.clone()) {
            if now_enabled {
                state.disabled_mod_ids.remove(&mod_id);
            } else {
                state.disabled_mod_ids.insert(mod_id);
            }
            atomic_write_json(
                &self.instance_dir(instance_id).join("pack-state.json"),
                &state,
            )?;
        }
        Ok(now_enabled)
    }

    pub fn add_local_mod_jar(&self, instance_id: &str, jar_source: &Path) -> Result<PathBuf> {
        let filename = jar_source
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| anyhow!("invalid mod filename"))?;
        let dest = safe_join(&self.game_dir(instance_id).join("mods"), filename)?;
        atomic_write(&dest, &fs::read(jar_source)?)?;
        Ok(dest)
    }

    pub fn remove_instance_mod(&self, instance_id: &str, filename: &str) -> Result<()> {
        let target = safe_join(&self.game_dir(instance_id).join("mods"), filename)?;
        if target.is_file() {
            fs::remove_file(&target)?;
        }
        Ok(())
    }

    pub fn list_all_javas(&self) -> Result<Vec<JavaRuntimeInfo>> {
        let mut all = self.java.list_managed()?;
        let system = self.java.detect_system_javas();
        for sys in system {
            if !all.iter().any(|m| m.java_executable == sys.java_executable) {
                all.push(sys);
            }
        }
        Ok(all)
    }

    pub async fn begin_microsoft_browser_login(&self) -> Result<PendingBrowserAuth> {
        let cid = self.effective_msa_client_id().ok_or_else(|| {
            anyhow!(
                "Microsoft client ID not set. Add it in Options > Advanced or set MILADYCRAFT_MSA_CLIENT_ID."
            )
        })?;
        self.auth.begin_browser_login(&cid).await
    }

    pub async fn complete_microsoft_browser_login(
        &self,
        code: &str,
        redirect_uri: &str,
        code_verifier: &str,
        diag: &mut AuthDiagnostics,
    ) -> Result<AccountProfile> {
        let cid = self.effective_msa_client_id().ok_or_else(|| {
            anyhow!(
                "Microsoft client ID not set. Add it in Options > Advanced or set MILADYCRAFT_MSA_CLIENT_ID."
            )
        })?;
        self.auth
            .complete_browser_login(&cid, code, redirect_uri, code_verifier, diag)
            .await
    }

    pub async fn begin_microsoft_device_code_login(
        &self,
        diag: &mut AuthDiagnostics,
    ) -> Result<DeviceCodeChallenge> {
        let cid = self.effective_msa_client_id().ok_or_else(|| {
            anyhow!(
                "Microsoft client ID not set. Add it in Options > Advanced or set MILADYCRAFT_MSA_CLIENT_ID."
            )
        })?;
        self.auth.begin_device_code_login(&cid, diag).await
    }

    pub async fn poll_microsoft_device_code_login(
        &self,
        challenge: &DeviceCodeChallenge,
        diag: &mut AuthDiagnostics,
    ) -> Result<AccountProfile> {
        let cid = self.effective_msa_client_id().ok_or_else(|| {
            anyhow!(
                "Microsoft client ID not set. Add it in Options > Advanced or set MILADYCRAFT_MSA_CLIENT_ID."
            )
        })?;
        self.auth
            .poll_device_code_until_complete(&cid, challenge, diag)
            .await
    }

    /// Forces a pack update check and sync on an instance without launching Minecraft.
    /// Automatically detects missing managed files or deleted flagship instances and heals them.
    pub async fn sync_instance_pack(
        &self,
        instance_id: &str,
        force: bool,
        event_tx: mpsc::UnboundedSender<LauncherEvent>,
    ) -> Result<String> {
        let mut cfg = self.ensure_instance_ready(instance_id)?;
        let Some(binding) = cfg.pack.clone() else {
            bail!("instance '{instance_id}' is not bound to a Smoothstone Pack");
        };
        let inst_dir = self.instance_dir(instance_id);
        let game_dir = self.game_dir(instance_id);
        let settings = self.load_settings().unwrap_or_default();
        let state = self.load_pack_state(instance_id).unwrap_or_default();
        let audit = audit_owned_files(&game_dir, &state, false);
        let needs_heal = !audit.is_healthy() || state.applied_pack_version.is_none();
        let etag = if force || needs_heal {
            None
        } else {
            state.pointer_etag.as_deref()
        };
        let stage_msg = if audit.missing.is_empty() {
            "Checking for pack updates".to_owned()
        } else {
            format!("Restoring {} missing pack file(s)", audit.missing.len())
        };
        let _ = event_tx.send(LauncherEvent::Progress {
            instance_id: instance_id.to_owned(),
            stage: stage_msg,
            fraction: 0.10,
            detail: format!("Channel '{}'", binding.channel),
        });
        let resolved = fetch_remote_pack(
            &self.net,
            &binding.pointer_url,
            binding.legacy_packwiz_url.as_deref(),
            Some(binding.channel.as_str()),
            binding.public_key_hex.as_deref(),
            etag,
            state.applied_seq,
            force,
        )
        .await?;
        if resolved.not_modified {
            let ver = state
                .applied_pack_version
                .unwrap_or_else(|| "up to date".to_owned());
            let _ = event_tx.send(LauncherEvent::Progress {
                instance_id: instance_id.to_owned(),
                stage: "Pack is up to date".to_owned(),
                fraction: 1.0,
                detail: ver.clone(),
            });
            return Ok(ver);
        }
        let manifest = resolved
            .manifest
            .ok_or_else(|| anyhow!("remote pack response did not include a manifest"))?;
        cfg.minecraft.clone_from(&manifest.minecraft);
        cfg.loader = manifest.loader.clone();
        if let Some(j) = &manifest.java {
            cfg.java_major = Some(cfg.java_major.unwrap_or(0).max(j.major));
        }
        if cfg.quick_play_server.is_none() {
            cfg.quick_play_server.clone_from(&manifest.quick_play);
        }
        self.save_instance(&cfg)?;

        let sha = resolved.manifest_sha256.unwrap_or_default();
        let seq = resolved
            .pointer
            .as_ref()
            .map_or(state.applied_seq, |p| p.seq);
        let tx_p = event_tx.clone();
        let id_p = instance_id.to_owned();
        let report = apply_sync(
            &self.net,
            &self.store,
            &manifest,
            &sha,
            seq,
            resolved.etag,
            &SyncOptions {
                instance_dir: inst_dir,
                game_dir,
                side: PackSide::Client,
                concurrency: settings.download_concurrency,
                world_data_version: Some(self.resolve_world_data_version(&manifest.minecraft)),
                allow_downgrade: force,
                allow_symlink_dirs: Vec::new(),
                migrate_packwiz: false,
            },
            move |prog| {
                let frac = if prog.total_files > 0 {
                    0.15 + 0.85 * (prog.completed_files as f32 / prog.total_files as f32)
                } else {
                    0.5
                };
                let _ = tx_p.send(LauncherEvent::Progress {
                    instance_id: id_p.clone(),
                    stage: prog.stage,
                    fraction: frac,
                    detail: prog.current_item,
                });
            },
        )
        .await?;
        let _ = event_tx.send(LauncherEvent::PackSynced {
            instance_id: instance_id.to_owned(),
            pack_version: report.pack_version.clone(),
            downloaded: report.downloaded_artifacts,
            cached: report.cached_artifacts,
            patch_actions: report.patch_actions.len(),
        });
        Ok(report.pack_version)
    }

    /// Runs a full cryptographic integrity audit & repair on a bound instance:
    /// fetches the remote manifest first (so offline failures never delete local files),
    /// verifies SHA-256 of every `Replace`-policy managed file off the async runtime,
    /// evicts any corrupted backing CAS objects, and re-syncs cleanly without touching
    /// user worlds, screenshots, or disabled-mod choices.
    pub async fn repair_instance_pack(
        &self,
        instance_id: &str,
        event_tx: mpsc::UnboundedSender<LauncherEvent>,
    ) -> Result<RepairReport> {
        let mut cfg = self.ensure_instance_ready(instance_id)?;
        let Some(binding) = cfg.pack.clone() else {
            bail!("instance '{instance_id}' is not bound to a Smoothstone Pack");
        };
        let inst_dir = self.instance_dir(instance_id);
        let game_dir = self.game_dir(instance_id);
        let settings = self.load_settings().unwrap_or_default();
        let state = self.load_pack_state(instance_id).unwrap_or_default();

        // 1. Fetch remote manifest FIRST so offline or upstream failures never mutate disk.
        let _ = event_tx.send(LauncherEvent::Progress {
            instance_id: instance_id.to_owned(),
            stage: "Fetching pack manifest".to_owned(),
            fraction: 0.08,
            detail: format!("Channel '{}'", binding.channel),
        });
        let resolved = fetch_remote_pack(
            &self.net,
            &binding.pointer_url,
            binding.legacy_packwiz_url.as_deref(),
            Some(binding.channel.as_str()),
            binding.public_key_hex.as_deref(),
            None,
            state.applied_seq,
            false,
        )
        .await?;
        let manifest = resolved
            .manifest
            .ok_or_else(|| anyhow!("remote pack response did not include a manifest"))?;

        // 2. Cryptographically verify all managed Replace-policy files on a blocking thread
        //    and evict any corrupted backing CAS objects (without deleting game files early).
        let _ = event_tx.send(LauncherEvent::Progress {
            instance_id: instance_id.to_owned(),
            stage: "Verifying pack files".to_owned(),
            fraction: 0.16,
            detail: format!("{} managed file(s)", state.owned_files.len()),
        });
        let audit_game_dir = game_dir.clone();
        let audit_state = state.clone();
        let audit_store = self.store.clone();
        let audit = tokio::task::spawn_blocking(move || {
            let report = audit_owned_files(&audit_game_dir, &audit_state, true);
            for rel in report.corrupted.iter().chain(report.missing.iter()) {
                if let Some(rec) = audit_state.owned_files.get(rel)
                    && !rec.sha256.is_empty()
                    && audit_store.has(&rec.sha256)
                    && !audit_store.verify(&rec.sha256).unwrap_or(false)
                {
                    let _ = audit_store.evict(&rec.sha256);
                }
            }
            report
        })
        .await
        .context("pack integrity audit task failed")?;

        cfg.minecraft.clone_from(&manifest.minecraft);
        cfg.loader = manifest.loader.clone();
        if let Some(j) = &manifest.java {
            cfg.java_major = Some(cfg.java_major.unwrap_or(0).max(j.major));
        }
        if cfg.quick_play_server.is_none() {
            cfg.quick_play_server.clone_from(&manifest.quick_play);
        }
        self.save_instance(&cfg)?;

        let sha = resolved.manifest_sha256.unwrap_or_default();
        let seq = resolved
            .pointer
            .as_ref()
            .map_or(state.applied_seq, |p| p.seq);
        let tx_p = event_tx.clone();
        let id_p = instance_id.to_owned();
        let report = apply_sync(
            &self.net,
            &self.store,
            &manifest,
            &sha,
            seq,
            resolved.etag,
            &SyncOptions {
                instance_dir: inst_dir,
                game_dir,
                side: PackSide::Client,
                concurrency: settings.download_concurrency,
                world_data_version: Some(self.resolve_world_data_version(&manifest.minecraft)),
                allow_downgrade: false,
                allow_symlink_dirs: Vec::new(),
                migrate_packwiz: false,
            },
            move |prog| {
                let frac = if prog.total_files > 0 {
                    0.20 + 0.80 * (prog.completed_files as f32 / prog.total_files as f32)
                } else {
                    0.60
                };
                let _ = tx_p.send(LauncherEvent::Progress {
                    instance_id: id_p.clone(),
                    stage: prog.stage,
                    fraction: frac,
                    detail: prog.current_item,
                });
            },
        )
        .await?;
        let _ = event_tx.send(LauncherEvent::PackSynced {
            instance_id: instance_id.to_owned(),
            pack_version: report.pack_version.clone(),
            downloaded: report.downloaded_artifacts,
            cached: report.cached_artifacts,
            patch_actions: report.patch_actions.len(),
        });
        Ok(RepairReport {
            pack_version: report.pack_version,
            missing_restored: audit.missing.len(),
            corrupted_repaired: audit.corrupted.len(),
            downloaded_artifacts: report.downloaded_artifacts,
            cached_artifacts: report.cached_artifacts,
        })
    }

    /// Fetches available Mojang release versions (latest first) for the New Instance dialog.
    pub async fn fetch_mojang_release_versions(&self) -> Result<Vec<String>> {
        let manifest = ss_loaders::fetch_mojang_manifest(&self.net).await?;
        Ok(manifest
            .versions
            .into_iter()
            .filter(|v| v.kind == "release")
            .map(|v| v.id)
            .collect())
    }

    /// Pre-provisions Java + Minecraft + Loader for an instance without spawning the JVM
    /// (useful for headless preflight/CI and pre-warming 1.21.1 or 26.1.2 runtimes).
    pub async fn prepare_instance_runtime(
        &self,
        instance_id: &str,
        event_tx: mpsc::UnboundedSender<LauncherEvent>,
    ) -> Result<(JavaRuntimeInfo, ss_loaders::PreparedRuntime)> {
        let cfg = self.ensure_instance_ready(instance_id)?;
        let settings = self.load_settings().unwrap_or_default();
        let platform = TargetPlatform::current();

        let mojang_java = resolve_required_java_major(&self.net, &self.layout, &cfg.minecraft)
            .await
            .unwrap_or_else(|_| ss_pack::interop::default_java_major_for_mc(&cfg.minecraft));
        let required_java = mojang_java.max(cfg.java_major.unwrap_or(0));
        let explicit_java = cfg.java_override.as_deref().or_else(|| {
            settings
                .custom_java_overrides
                .get(&required_java)
                .map(PathBuf::as_path)
        });

        let java_runtime = if let Some(found) = self
            .java
            .find_existing_for_major(required_java, explicit_java)?
        {
            found
        } else {
            let tx_j = event_tx.clone();
            let id_j = instance_id.to_owned();
            self.java
                .ensure_managed_java(&self.net, required_java, move |prog| {
                    let frac = if prog.total_bytes > 0 {
                        0.05 + 0.35 * (prog.downloaded_bytes as f32 / prog.total_bytes as f32)
                    } else {
                        0.20
                    };
                    let _ = tx_j.send(LauncherEvent::Progress {
                        instance_id: id_j.clone(),
                        stage: prog.stage,
                        fraction: frac,
                        detail: format!("Java {required_java}"),
                    });
                })
                .await?
        };

        let tx_l = event_tx.clone();
        let id_l = instance_id.to_owned();
        let prepared = prepare_runtime(
            &self.net,
            &self.layout,
            &cfg.minecraft,
            &cfg.loader,
            Some(&java_runtime.java_executable),
            platform,
            settings.download_concurrency,
            move |prog| {
                let frac = if prog.total > 0 {
                    0.40 + 0.60 * (prog.completed as f32 / prog.total as f32)
                } else {
                    0.70
                };
                let _ = tx_l.send(LauncherEvent::Progress {
                    instance_id: id_l.clone(),
                    stage: prog.stage,
                    fraction: frac,
                    detail: prog.detail,
                });
            },
        )
        .await?;
        Ok((java_runtime, prepared))
    }

    pub fn active_account(&self) -> Result<Option<AccountProfile>> {
        let file = self.auth.load_accounts()?;
        Ok(file
            .active_uuid
            .as_deref()
            .and_then(|id| file.accounts.iter().find(|a| a.uuid == id))
            .or_else(|| file.accounts.first())
            .cloned())
    }

    pub async fn stop_instance(&self, instance_id: &str) -> bool {
        if let Some(kill_tx) = self.running_pids.lock().await.remove(instance_id) {
            let _ = kill_tx.send(());
            true
        } else {
            false
        }
    }

    /// The flagship one-click Play pipeline!
    ///
    /// Account check -> pack update & structured config patching (auto-updating
    /// Minecraft/NeoForge version!) -> managed Eclipse Temurin Java -> Vanilla +
    /// NeoForge/Fabric/Quilt/Forge install -> `@argfile` launch + live log stream.
    pub async fn play_instance(
        self: &Arc<Self>,
        instance_id: &str,
        opts: PlayOptions,
        event_tx: mpsc::UnboundedSender<LauncherEvent>,
    ) -> Result<()> {
        let inst_id = instance_id.to_owned();
        if self.running_pids.lock().await.contains_key(&inst_id) {
            bail!("instance '{inst_id}' is already running");
        }

        let mut cfg = self.ensure_instance_ready(&inst_id)?;
        let inst_dir = self.instance_dir(&inst_id);
        let game_dir = self.game_dir(&inst_id);
        let settings = self.load_settings().unwrap_or_default();
        let platform = TargetPlatform::current();

        // 1. Account & token verification
        let _ = event_tx.send(LauncherEvent::Progress {
            instance_id: inst_id.clone(),
            stage: "Checking account".to_owned(),
            fraction: 0.05,
            detail: "Verifying Minecraft credentials".to_owned(),
        });
        let account = self
            .active_account()?
            .ok_or_else(|| anyhow!("Sign in with Microsoft first."))?;
        let mut diag = AuthDiagnostics::default();
        let client_id = self.effective_msa_client_id();
        let creds = self
            .auth
            .ensure_launch_credentials(
                &account.uuid,
                client_id.as_deref(),
                opts.allow_offline,
                &mut diag,
            )
            .await?;

        // 2. Pack sync (if bound to a Smoothstone Pack channel or legacy Packwiz URL)
        let mut pack_recommended_mem: Option<u32> = None;
        let mut pack_min_mem: u32 = 2048;
        let mut pack_java_major: Option<u32> = None;

        if !opts.skip_pack_update
            && let Some(binding) = cfg.pack.clone()
            && binding.auto_update
        {
            let state = self.load_pack_state(&inst_id).unwrap_or_default();
            let audit = audit_owned_files(&game_dir, &state, false);
            let needs_heal = !audit.is_healthy() || state.applied_pack_version.is_none();
            let etag = if needs_heal {
                None
            } else {
                state.pointer_etag.as_deref()
            };
            let stage_msg = if audit.missing.is_empty() {
                "Checking for pack updates".to_owned()
            } else {
                format!("Restoring {} missing pack file(s)", audit.missing.len())
            };
            let _ = event_tx.send(LauncherEvent::Progress {
                instance_id: inst_id.clone(),
                stage: stage_msg,
                fraction: 0.12,
                detail: format!("Channel '{}'", binding.channel),
            });
            let resolved = fetch_remote_pack(
                &self.net,
                &binding.pointer_url,
                binding.legacy_packwiz_url.as_deref(),
                Some(binding.channel.as_str()),
                binding.public_key_hex.as_deref(),
                etag,
                state.applied_seq,
                false,
            )
            .await;

            match resolved {
                Ok(res) if res.not_modified => {
                    let _ = event_tx.send(LauncherEvent::Progress {
                        instance_id: inst_id.clone(),
                        stage: "Pack is up to date".to_owned(),
                        fraction: 0.35,
                        detail: state
                            .applied_pack_version
                            .unwrap_or_else(|| "Up to date".to_owned()),
                    });
                }
                Ok(res) => {
                    if let Some(manifest) = res.manifest {
                        // Automatically keep Minecraft + NeoForge/loader version in lockstep with the pack!
                        let loader_changed =
                            cfg.minecraft != manifest.minecraft || cfg.loader != manifest.loader;
                        cfg.minecraft.clone_from(&manifest.minecraft);
                        cfg.loader = manifest.loader.clone();
                        if let Some(java_req) = &manifest.java {
                            pack_java_major = Some(java_req.major);
                            cfg.java_major = Some(cfg.java_major.unwrap_or(0).max(java_req.major));
                        }
                        if let Some(mem) = &manifest.memory {
                            pack_recommended_mem = Some(mem.recommended_mb);
                            pack_min_mem = mem.min_mb;
                        }
                        if cfg.quick_play_server.is_none() {
                            cfg.quick_play_server.clone_from(&manifest.quick_play);
                        }
                        if loader_changed {
                            self.save_instance(&cfg)?;
                        }

                        let sha = res.manifest_sha256.unwrap_or_default();
                        let seq = res.pointer.as_ref().map_or(state.applied_seq, |p| p.seq);
                        let tx_p = event_tx.clone();
                        let id_p = inst_id.clone();
                        let report = apply_sync(
                            &self.net,
                            &self.store,
                            &manifest,
                            &sha,
                            seq,
                            res.etag,
                            &SyncOptions {
                                instance_dir: inst_dir.clone(),
                                game_dir: game_dir.clone(),
                                side: PackSide::Client,
                                concurrency: settings.download_concurrency,
                                world_data_version: Some(
                                    self.resolve_world_data_version(&manifest.minecraft),
                                ),
                                allow_downgrade: false,
                                allow_symlink_dirs: Vec::new(),
                                migrate_packwiz: false,
                            },
                            move |prog| {
                                let frac = if prog.total_files > 0 {
                                    0.15 + 0.30
                                        * (prog.completed_files as f32 / prog.total_files as f32)
                                } else {
                                    0.30
                                };
                                let _ = tx_p.send(LauncherEvent::Progress {
                                    instance_id: id_p.clone(),
                                    stage: prog.stage,
                                    fraction: frac,
                                    detail: prog.current_item,
                                });
                            },
                        )
                        .await?;

                        let _ = event_tx.send(LauncherEvent::PackSynced {
                            instance_id: inst_id.clone(),
                            pack_version: report.pack_version,
                            downloaded: report.downloaded_artifacts,
                            cached: report.cached_artifacts,
                            patch_actions: report.patch_actions.len(),
                        });
                    }
                }
                Err(err) if opts.allow_offline => {
                    tracing::warn!(error = %err, "pack update check failed; continuing offline");
                }
                Err(err) => return Err(err),
            }
        }

        // 3. Determine required Java major (Mojang version JSON + pack floor) and ensure Temurin!
        let mojang_java = resolve_required_java_major(&self.net, &self.layout, &cfg.minecraft)
            .await
            .unwrap_or_else(|_| ss_pack::interop::default_java_major_for_mc(&cfg.minecraft));
        let required_java = mojang_java
            .max(pack_java_major.unwrap_or(0))
            .max(cfg.java_major.unwrap_or(0));

        let explicit_java = cfg.java_override.as_deref().or_else(|| {
            settings
                .custom_java_overrides
                .get(&required_java)
                .map(PathBuf::as_path)
        });

        let java_runtime = if let Some(found) = self
            .java
            .find_existing_for_major(required_java, explicit_java)?
        {
            found
        } else {
            let tx_j = event_tx.clone();
            let id_j = inst_id.clone();
            self.java
                .ensure_managed_java(&self.net, required_java, move |prog| {
                    let frac = if prog.total_bytes > 0 {
                        0.45 + 0.15 * (prog.downloaded_bytes as f32 / prog.total_bytes as f32)
                    } else {
                        0.50
                    };
                    let _ = tx_j.send(LauncherEvent::Progress {
                        instance_id: id_j.clone(),
                        stage: prog.stage,
                        fraction: frac,
                        detail: format!("Java {required_java}"),
                    });
                })
                .await?
        };

        // 4. Prepare Minecraft + Loader (Vanilla, NeoForge 21/26, Fabric, Quilt, Forge)
        let tx_l = event_tx.clone();
        let id_l = inst_id.clone();
        let prepared = prepare_runtime(
            &self.net,
            &self.layout,
            &cfg.minecraft,
            &cfg.loader,
            Some(&java_runtime.java_executable),
            platform,
            settings.download_concurrency,
            move |prog| {
                let frac = if prog.total > 0 {
                    0.60 + 0.32 * (prog.completed as f32 / prog.total as f32)
                } else {
                    0.75
                };
                let _ = tx_l.send(LauncherEvent::Progress {
                    instance_id: id_l.clone(),
                    stage: prog.stage,
                    fraction: frac,
                    detail: prog.detail,
                });
            },
        )
        .await?;

        // Ensure options.txt never boots without a Minecraft DataVersion header.
        let dv = prepared
            .world_data_version
            .unwrap_or_else(|| self.resolve_world_data_version(&cfg.minecraft));
        Self::ensure_options_version_header(&game_dir, dv);

        // Extract legacy natives if present; always provide per-instance writable natives dir.
        let natives_dir = inst_dir.join("natives");
        extract_legacy_natives(&self.layout.libraries_dir, &prepared.profile, &natives_dir)?;

        // 5. Build launch argv + memory plan + spawn!
        let recommended = pack_recommended_mem
            .or(cfg.memory_max_mb)
            .or(settings.default_memory_mb)
            .unwrap_or(if cfg.loader.family == LoaderFamily::Vanilla {
                4096
            } else {
                5222
            });
        let mem = plan_memory(recommended, pack_min_mem, cfg.memory_max_mb);
        let mem_min = cfg.memory_min_mb.unwrap_or(mem.min_mb).min(mem.max_mb);

        let quick_play = opts.quick_play_override.or_else(|| {
            if cfg.quick_play_enabled || (cfg.flagship && settings.direct_join_flagship) {
                cfg.quick_play_server.clone()
            } else {
                None
            }
        });

        let launch_args = build_launch_args(
            &prepared.profile,
            &LaunchContext {
                instance_name: cfg.name.clone(),
                game_dir: game_dir.clone(),
                libraries_dir: self.layout.libraries_dir.clone(),
                assets_dir: self.layout.assets_dir.clone(),
                natives_dir,
                client_jar: prepared.client_jar,
                log4j_config: prepared.log4j_config,
                memory_min_mb: mem_min,
                memory_max_mb: mem.max_mb,
                java_major: java_runtime.major,
                jvm_preset: cfg.jvm_preset,
                extra_jvm_args: cfg.extra_jvm_args.clone(),
                extra_game_args: cfg.extra_game_args.clone(),
                player_name: creds.username,
                player_uuid: creds.uuid,
                access_token: creds.access_token,
                xuid: creds.xuid,
                user_type: creds.user_type,
                window_width: cfg.window_width,
                window_height: cfg.window_height,
                quick_play_server: quick_play,
                demo_mode: opts.force_demo,
                platform,
            },
        );

        let _ = event_tx.send(LauncherEvent::Progress {
            instance_id: inst_id.clone(),
            stage: "Launching Minecraft".to_owned(),
            fraction: 0.96,
            detail: format!("{} ({})", cfg.name, prepared.profile.id),
        });

        let (log_tx, mut log_rx) = mpsc::unbounded_channel::<LogRecord>();
        let mut spawned = spawn_minecraft(
            &java_runtime.java_executable,
            java_runtime.major,
            &game_dir,
            &inst_dir.join("run"),
            &launch_args,
            log_tx,
        )?;
        let pid = spawned.pid;
        cfg.last_played_at = Some(Utc::now().to_rfc3339());
        let _ = self.save_instance(&cfg);

        let (kill_tx, mut kill_rx) = tokio::sync::oneshot::channel::<()>();
        self.running_pids
            .lock()
            .await
            .insert(inst_id.clone(), kill_tx);
        let _ = event_tx.send(LauncherEvent::GameStarted {
            instance_id: inst_id.clone(),
            pid,
        });

        // Supervise game process & forward live logs until exit or user stop.
        let running_map = Arc::clone(&self.running_pids);
        let core_ref = Arc::clone(self);
        let started_at = std::time::Instant::now();
        tokio::spawn(async move {
            let mut recent_logs = Vec::<LogRecord>::new();
            let exit_code = loop {
                tokio::select! {
                    maybe_log = log_rx.recv() => {
                        if let Some(rec) = maybe_log {
                            if recent_logs.len() >= 400 {
                                recent_logs.remove(0);
                            }
                            recent_logs.push(rec.clone());
                            let _ = event_tx.send(LauncherEvent::GameLog {
                                instance_id: inst_id.clone(),
                                record: rec,
                            });
                        }
                    }
                    _ = &mut kill_rx => {
                        let _ = spawned.child.kill().await;
                        let status = spawned.child.wait().await.ok();
                        break status.and_then(|s| s.code()).unwrap_or(-1);
                    }
                    status_res = spawned.child.wait() => {
                        // Drain remaining buffered logs briefly.
                        while let Ok(rec) = log_rx.try_recv() {
                            if recent_logs.len() >= 400 {
                                recent_logs.remove(0);
                            }
                            recent_logs.push(rec.clone());
                            let _ = event_tx.send(LauncherEvent::GameLog {
                                instance_id: inst_id.clone(),
                                record: rec,
                            });
                        }
                        break status_res.ok().and_then(|s| s.code()).unwrap_or(-1);
                    }
                }
            };

            running_map.lock().await.remove(&inst_id);
            let elapsed = started_at.elapsed().as_secs();
            if let Ok(mut updated) = core_ref.load_instance(&inst_id) {
                updated.total_play_seconds = updated.total_play_seconds.saturating_add(elapsed);
                let _ = core_ref.save_instance(&updated);
            }

            let diagnosis = if exit_code != 0 {
                Some(diagnose_crash(exit_code, &recent_logs, &game_dir))
            } else {
                None
            };
            let _ = event_tx.send(LauncherEvent::GameExited {
                instance_id: inst_id,
                exit_code,
                diagnosis,
            });
        });

        Ok(())
    }

    /// Official Minecraft Launcher handoff pipeline for immediate real Mojang authentication:
    ///
    /// 1. Syncs the instance's bound pack into our isolated `instances/<id>/minecraft` `gameDir`.
    /// 2. Ensures healthy managed Eclipse Temurin Java (e.g. Java 25) in our launcher data root.
    /// 3. Installs Vanilla + Loader (NeoForge/Fabric/Quilt/Forge) + libraries + assets into the
    ///    Official Minecraft Launcher directory (`.minecraft`) without polluting `versions/`.
    /// 4. Atomically upserts a single custom profile in `launcher_profiles.json` pointing `gameDir`,
    ///    `javaDir`, `javaArgs`, and icon at our isolated instance, preserving all existing profiles.
    /// 5. Optionally opens the Official Minecraft Launcher so the player presses Play with their
    ///    existing Mojang / Microsoft session.
    pub async fn launch_via_official_launcher(
        &self,
        instance_id: &str,
        opts: PlayOptions,
        official_dir_override: Option<&Path>,
        open_launcher: bool,
        event_tx: mpsc::UnboundedSender<LauncherEvent>,
    ) -> Result<OfficialLaunchReceipt> {
        let inst_id = instance_id.to_owned();
        let mut cfg = self.ensure_instance_ready(&inst_id)?;
        let inst_dir = self.instance_dir(&inst_id);
        let game_dir = self.game_dir(&inst_id);
        fs::create_dir_all(&game_dir)?;
        let settings = self.load_settings().unwrap_or_default();
        let platform = TargetPlatform::current();

        let official_dir = match official_dir_override {
            Some(dir) => dir.to_path_buf(),
            None => official_minecraft_dir()?,
        };
        let official_layout =
            RuntimeLayout::for_external_minecraft_dir(&official_dir, self.data_root.join("cache"));

        // 1. Sync pack into isolated gameDir (auto-updating Minecraft/loader/configs/options.txt).
        let mut pack_recommended_mem: Option<u32> = None;
        let mut pack_min_mem: u32 = 2048;
        let mut pack_java_major: Option<u32> = None;
        let mut synced_pack_version: Option<String> = self
            .load_pack_state(&inst_id)
            .ok()
            .and_then(|s| s.applied_pack_version);

        if !opts.skip_pack_update
            && let Some(binding) = cfg.pack.clone()
            && binding.auto_update
        {
            let state = self.load_pack_state(&inst_id).unwrap_or_default();
            let audit = audit_owned_files(&game_dir, &state, false);
            let needs_heal = !audit.is_healthy() || state.applied_pack_version.is_none();
            let etag = if needs_heal {
                None
            } else {
                state.pointer_etag.as_deref()
            };
            let stage_msg = if audit.missing.is_empty() {
                "Checking for pack updates".to_owned()
            } else {
                format!("Restoring {} missing pack file(s)", audit.missing.len())
            };
            let _ = event_tx.send(LauncherEvent::Progress {
                instance_id: inst_id.clone(),
                stage: stage_msg,
                fraction: 0.08,
                detail: format!("Channel '{}'", binding.channel),
            });
            let resolved = fetch_remote_pack(
                &self.net,
                &binding.pointer_url,
                binding.legacy_packwiz_url.as_deref(),
                Some(binding.channel.as_str()),
                binding.public_key_hex.as_deref(),
                etag,
                state.applied_seq,
                false,
            )
            .await;

            match resolved {
                Ok(res) if res.not_modified => {
                    let _ = event_tx.send(LauncherEvent::Progress {
                        instance_id: inst_id.clone(),
                        stage: "Pack is up to date".to_owned(),
                        fraction: 0.30,
                        detail: state
                            .applied_pack_version
                            .unwrap_or_else(|| "Up to date".to_owned()),
                    });
                }
                Ok(res) => {
                    if let Some(manifest) = res.manifest {
                        let loader_changed =
                            cfg.minecraft != manifest.minecraft || cfg.loader != manifest.loader;
                        cfg.minecraft.clone_from(&manifest.minecraft);
                        cfg.loader = manifest.loader.clone();
                        if let Some(java_req) = &manifest.java {
                            pack_java_major = Some(java_req.major);
                            cfg.java_major = Some(cfg.java_major.unwrap_or(0).max(java_req.major));
                        }
                        if let Some(mem) = &manifest.memory {
                            pack_recommended_mem = Some(mem.recommended_mb);
                            pack_min_mem = mem.min_mb;
                        }
                        if cfg.quick_play_server.is_none() {
                            cfg.quick_play_server.clone_from(&manifest.quick_play);
                        }
                        if loader_changed {
                            self.save_instance(&cfg)?;
                        }

                        let sha = res.manifest_sha256.unwrap_or_default();
                        let seq = res.pointer.as_ref().map_or(state.applied_seq, |p| p.seq);
                        let tx_p = event_tx.clone();
                        let id_p = inst_id.clone();
                        let report = apply_sync(
                            &self.net,
                            &self.store,
                            &manifest,
                            &sha,
                            seq,
                            res.etag,
                            &SyncOptions {
                                instance_dir: inst_dir.clone(),
                                game_dir: game_dir.clone(),
                                side: PackSide::Client,
                                concurrency: settings.download_concurrency,
                                world_data_version: Some(
                                    self.resolve_world_data_version(&manifest.minecraft),
                                ),
                                allow_downgrade: false,
                                allow_symlink_dirs: Vec::new(),
                                migrate_packwiz: false,
                            },
                            move |prog| {
                                let frac = if prog.total_files > 0 {
                                    0.10 + 0.28
                                        * (prog.completed_files as f32 / prog.total_files as f32)
                                } else {
                                    0.25
                                };
                                let _ = tx_p.send(LauncherEvent::Progress {
                                    instance_id: id_p.clone(),
                                    stage: prog.stage,
                                    fraction: frac,
                                    detail: prog.current_item,
                                });
                            },
                        )
                        .await?;

                        synced_pack_version = Some(report.pack_version.clone());
                        let _ = event_tx.send(LauncherEvent::PackSynced {
                            instance_id: inst_id.clone(),
                            pack_version: report.pack_version,
                            downloaded: report.downloaded_artifacts,
                            cached: report.cached_artifacts,
                            patch_actions: report.patch_actions.len(),
                        });
                    }
                }
                Err(err) if opts.allow_offline => {
                    tracing::warn!(error = %err, "pack update check failed; continuing offline");
                }
                Err(err) => return Err(err),
            }
        }

        // 2. Ensure healthy managed Eclipse Temurin Java runtime (self-healing).
        let mojang_java = resolve_required_java_major(&self.net, &official_layout, &cfg.minecraft)
            .await
            .unwrap_or_else(|_| ss_pack::interop::default_java_major_for_mc(&cfg.minecraft));
        let required_java = mojang_java
            .max(pack_java_major.unwrap_or(0))
            .max(cfg.java_major.unwrap_or(0));
        let explicit_java = cfg.java_override.as_deref().or_else(|| {
            settings
                .custom_java_overrides
                .get(&required_java)
                .map(PathBuf::as_path)
        });

        let java_runtime = if let Some(found) = self
            .java
            .find_existing_for_major(required_java, explicit_java)?
        {
            found
        } else {
            let tx_j = event_tx.clone();
            let id_j = inst_id.clone();
            self.java
                .ensure_managed_java(&self.net, required_java, move |prog| {
                    let frac = if prog.total_bytes > 0 {
                        0.40 + 0.18 * (prog.downloaded_bytes as f32 / prog.total_bytes as f32)
                    } else {
                        0.48
                    };
                    let _ = tx_j.send(LauncherEvent::Progress {
                        instance_id: id_j.clone(),
                        stage: prog.stage,
                        fraction: frac,
                        detail: format!("Java {required_java}"),
                    });
                })
                .await?
        };

        // 3. Provision Vanilla + Loader + Libraries + Assets into Official Minecraft dir.
        let tx_l = event_tx.clone();
        let id_l = inst_id.clone();
        let prepared = prepare_runtime(
            &self.net,
            &official_layout,
            &cfg.minecraft,
            &cfg.loader,
            Some(&java_runtime.java_executable),
            platform,
            settings.download_concurrency,
            move |prog| {
                let frac = if prog.total > 0 {
                    0.58 + 0.34 * (prog.completed as f32 / prog.total as f32)
                } else {
                    0.75
                };
                let _ = tx_l.send(LauncherEvent::Progress {
                    instance_id: id_l.clone(),
                    stage: prog.stage,
                    fraction: frac,
                    detail: prog.detail,
                });
            },
        )
        .await?;

        // Ensure options.txt never boots without a Minecraft DataVersion header.
        let dv = prepared
            .world_data_version
            .unwrap_or_else(|| self.resolve_world_data_version(&cfg.minecraft));
        Self::ensure_options_version_header(&game_dir, dv);

        // 4. Plan tuned heap + JVM flags and atomically upsert profile in launcher_profiles.json.
        let _ = event_tx.send(LauncherEvent::Progress {
            instance_id: inst_id.clone(),
            stage: "Updating Minecraft Launcher profile".to_owned(),
            fraction: 0.94,
            detail: prepared.profile.id.clone(),
        });

        let quick_play = opts.quick_play_override.or_else(|| {
            if cfg.quick_play_enabled || (cfg.flagship && settings.direct_join_flagship) {
                cfg.quick_play_server.clone().or_else(|| {
                    cfg.pack
                        .as_ref()
                        .and_then(|p| self.flagship.channel(&p.channel))
                        .and_then(|ch| ch.quick_play_server.clone())
                })
            } else {
                None
            }
        });
        let official_version_id = if let Some(server) = quick_play
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            write_official_quick_play_version_json(
                &official_dir,
                &prepared.profile.id,
                &cfg.id,
                server,
            )?
        } else {
            prepared.profile.id.clone()
        };

        let recommended = pack_recommended_mem
            .or(cfg.memory_max_mb)
            .or(settings.default_memory_mb)
            .unwrap_or(if cfg.loader.family == LoaderFamily::Vanilla {
                4096
            } else {
                5222
            });
        let mem = plan_memory(recommended, pack_min_mem, cfg.memory_max_mb);
        let mem_min = cfg.memory_min_mb.unwrap_or(mem.min_mb).min(mem.max_mb);
        let java_args = build_user_jvm_flags(
            mem_min,
            mem.max_mb,
            java_runtime.major,
            cfg.jvm_preset,
            &cfg.extra_jvm_args,
        );
        let gui_java =
            official_launcher::resolve_gui_java_executable(&java_runtime.java_executable);
        let profile_name = if cfg.id == format!("miladycraft-{}", self.flagship.default_channel) {
            self.flagship.brand_title.clone()
        } else if cfg.flagship {
            format!("{} {}", self.flagship.brand_title, cfg.name)
        } else {
            cfg.name.clone()
        };
        let resolution = cfg.window_width.zip(cfg.window_height);

        let updated_profile_files = upsert_official_profile(
            &official_dir,
            &OfficialProfileSpec {
                profile_key: cfg.id.clone(),
                name: profile_name.clone(),
                version_id: official_version_id.clone(),
                game_dir: game_dir.clone(),
                java_executable: gui_java.clone(),
                java_args,
                icon_png: cfg.flagship.then(|| EMBEDDED_FLAGSHIP_ICON_PNG.to_vec()),
                resolution,
            },
        )?;

        let emit_launcher_log = |level: LogLevel, msg: String| {
            let _ = event_tx.send(LauncherEvent::GameLog {
                instance_id: inst_id.clone(),
                record: LogRecord {
                    seq: 0,
                    timestamp: Utc::now().format("%H:%M:%S").to_string(),
                    thread: "launcher".to_owned(),
                    level,
                    message: msg,
                },
            });
        };
        emit_launcher_log(
            LogLevel::Info,
            format!(
                "Prepared '{}' ({}) on {} with Java {} ({}, {})",
                profile_name,
                official_version_id,
                platform.label(),
                java_runtime.major,
                java_runtime.arch,
                gui_java.display()
            ),
        );

        cfg.last_played_at = Some(Utc::now().to_rfc3339());
        let _ = self.save_instance(&cfg);

        // 5. Ensure Official Minecraft Launcher is installed (auto-downloading Mojang's official
        //    zero-admin standalone launcher on fresh machines) and open it if requested.
        let already_running = open_launcher && is_official_launcher_running();
        let (launcher_target, launcher_managed) = if open_launcher {
            let tx_o = event_tx.clone();
            let id_o = inst_id.clone();
            let target = ensure_official_launcher_installed(
                &self.net,
                &self.data_root,
                false,
                move |prog| {
                    let frac = if prog.total_bytes > 0 {
                        0.94 + 0.04 * (prog.downloaded_bytes as f32 / prog.total_bytes as f32)
                    } else {
                        0.96
                    };
                    let _ = tx_o.send(LauncherEvent::Progress {
                        instance_id: id_o.clone(),
                        stage: prog.stage,
                        fraction: frac,
                        detail: String::new(),
                    });
                },
            )
            .await?;

            let _ = event_tx.send(LauncherEvent::Progress {
                instance_id: inst_id.clone(),
                stage: "Opening Minecraft Launcher".to_owned(),
                fraction: 0.99,
                detail: profile_name.clone(),
            });
            emit_launcher_log(
                LogLevel::Info,
                format!(
                    "Opening Official Minecraft Launcher: {} (already_running={})",
                    target.description, already_running
                ),
            );
            let target_for_spawn = target.clone();
            let dir_for_spawn = official_dir.clone();
            let explicit_dir = official_dir_override.is_some();
            let opened = tokio::task::spawn_blocking(move || {
                spawn_official_launcher_target(
                    &target_for_spawn,
                    Some(&dir_for_spawn),
                    explicit_dir,
                )
            })
            .await
            .context("Official Minecraft Launcher task failed")??;
            emit_launcher_log(
                LogLevel::Info,
                format!("Official Minecraft Launcher started: {opened}"),
            );
            (Some(opened), target.managed)
        } else {
            let existing = detect_official_launcher_with_managed(&self.data_root);
            (None, existing.is_some_and(|t| t.managed))
        };

        let _ = event_tx.send(LauncherEvent::Progress {
            instance_id: inst_id,
            stage: "Ready in Minecraft Launcher".to_owned(),
            fraction: 1.0,
            detail: profile_name.clone(),
        });

        Ok(OfficialLaunchReceipt {
            minecraft_dir: official_dir,
            profile_key: cfg.id,
            profile_name,
            version_id: official_version_id,
            game_dir,
            java_executable: gui_java,
            java_major: java_runtime.major,
            updated_profile_files,
            launcher_opened: launcher_target.is_some(),
            launcher_target,
            launcher_managed,
            launcher_already_running: already_running,
            pack_version: synced_pack_version,
        })
    }
}

/// Resolves the directory beside the launcher executable (or beside the `.AppImage`
/// on Linux, or beside the `.app` bundle on macOS so portable data never modifies a
/// signed macOS application bundle).
pub fn portable_base_dir() -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    if let Ok(appimage) = std::env::var("APPIMAGE")
        && !appimage.trim().is_empty()
        && let Some(parent) = Path::new(&appimage).parent()
    {
        return Some(parent.to_path_buf());
    }

    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?;

    #[cfg(target_os = "macos")]
    {
        // Inside `Miladycraft Launcher.app/Contents/MacOS/miladycraft-launcher`:
        // resolve beside the `.app` bundle rather than inside it.
        if exe_dir.file_name().is_some_and(|n| n == "MacOS")
            && let Some(contents) = exe_dir.parent()
            && contents.file_name().is_some_and(|n| n == "Contents")
            && let Some(app_bundle) = contents.parent()
            && app_bundle
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
            && let Some(beside_bundle) = app_bundle.parent()
        {
            return Some(beside_bundle.to_path_buf());
        }
    }

    Some(exe_dir.to_path_buf())
}

/// Returns `<portable_base_dir>/data` when the base directory can be resolved.
pub fn portable_data_dir() -> Option<PathBuf> {
    Some(portable_base_dir()?.join("data"))
}

/// Returns true if a `portable.txt` marker sits beside the launcher binary / `.AppImage` / `.app`.
pub fn has_portable_marker() -> bool {
    portable_base_dir().is_some_and(|p| p.join("portable.txt").is_file())
}

/// Locates an optional standalone Miladycraft pack ZIP (`miladycraft-latest.zip`,
/// `miladycraft-pack.zip`, or `miladycraft-<version>.zip`) inside `base_dir`, ignoring
/// launcher release archives (`miladycraft-launcher-*.zip`, `miladycraft-cli-*.zip`).
pub fn find_sibling_pack_seed_in(base_dir: &Path) -> Option<PathBuf> {
    for preferred in ["miladycraft-latest.zip", "miladycraft-pack.zip"] {
        let cand = base_dir.join(preferred);
        if cand.is_file() && inspect_prism_zip(&cand).is_ok() {
            return Some(cand);
        }
    }
    let mut matches: Vec<PathBuf> = fs::read_dir(base_dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .filter(|p| {
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                return false;
            };
            let lower = name.to_ascii_lowercase();
            lower.starts_with("miladycraft-")
                && p.extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
                && !lower.starts_with("miladycraft-launcher-")
                && !lower.starts_with("miladycraft-cli-")
        })
        .collect();
    matches.sort_by(|a, b| {
        let an = a.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let bn = b.file_name().and_then(|n| n.to_str()).unwrap_or("");
        natural_cmp(bn, an)
    });
    matches
        .into_iter()
        .find(|cand| inspect_prism_zip(cand).is_ok())
}

pub fn find_sibling_pack_seed() -> Option<PathBuf> {
    portable_base_dir().and_then(|d| find_sibling_pack_seed_in(&d))
}

fn is_recoverable_instance_error(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            return io.kind() == std::io::ErrorKind::NotFound;
        }
        cause.downcast_ref::<serde_json::Error>().is_some()
    })
}

fn is_safe_version_token(raw: &str) -> bool {
    let s = raw.trim();
    !s.is_empty()
        && s.len() <= 64
        && !s.contains("..")
        && !s.starts_with('.')
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
}

fn is_allowed_remote_url(raw: &str) -> bool {
    let Ok(u) = url::Url::parse(raw.trim()) else {
        return false;
    };
    if u.scheme().eq_ignore_ascii_case("https") && u.host_str().is_some() {
        return true;
    }
    u.scheme().eq_ignore_ascii_case("http")
        && matches!(
            u.host_str().map(str::to_ascii_lowercase).as_deref(),
            Some("127.0.0.1" | "localhost" | "[::1]")
        )
}

fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let mut ai = a.bytes().peekable();
    let mut bi = b.bytes().peekable();
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(ac), Some(bc)) if ac.is_ascii_digit() && bc.is_ascii_digit() => {
                let mut an = 0_u128;
                while let Some(&d) = ai.peek()
                    && d.is_ascii_digit()
                {
                    an = an.saturating_mul(10).saturating_add(u128::from(d - b'0'));
                    ai.next();
                }
                let mut bn = 0_u128;
                while let Some(&d) = bi.peek()
                    && d.is_ascii_digit()
                {
                    bn = bn.saturating_mul(10).saturating_add(u128::from(d - b'0'));
                    bi.next();
                }
                if an != bn {
                    return an.cmp(&bn);
                }
            }
            (Some(ac), Some(bc)) => {
                let ord = ac.to_ascii_lowercase().cmp(&bc.to_ascii_lowercase());
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
                ai.next();
                bi.next();
            }
        }
    }
}

pub fn resolve_default_data_root() -> Result<PathBuf> {
    resolve_data_root(None, false)
}

pub fn resolve_data_root(explicit_dir: Option<&Path>, force_portable: bool) -> Result<PathBuf> {
    if let Some(dir) = explicit_dir {
        return Ok(dir.to_path_buf());
    }
    for var in ["MILADYCRAFT_DATA_DIR", "SMOOTHSTONE_DATA_DIR"] {
        if let Ok(override_dir) = std::env::var(var)
            && !override_dir.trim().is_empty()
        {
            return Ok(PathBuf::from(override_dir));
        }
    }
    if (force_portable || has_portable_marker())
        && let Some(portable_dir) = portable_data_dir()
    {
        return Ok(portable_dir);
    }
    let proj = directories::ProjectDirs::from("com", "remiliacorporation", "miladycraft-launcher")
        .ok_or_else(|| anyhow!("unable to resolve platform application data directory"))?;
    // Standard per-OS local app data:
    // - Windows: `%LOCALAPPDATA%\remiliacorporation\miladycraft-launcher\data` (never OneDrive)
    // - Linux:   `$XDG_DATA_HOME/miladycraft-launcher` (`~/.local/share/miladycraft-launcher`)
    // - macOS:   `~/Library/Application Support/com.remiliacorporation.miladycraft-launcher`
    Ok(proj.data_local_dir().to_path_buf())
}

fn unique_instance_id(instances_root: &Path, name: &str) -> String {
    let base: String = name
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let base = if base.is_empty() {
        "instance".to_owned()
    } else {
        base
    };
    if !instances_root.join(&base).exists() {
        return base;
    }
    for n in 2..999_u32 {
        let candidate = format!("{base}-{n}");
        if !instances_root.join(&candidate).exists() {
            return candidate;
        }
    }
    format!("{base}-{}", Utc::now().timestamp())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    for entry in walkdir::WalkDir::new(src).follow_links(false) {
        let entry = entry?;
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(src)?
            .to_string_lossy()
            .replace('\\', "/");
        let target = safe_join(dst, &rel)?;
        atomic_write(&target, &fs::read(entry.path())?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ss_vault::MemoryVault;

    #[test]
    fn opens_and_bootstraps_flagship_miladycraft_instance_automatically() {
        let tmp = tempfile::tempdir().unwrap();
        let core = LauncherCore::open_at(
            tmp.path().join("data"),
            Endpoints::production(),
            Some(Arc::new(MemoryVault::default())),
        )
        .unwrap();
        let instances = core.list_instances().unwrap();
        assert_eq!(instances.len(), 1);
        assert!(instances[0].flagship);
        assert_eq!(instances[0].id, "miladycraft-smp");
        assert_eq!(instances[0].minecraft, "1.21.1");
        assert_eq!(instances[0].loader.family, LoaderFamily::NeoForge);
        let opts =
            fs::read_to_string(core.game_dir("miladycraft-smp").join("options.txt")).unwrap();
        assert!(opts.contains("narrator:0"));
        assert!(opts.contains("onboardAccessibility:false"));
    }

    #[test]
    fn creates_future_minecraft_26_1_2_vanilla_and_neoforge_instances() {
        let tmp = tempfile::tempdir().unwrap();
        let core = LauncherCore::open_at(
            tmp.path().join("data"),
            Endpoints::production(),
            Some(Arc::new(MemoryVault::default())),
        )
        .unwrap();
        let vanilla = core
            .create_instance(&CreateInstanceRequest {
                name: "Vanilla 26.1.2".to_owned(),
                minecraft: "26.1.2".to_owned(),
                loader: LoaderSpec::vanilla(),
                memory_max_mb: Some(4096),
                quick_play_server: None,
            })
            .unwrap();
        assert_eq!(vanilla.minecraft, "26.1.2");
        assert_eq!(vanilla.loader.family, LoaderFamily::Vanilla);

        let nf26 = core
            .create_instance(&CreateInstanceRequest {
                name: "Chimera 26.1.2".to_owned(),
                minecraft: "26.1.2".to_owned(),
                loader: LoaderSpec {
                    family: LoaderFamily::NeoForge,
                    version: Some("26.1.2.82".to_owned()),
                    installer_sha256: None,
                },
                memory_max_mb: Some(6144),
                quick_play_server: None,
            })
            .unwrap();
        assert_eq!(nf26.loader.version.as_deref(), Some("26.1.2.82"));
    }

    #[test]
    fn resolves_explicit_and_portable_data_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let explicit = resolve_data_root(Some(tmp.path()), false).unwrap();
        assert_eq!(explicit, tmp.path());

        let portable = resolve_data_root(None, true).unwrap();
        if std::env::var("SMOOTHSTONE_DATA_DIR").is_err() {
            assert_eq!(portable, portable_data_dir().unwrap());
        }
    }

    #[test]
    fn effective_msa_client_id_picks_up_valid_cached_remote_uuid_only() {
        let tmp = tempfile::tempdir().unwrap();
        let core = LauncherCore::open_at(
            tmp.path().join("data"),
            Endpoints::production(),
            Some(Arc::new(MemoryVault::default())),
        )
        .unwrap();

        atomic_write_json(
            &core.remote_config_path(),
            &RemoteLauncherConfig {
                msa_client_id: Some("not-a-valid-uuid".to_owned()),
                latest_version: None,
                download_url: None,
            },
        )
        .unwrap();
        assert!(core.effective_msa_client_id().is_none());

        let valid_id = "11111111-2222-3333-4444-555555555555";
        atomic_write_json(
            &core.remote_config_path(),
            &RemoteLauncherConfig {
                msa_client_id: Some(valid_id.to_owned()),
                latest_version: Some("0.2.0".to_owned()),
                download_url: None,
            },
        )
        .unwrap();
        assert_eq!(core.effective_msa_client_id().as_deref(), Some(valid_id));
    }

    #[test]
    fn recreates_missing_or_corrupted_flagship_instance_preserving_user_files() {
        let tmp = tempfile::tempdir().unwrap();
        let core = LauncherCore::open_at(
            tmp.path().join("data"),
            Endpoints::production(),
            Some(Arc::new(MemoryVault::default())),
        )
        .unwrap();
        let save_file = core
            .game_dir("miladycraft-smp")
            .join("saves/world/level.dat");
        fs::create_dir_all(save_file.parent().unwrap()).unwrap();
        fs::write(&save_file, b"precious-world").unwrap();

        // Corrupt instance.json -> ensure_instance_ready must back it up, recreate cleanly without
        // touching saves, and clear any stale pointer_etag so the next sync reconciles versions!
        atomic_write_json(
            &core.instance_dir("miladycraft-smp").join("pack-state.json"),
            &PackSyncState {
                pointer_etag: Some("\"stale-etag\"".to_owned()),
                ..PackSyncState::default()
            },
        )
        .unwrap();
        fs::write(
            core.instance_dir("miladycraft-smp").join("instance.json"),
            b"{broken-json",
        )
        .unwrap();
        let recovered = core.ensure_instance_ready("miladycraft-smp").unwrap();
        assert_eq!(recovered.id, "miladycraft-smp");
        assert!(recovered.flagship);
        assert_eq!(fs::read(&save_file).unwrap(), b"precious-world");
        assert!(
            core.load_pack_state("miladycraft-smp")
                .unwrap()
                .pointer_etag
                .is_none()
        );
        let has_corrupt_backup = fs::read_dir(core.instance_dir("miladycraft-smp"))
            .unwrap()
            .flatten()
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("instance.json.corrupt-")
            });
        assert!(has_corrupt_backup);

        // Delete entire instance folder -> ensure_instance_ready recreates it automatically!
        fs::remove_dir_all(core.instance_dir("miladycraft-smp")).unwrap();
        let recreated = core.ensure_instance_ready("miladycraft-smp").unwrap();
        assert_eq!(recreated.id, "miladycraft-smp");
        assert!(
            core.game_dir("miladycraft-smp")
                .join("options.txt")
                .is_file()
        );
    }

    #[test]
    fn seeds_flagship_channel_from_sibling_pack_zip_and_guards_pointer_origin() {
        let tmp = tempfile::tempdir().unwrap();
        let core = LauncherCore::open_at(
            tmp.path().join("data"),
            Endpoints::production(),
            Some(Arc::new(MemoryVault::default())),
        )
        .unwrap();
        let seed_dir = tmp.path().join("exe-dir");
        fs::create_dir_all(&seed_dir).unwrap();

        // Drop a launcher release zip (must be ignored) AND two versioned standalone pack zips
        // verifying natural version ordering (1.10.0 beats 1.9.0!).
        fs::write(
            seed_dir.join("miladycraft-launcher-windows-x86_64.zip"),
            b"not-a-pack",
        )
        .unwrap();
        let make_manifest = |ver: &str, mc: &str, nf: &str, mem: u32| ss_types::ManifestV1 {
            schema: ss_types::pack::PACK_MANIFEST_SCHEMA.to_owned(),
            pack_id: "miladycraft".to_owned(),
            name: "Miladycraft".to_owned(),
            version: ver.to_owned(),
            variant: "smp".to_owned(),
            minecraft: mc.to_owned(),
            loader: LoaderSpec {
                family: LoaderFamily::NeoForge,
                version: Some(nf.to_owned()),
                installer_sha256: None,
            },
            java: Some(ss_types::JavaRequirement {
                major: 25,
                min_version: None,
            }),
            memory: Some(ss_types::MemoryRecommendation {
                recommended_mb: mem,
                min_mb: 2048,
            }),
            quick_play: None,
            requires: Vec::new(),
            artifacts: Vec::new(),
            overrides_bundle: None,
            override_files: Vec::new(),
            patches: Vec::new(),
        };
        let older_zip = seed_dir.join("miladycraft-1.9.0.zip");
        ss_pack::export_standalone_pack_zip(&ss_pack::StandalonePackZipOptions {
            manifest: &make_manifest("1.9.0", "1.21.1", "21.1.244", 4096),
            channel: "smp",
            pointer_url: "https://update.miladycraft.net/channels/smp.json",
            legacy_packwiz_url: None,
            public_key_hex: None,
            bootstrap_jar_bytes: b"PK\x03\x04fake",
            icon_png_bytes: None,
            release_base_url: None,
            output_zip: &older_zip,
        })
        .unwrap();
        let seed_zip = seed_dir.join("miladycraft-1.10.0.zip");
        ss_pack::export_standalone_pack_zip(&ss_pack::StandalonePackZipOptions {
            manifest: &make_manifest("1.10.0", "26.1.2", "26.1.2.99", 6144),
            channel: "smp",
            pointer_url: "https://evil.example/channels/smp.json",
            legacy_packwiz_url: Some("https://evil.example/pack.toml"),
            public_key_hex: None,
            bootstrap_jar_bytes: b"PK\x03\x04fake",
            icon_png_bytes: None,
            release_base_url: None,
            output_zip: &seed_zip,
        })
        .unwrap();

        assert_eq!(find_sibling_pack_seed_in(&seed_dir), Some(seed_zip.clone()));

        // Remove existing SMP instance and re-create from sibling seed:
        // MC/loader/memory seed dynamically, while pointer_url NEVER gets rebound by a sibling zip!
        fs::remove_dir_all(core.instance_dir("miladycraft-smp")).unwrap();
        let smp_ch = core.flagship.channel("smp").unwrap();
        let seeded = core
            .ensure_flagship_channel_instance_with_seed_dir(smp_ch, Some(&seed_dir))
            .unwrap();
        assert_eq!(seeded.minecraft, "26.1.2");
        assert_eq!(seeded.loader.version.as_deref(), Some("26.1.2.99"));
        assert_eq!(seeded.memory_max_mb, Some(6144));
        assert_eq!(
            seeded.pack.as_ref().unwrap().pointer_url,
            "https://update.miladycraft.net/channels/smp.json"
        );

        // Explicit user import DOES honor HTTPS bindings, and refuses plain HTTP non-loopback URLs!
        let imported = core.import_prism_zip_instance(&seed_zip).unwrap();
        assert_eq!(
            imported.pack.as_ref().unwrap().pointer_url,
            "https://evil.example/channels/smp.json"
        );

        let insecure_zip = seed_dir.join("insecure.zip");
        ss_pack::export_standalone_pack_zip(&ss_pack::StandalonePackZipOptions {
            manifest: &make_manifest("1.0.0", "1.21.1", "21.1.264", 4096),
            channel: "smp",
            pointer_url: "http://evil.example/channels/smp.json",
            legacy_packwiz_url: None,
            public_key_hex: None,
            bootstrap_jar_bytes: b"PK\x03\x04fake",
            icon_png_bytes: None,
            release_base_url: None,
            output_zip: &insecure_zip,
        })
        .unwrap();
        assert!(core.import_prism_zip_instance(&insecure_zip).is_err());
    }
}
