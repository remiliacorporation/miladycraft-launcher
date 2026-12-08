use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iced::widget::{Space, button, column, container, image, mouse_area, row, space, stack, text};
use iced::{Alignment, Element, Length, Size, Subscription, Task, mouse, window};
use ss_auth::{AuthDiagnostics, DeviceCodeChallenge};
use ss_core::{
    CreateInstanceRequest, EMBEDDED_FLAGSHIP_ICON_PNG, LauncherCore, LauncherEvent,
    OFFICIAL_MINECRAFT_DOWNLOAD_URL, OfficialLaunchReceipt, OfficialMinecraftProfile, PlayOptions,
    ReminetExchangeParams, ReminetHandoffReceipt, ReminetLinkStatus, RepairReport,
};
use ss_java::JavaRuntimeInfo;
use ss_launch::{CrashDiagnosis, LogLevel, LogRecord};
use ss_types::{
    AccountProfile, FlagshipChannel, GlobalSettings, InstalledModEntry, InstanceConfig,
    InstanceSummary, JvmTuningPreset, LoaderFamily, LoaderSpec, PatchLedger,
};
use tokio::sync::mpsc;

use crate::theme;
use crate::views;

pub const NORMAL_WIDTH: f32 = 480.0;
pub const NORMAL_HEIGHT: f32 = 300.0;
pub const NORMAL_MIN_WIDTH: f32 = 440.0;
pub const NORMAL_MIN_HEIGHT: f32 = 280.0;
pub const POWER_WIDTH: f32 = 960.0;
pub const POWER_HEIGHT: f32 = 600.0;
pub const POWER_MIN_WIDTH: f32 = 880.0;
pub const POWER_MIN_HEIGHT: f32 = 560.0;

pub const MAX_CONSOLE_LINES: usize = 10_000;

pub const ALL_LOADERS: [LoaderFamily; 5] = [
    LoaderFamily::Vanilla,
    LoaderFamily::NeoForge,
    LoaderFamily::Fabric,
    LoaderFamily::Quilt,
    LoaderFamily::Forge,
];

pub const ALL_JVM_PRESETS: [JvmTuningPreset; 3] = [
    JvmTuningPreset::ClientBalanced,
    JvmTuningPreset::GenerationalZgc,
    JvmTuningPreset::Standard,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Play,
    Instances,
    InstanceDetail,
    Console,
    Java,
    Accounts,
    Options,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailTab {
    Overview,
    Mods,
    VersionJava,
    Patches,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFilter {
    All,
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone)]
pub enum PendingAuthFlow {
    Browser,
    DeviceCode { challenge: DeviceCodeChallenge },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryAction {
    RetryPlay,
    PlayOffline,
    RepairPack,
    BrowseJava,
    OpenMinecraftDownload,
    BackupRepairOfficialProfiles,
    OpenAdvancedOptions,
    OpenOfficialDir,
    RevealOfficialLauncher,
    ViewLog,
}

impl RecoveryAction {
    pub const fn label(self) -> &'static str {
        match self {
            Self::RetryPlay => "Retry",
            Self::PlayOffline => "Play Offline",
            Self::RepairPack => "Repair Pack",
            Self::BrowseJava => "Browse Java",
            Self::OpenMinecraftDownload => "Download",
            Self::BackupRepairOfficialProfiles => "Backup & Repair",
            Self::OpenAdvancedOptions => "Client ID",
            Self::OpenOfficialDir => "Open .minecraft",
            Self::RevealOfficialLauncher => "Reveal Minecraft",
            Self::ViewLog => "View log",
        }
    }
}

pub struct ActiveReminetSession {
    pub auth_url: String,
    pub params: ReminetExchangeParams,
    pub tls_detected: Arc<AtomicBool>,
    pub cancel_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

#[derive(Debug, Clone)]
pub struct ProgressState {
    pub instance_id: String,
    pub stage: String,
    pub fraction: f32,
}

#[derive(Debug, Clone)]
pub struct NewInstanceDraft {
    pub open: bool,
    pub name: String,
    pub minecraft: String,
    pub loader_family: LoaderFamily,
    pub loader_version: String,
    pub memory_mb: String,
}

impl Default for NewInstanceDraft {
    fn default() -> Self {
        Self {
            open: false,
            name: String::new(),
            minecraft: "1.21.1".to_owned(),
            loader_family: LoaderFamily::Vanilla,
            loader_version: String::new(),
            memory_mb: "4096".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DetailEditorDraft {
    pub minecraft: String,
    pub loader_family: LoaderFamily,
    pub loader_version: String,
    pub java_major: String,
    pub java_override: String,
    pub jvm_preset: JvmTuningPreset,
    pub memory_max_mb: u32,
    pub extra_jvm_args: String,
    pub quick_play_server: String,
    pub quick_play_enabled: bool,
    pub window_width: String,
    pub window_height: String,
}

pub struct LauncherApp {
    pub core: Arc<LauncherCore>,
    pub icon_handle: image::Handle,
    pub win_min_icon: image::Handle,
    pub win_max_icon: image::Handle,
    pub win_close_icon: image::Handle,
    pub clock_text: String,
    pub screen: Screen,
    pub power_mode: bool,
    pub settings: GlobalSettings,
    pub system_ram_mb: u32,

    // Flagship channel & cached instance config (Options writes directly here)
    pub active_channel_id: String,
    pub flagship_config: Option<InstanceConfig>,
    pub flagship_jvm_args_input: String,
    pub options_advanced_open: bool,

    // Instances & Detail (Power Mode)
    pub instances: Vec<InstanceSummary>,
    pub selected_instance_id: Option<String>,
    pub selected_config: Option<InstanceConfig>,
    pub selected_mods: Vec<InstalledModEntry>,
    pub selected_patch_ledger: PatchLedger,
    pub detail_tab: DetailTab,
    pub mod_search: String,
    pub detail_draft: DetailEditorDraft,
    pub confirm_delete_id: Option<String>,
    pub new_instance: NewInstanceDraft,
    pub import_menu_open: bool,
    pub mojang_releases: Vec<String>,
    pub loading_releases: bool,

    // Accounts & Auth
    pub accounts: Vec<AccountProfile>,
    pub active_account_uuid: Option<String>,
    pub has_msa_client_id: bool,
    pub official_launcher_detected: Option<String>,
    pub official_profile: Option<OfficialMinecraftProfile>,
    pub installing_official_launcher: bool,
    pub dev_username_input: String,
    pub pending_auth: Option<PendingAuthFlow>,
    pub auth_cancel: Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
    pub auth_diagnostics: AuthDiagnostics,

    // RemiNET account linking
    pub reminet_status: ReminetLinkStatus,
    pub reminet_mc_username_input: String,
    pub reminet_pending: bool,
    pub reminet_auth_url: Option<String>,
    pub reminet_tls_blocked: bool,
    pub reminet_manual_open: bool,
    pub reminet_manual_input: String,
    pub reminet_manual_error: Option<String>,
    pub reminet_session: Arc<Mutex<Option<ActiveReminetSession>>>,
    pub play_after_reminet: bool,
    pub skip_reminet_gate: bool,

    // Options & Java
    pub msa_client_id_input: String,
    pub javas: Vec<JavaRuntimeInfo>,
    pub installing_java_major: Option<u32>,

    // Runtime & Console
    pub active_progress: Option<ProgressState>,
    pub running_instance_id: Option<String>,
    pub console_lines: VecDeque<LogRecord>,
    pub console_filter: LogFilter,
    pub console_search: String,
    pub console_auto_scroll: bool,
    pub last_crash: Option<CrashDiagnosis>,

    // Concise status slot (Play) / status bar (Power Mode)
    pub status_notice: Option<String>,
    pub status_error: Option<String>,
    pub recovery_actions: Vec<RecoveryAction>,
    pub last_action_instance_id: Option<String>,

    // Event bridge
    event_tx: mpsc::UnboundedSender<LauncherEvent>,
    event_rx: mpsc::UnboundedReceiver<LauncherEvent>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Tick,
    DragWindow,
    DragResizeWindow(window::Direction),
    MinimizeWindow,
    ToggleMaximizeWindow,
    CloseWindow,
    Navigate(Screen),
    SetPowerMode(bool),
    ToggleInternalChannels(bool),
    SelectFlagshipChannel(String),
    ToggleDirectJoin(bool),

    // Options — Flagship Game & Advanced (instant-apply)
    ToggleOptionsAdvanced,
    FlagshipMemoryChanged(u32),
    FlagshipMemoryAuto,
    FlagshipJvmPresetChanged(JvmTuningPreset),
    FlagshipPickJavaExe,
    FlagshipJavaPicked(Option<PathBuf>),
    FlagshipClearJavaOverride,
    FlagshipJvmArgsChanged(String),
    MsaClientIdChanged(String),
    CommitOptionsTextFields,
    OpenDataFolder,

    // Play / Sync / Stop
    PlayFlagship,
    PlayFlagshipOffline,
    PlayInstance(String),
    OfficialLaunchFinished(Result<Box<OfficialLaunchReceipt>, String>),
    OpenOfficialLauncher,
    InstallOfficialLauncher,
    OfficialLauncherInstalled(Result<String, String>),
    RemoteConfigRefreshed(bool),
    OpenAdvancedOptions,
    RunRecovery(RecoveryAction),
    StopRunningGame,
    CheckFlagshipUpdate,
    RepairFlagshipPack,
    SyncInstance(String, bool),
    RepairInstance(String),
    PlayTaskFinished(Result<(), String>),
    SyncTaskFinished(Result<String, String>),
    RepairTaskFinished(Result<RepairReport, String>),

    // Accounts
    StartBrowserLogin,
    StartDeviceCodeLogin,
    DeviceCodeStarted(Result<DeviceCodeChallenge, String>),
    AuthCompleted(Result<(AccountProfile, AuthDiagnostics), (String, AuthDiagnostics)>),
    CancelPendingAuth,
    SignOutMicrosoft,
    SwitchMicrosoftAccount,
    DevUsernameChanged(String),
    AddDevAccount,
    SetActiveAccount(String),
    RemoveAccount(String),
    CopyText(String),
    OpenUrl(String),

    // RemiNET Linking
    ReminetUsernameChanged(String),
    StartReminetLogin(bool),
    LinkReminetAndPlay,
    SkipReminetAndPlay,
    ToggleReminetManualPaste,
    ReminetManualInputChanged(String),
    SubmitReminetManualCallback,
    CancelReminetLogin,
    ClearReminetHandoff,
    ReminetCompleted(Result<ReminetHandoffReceipt, String>),

    // Instances (Power Mode)
    ToggleImportMenu,
    OpenNewInstanceModal,
    CloseNewInstanceModal,
    NewInstanceNameChanged(String),
    NewInstanceMcChanged(String),
    NewInstanceLoaderChanged(LoaderFamily),
    NewInstanceLoaderVerChanged(String),
    NewInstanceMemoryChanged(String),
    FetchMojangReleases,
    MojangReleasesLoaded(Result<Vec<String>, String>),
    CreateNewInstanceSubmit,
    OpenInstanceDetail(String),
    SelectDetailTab(DetailTab),
    RequestDeleteInstance(String),
    CancelDeleteInstance,
    ConfirmDeleteInstance(String),
    OpenInstanceFolder(String),
    ImportPrismZip,
    ImportMrpack,
    ImportPackwizDir,
    ImportFinished(Result<Box<InstanceConfig>, String>),

    // Mods & Detail editor (Power Mode)
    ModSearchChanged(String),
    ToggleMod(String),
    RemoveMod(String),
    AddLocalModJar,
    AddLocalModFinished(Result<String, String>),
    DetailMcChanged(String),
    DetailLoaderFamilyChanged(LoaderFamily),
    DetailLoaderVerChanged(String),
    DetailJavaMajorChanged(String),
    DetailJavaOverrideChanged(String),
    DetailJvmPresetChanged(JvmTuningPreset),
    DetailPickJavaExe,
    DetailJavaPicked(Option<PathBuf>),
    DetailMemorySliderChanged(u32),
    DetailJvmArgsChanged(String),
    DetailQuickPlayChanged(String),
    DetailQuickPlayToggle(bool),
    DetailWinWidthChanged(String),
    DetailWinHeightChanged(String),
    SaveInstanceDetail,

    // Console
    SetLogFilter(LogFilter),
    ConsoleSearchChanged(String),
    ToggleAutoScroll(bool),
    CopyConsoleLog,
    CopyAuthDiagnostics,
    ClearConsole,
    OpenCrashReport(PathBuf),

    // Java (Power Mode)
    RefreshJavas,
    InstallManagedJava(u32),
    JavaInstalled(Result<JavaRuntimeInfo, String>),

    // Background refresh
    RefreshedSummaries(Result<Vec<InstanceSummary>, String>),
}

impl LauncherApp {
    pub fn boot(core: Arc<LauncherCore>, initial_power_mode: bool) -> (Self, Task<Message>) {
        let mut settings = core.load_settings().unwrap_or_default();
        let power_mode = initial_power_mode || settings.power_mode;

        let mut active_channel_id = settings
            .active_channel
            .clone()
            .unwrap_or_else(|| core.flagship.default_channel.clone());
        let saved_is_internal = core
            .flagship
            .channel(&active_channel_id)
            .is_some_and(|ch| ch.internal);
        if (!settings.show_internal_channels && saved_is_internal)
            || core.flagship.channel(&active_channel_id).is_none()
        {
            active_channel_id = core.flagship.default_channel.clone();
            settings.active_channel = Some(active_channel_id.clone());
        }

        let flagship_id = format!("miladycraft-{active_channel_id}");
        let flagship_config = core.load_instance(&flagship_id).ok();
        let flagship_jvm_args_input = flagship_config
            .as_ref()
            .map(|c| c.extra_jvm_args.join(" "))
            .unwrap_or_default();

        let accounts_file = core.auth.load_accounts().unwrap_or_default();
        let has_msa_client_id = core.effective_msa_client_id().is_some();
        let official_launcher_detected =
            ss_core::detect_official_launcher_with_managed(&core.data_root).map(|t| t.description);
        let official_profile = core.detected_official_profile();
        let reminet_status = core.reminet_status(&flagship_id);
        let javas = core.list_all_javas().unwrap_or_default();
        let msa_client_id_input = settings.msa_client_id.clone().unwrap_or_default();
        let system_ram_mb = ss_java::system_total_memory_mb();

        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let icon_handle = decode_rgba_handle(EMBEDDED_FLAGSHIP_ICON_PNG);
        let (win_min_icon, win_max_icon, win_close_icon) = build_window_icon_handles();
        let clock_text = theme::format_remilianet_clock();

        let app = Self {
            core: Arc::clone(&core),
            icon_handle,
            win_min_icon,
            win_max_icon,
            win_close_icon,
            clock_text,
            screen: Screen::Play,
            power_mode,
            settings,
            system_ram_mb,
            active_channel_id,
            flagship_config,
            flagship_jvm_args_input,
            options_advanced_open: false,
            instances: Vec::new(),
            selected_instance_id: None,
            selected_config: None,
            selected_mods: Vec::new(),
            selected_patch_ledger: PatchLedger::default(),
            detail_tab: DetailTab::Overview,
            mod_search: String::new(),
            detail_draft: DetailEditorDraft::default(),
            confirm_delete_id: None,
            new_instance: NewInstanceDraft::default(),
            import_menu_open: false,
            mojang_releases: vec![
                "1.21.4".to_owned(),
                "1.21.1".to_owned(),
                "1.20.4".to_owned(),
                "1.20.1".to_owned(),
            ],
            loading_releases: false,
            accounts: accounts_file.accounts,
            active_account_uuid: accounts_file.active_uuid,
            has_msa_client_id,
            official_launcher_detected,
            official_profile,
            installing_official_launcher: false,
            dev_username_input: String::new(),
            pending_auth: None,
            auth_cancel: Arc::new(Mutex::new(None)),
            auth_diagnostics: AuthDiagnostics::default(),
            reminet_status,
            reminet_mc_username_input: String::new(),
            reminet_pending: false,
            reminet_auth_url: None,
            reminet_tls_blocked: false,
            reminet_manual_open: false,
            reminet_manual_input: String::new(),
            reminet_manual_error: None,
            reminet_session: Arc::new(Mutex::new(None)),
            play_after_reminet: false,
            skip_reminet_gate: false,
            msa_client_id_input,
            javas,
            installing_java_major: None,
            active_progress: None,
            running_instance_id: None,
            console_lines: VecDeque::with_capacity(1024),
            console_filter: LogFilter::All,
            console_search: String::new(),
            console_auto_scroll: true,
            last_crash: None,
            status_notice: None,
            status_error: None,
            recovery_actions: Vec::new(),
            last_action_instance_id: None,
            event_tx,
            event_rx,
        };

        let core_summaries = Arc::clone(&core);
        let refresh_task = Task::perform(
            async move {
                core_summaries
                    .list_instance_summaries()
                    .await
                    .map_err(|e| format!("{e:#}"))
            },
            Message::RefreshedSummaries,
        );
        let remote_cfg_task = Task::perform(
            async move {
                let _ = core.refresh_remote_config().await;
                core.effective_msa_client_id().is_some()
            },
            Message::RemoteConfigRefreshed,
        );
        (app, Task::batch([refresh_task, remote_cfg_task]))
    }

    pub fn title(&self) -> String {
        self.core.flagship.app_name.clone()
    }

    #[allow(clippy::unused_self)]
    pub fn theme(&self) -> iced::Theme {
        theme::app_theme()
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let interval = if self.active_progress.is_some()
            || self.running_instance_id.is_some()
            || self.reminet_pending
            || self.screen == Screen::Console
        {
            Duration::from_millis(100)
        } else {
            Duration::from_secs(10)
        };
        iced::time::every(interval).map(|_| Message::Tick)
    }

    pub fn active_display_username(&self) -> Option<&str> {
        self.active_account()
            .map(|a| a.username.as_str())
            .or_else(|| self.official_profile.as_ref().map(|p| p.username.as_str()))
    }

    fn refresh_account_and_reminet_state(&mut self) {
        self.official_launcher_detected =
            ss_core::detect_official_launcher_with_managed(&self.core.data_root)
                .map(|t| t.description);
        self.official_profile = self.core.detected_official_profile();
        let fid = self.flagship_instance_id();
        self.reminet_status = self.core.reminet_status(&fid);
    }

    fn set_error_with_recovery(&mut self, err: String) {
        let target_id = self
            .last_action_instance_id
            .clone()
            .unwrap_or_else(|| self.flagship_instance_id());
        let has_synced_pack = self
            .core
            .load_pack_state(&target_id)
            .is_ok_and(|s| s.applied_pack_version.is_some());
        self.recovery_actions = classify_recovery_actions(&err, has_synced_pack);
        if self.console_lines.len() >= MAX_CONSOLE_LINES {
            self.console_lines.pop_front();
        }
        self.console_lines.push_back(LogRecord {
            seq: 0,
            timestamp: chrono::Local::now().format("%H:%M:%S").to_string(),
            thread: "launcher".to_owned(),
            level: ss_launch::LogLevel::Error,
            message: err.clone(),
        });
        tracing::error!(error = %err, "launcher action failed");
        self.status_error = Some(err);
    }

    fn clear_error(&mut self) {
        self.status_error = None;
        self.recovery_actions.clear();
    }

    fn cancel_reminet_listener(&self) {
        if let Ok(mut guard) = self.reminet_session.lock()
            && let Some(mut sess) = guard.take()
            && let Some(tx) = sess.cancel_tx.take()
        {
            let _ = tx.send(());
        }
    }

    pub fn active_account(&self) -> Option<&AccountProfile> {
        self.active_account_uuid
            .as_deref()
            .and_then(|id| self.accounts.iter().find(|a| a.uuid == id))
            .or_else(|| self.accounts.first())
    }

    pub fn active_flagship_channel(&self) -> Option<&FlagshipChannel> {
        self.core
            .flagship
            .channel(&self.active_channel_id)
            .or_else(|| self.core.flagship.default_channel_spec())
    }

    pub fn is_internal_channel_active(&self) -> bool {
        self.active_flagship_channel().is_some_and(|ch| ch.internal)
    }

    pub fn flagship_instance_id(&self) -> String {
        format!("miladycraft-{}", self.active_channel_id)
    }

    pub fn active_flagship_summary(&self) -> Option<&InstanceSummary> {
        let id = self.flagship_instance_id();
        self.instances.iter().find(|i| i.id == id)
    }

    /// Returns the exact clamped heap (`-Xmx`) `plan_memory` will launch with.
    pub fn effective_flagship_memory_mb(&self) -> u32 {
        let recommended = self
            .active_flagship_channel()
            .map_or(5222, |ch| ch.recommended_memory_mb);
        let override_mb = self.flagship_config.as_ref().and_then(|c| c.memory_max_mb);
        ss_java::clamp_memory_mb(recommended, 2048, override_mb, self.system_ram_mb)
    }

    fn refresh_summaries_task(&self) -> Task<Message> {
        let core = Arc::clone(&self.core);
        Task::perform(
            async move {
                core.list_instance_summaries()
                    .await
                    .map_err(|e| format!("{e:#}"))
            },
            Message::RefreshedSummaries,
        )
    }

    fn reload_accounts(&mut self) {
        if let Ok(file) = self.core.auth.load_accounts() {
            self.accounts = file.accounts;
            self.active_account_uuid = file.active_uuid;
        }
    }

    fn reload_flagship_config(&mut self) {
        let id = self.flagship_instance_id();
        if let Ok(cfg) = self.core.load_instance(&id) {
            self.flagship_jvm_args_input = cfg.extra_jvm_args.join(" ");
            self.flagship_config = Some(cfg);
        }
    }

    fn ensure_flagship_config_mut(&mut self) -> Option<&mut InstanceConfig> {
        if self.flagship_config.is_none() {
            if let Some(ch) = self.active_flagship_channel().cloned() {
                let _ = self.core.ensure_flagship_channel_instance(&ch);
            }
            self.reload_flagship_config();
        }
        self.flagship_config.as_mut()
    }

    fn save_flagship_config(&mut self) {
        if let Some(cfg) = &self.flagship_config
            && let Err(err) = self.core.save_instance(cfg)
        {
            self.status_error = Some(format!("{err:#}"));
        }
    }

    fn persist_options_text_fields(&mut self) {
        let trimmed_msa = self.msa_client_id_input.trim();
        let new_msa = (!trimmed_msa.is_empty()).then(|| trimmed_msa.to_owned());
        if self.settings.msa_client_id != new_msa {
            self.settings.msa_client_id = new_msa;
            let _ = self.core.save_settings(&self.settings);
            self.has_msa_client_id = self.core.effective_msa_client_id().is_some();
        }

        let parsed_args: Vec<String> = self
            .flagship_jvm_args_input
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let changed = self
            .flagship_config
            .as_ref()
            .is_some_and(|c| c.extra_jvm_args != parsed_args);
        if changed && let Some(cfg) = self.ensure_flagship_config_mut() {
            cfg.extra_jvm_args = parsed_args;
            self.save_flagship_config();
        }
    }

    fn load_selected_instance(&mut self, id: &str) {
        self.confirm_delete_id = None;
        match self.core.load_instance(id) {
            Ok(cfg) => {
                self.detail_draft = DetailEditorDraft {
                    minecraft: cfg.minecraft.clone(),
                    loader_family: cfg.loader.family,
                    loader_version: cfg.loader.version.clone().unwrap_or_default(),
                    java_major: cfg.java_major.map(|m| m.to_string()).unwrap_or_default(),
                    java_override: cfg
                        .java_override
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default(),
                    jvm_preset: cfg.jvm_preset,
                    memory_max_mb: cfg.memory_max_mb.unwrap_or(5222),
                    extra_jvm_args: cfg.extra_jvm_args.join(" "),
                    quick_play_server: cfg.quick_play_server.clone().unwrap_or_default(),
                    quick_play_enabled: cfg.quick_play_enabled,
                    window_width: cfg.window_width.map(|v| v.to_string()).unwrap_or_default(),
                    window_height: cfg.window_height.map(|v| v.to_string()).unwrap_or_default(),
                };
                self.selected_instance_id = Some(id.to_owned());
                self.selected_config = Some(cfg);
                self.selected_mods = self.core.list_instance_mods(id).unwrap_or_default();
                self.selected_patch_ledger = self.core.load_patch_ledger(id).unwrap_or_default();
            }
            Err(err) => {
                self.status_error = Some(format!("{err:#}"));
            }
        }
    }

    fn cancel_auth_listener(&mut self) {
        if let Ok(mut guard) = self.auth_cancel.lock()
            && let Some(tx) = guard.take()
        {
            let _ = tx.send(());
        }
    }

    fn drain_launcher_events(&mut self) -> bool {
        let mut need_refresh = false;
        let mut logs_drained = 0_usize;
        while let Ok(ev) = self.event_rx.try_recv() {
            match ev {
                LauncherEvent::Progress {
                    instance_id,
                    stage,
                    fraction,
                    ..
                } => {
                    // Never resurrect active_progress from stale buffered events after task finish.
                    if self.active_progress.is_some() {
                        self.active_progress = Some(ProgressState {
                            instance_id,
                            stage,
                            fraction,
                        });
                    }
                }
                LauncherEvent::PackSynced { pack_version, .. } => {
                    self.status_error = None;
                    self.status_notice = Some(format!("Updated to {pack_version}"));
                    need_refresh = true;
                }
                LauncherEvent::GameStarted { instance_id, .. } => {
                    self.active_progress = None;
                    self.running_instance_id = Some(instance_id);
                    self.last_crash = None;
                    self.status_error = None;
                    self.status_notice = None;
                    need_refresh = true;
                }
                LauncherEvent::GameLog { record, .. } => {
                    if self.console_lines.len() >= MAX_CONSOLE_LINES {
                        self.console_lines.pop_front();
                    }
                    self.console_lines.push_back(record);
                    logs_drained += 1;
                    if logs_drained >= 400 {
                        break;
                    }
                }
                LauncherEvent::GameExited { diagnosis, .. } => {
                    self.running_instance_id = None;
                    self.active_progress = None;
                    if let Some(diag) = diagnosis {
                        self.status_error = Some(diag.summary.clone());
                        self.last_crash = Some(diag);
                        if self.power_mode {
                            self.screen = Screen::Console;
                        }
                    } else {
                        self.status_notice = None;
                    }
                    need_refresh = true;
                }
                LauncherEvent::Error { message, .. } => {
                    self.active_progress = None;
                    self.status_error = Some(message);
                }
            }
        }
        need_refresh
    }

    fn finish_progress_task(&mut self) {
        self.active_progress = None;
        let _ = self.drain_launcher_events();
        self.active_progress = None;
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Tick => {
                self.clock_text = theme::format_remilianet_clock();
                let need_refresh = self.drain_launcher_events();
                if self.reminet_pending
                    && let Ok(guard) = self.reminet_session.lock()
                    && let Some(sess) = guard.as_ref()
                {
                    if self.reminet_auth_url.is_none() {
                        self.reminet_auth_url = Some(sess.auth_url.clone());
                    }
                    if sess.tls_detected.load(Ordering::Relaxed) && !self.reminet_tls_blocked {
                        self.reminet_tls_blocked = true;
                        self.reminet_manual_open = true;
                    }
                }
                if need_refresh {
                    self.refresh_account_and_reminet_state();
                    self.reload_flagship_config();
                    if let Some(id) = self.selected_instance_id.clone() {
                        self.load_selected_instance(&id);
                    }
                    return self.refresh_summaries_task();
                }
                Task::none()
            }

            Message::DragWindow => {
                window::latest().then(|opt_id| opt_id.map_or_else(Task::none, window::drag))
            }

            Message::DragResizeWindow(dir) => window::latest().then(move |opt_id| {
                opt_id.map_or_else(Task::none, |id| window::drag_resize(id, dir))
            }),

            Message::MinimizeWindow => window::latest()
                .then(|opt_id| opt_id.map_or_else(Task::none, |id| window::minimize(id, true))),

            Message::ToggleMaximizeWindow => window::latest()
                .then(|opt_id| opt_id.map_or_else(Task::none, window::toggle_maximize)),

            Message::CloseWindow => {
                if self.screen == Screen::Options {
                    self.persist_options_text_fields();
                }
                window::latest().then(|opt_id| opt_id.map_or_else(Task::none, window::close))
            }

            Message::Navigate(screen) => {
                if self.screen == Screen::Options && screen != Screen::Options {
                    self.persist_options_text_fields();
                }
                self.screen = screen;
                self.confirm_delete_id = None;
                self.import_menu_open = false;
                if matches!(screen, Screen::Instances) {
                    return self.refresh_summaries_task();
                }
                if matches!(screen, Screen::Java | Screen::Options) {
                    self.javas = self.core.list_all_javas().unwrap_or_default();
                }
                if matches!(screen, Screen::Accounts | Screen::Play) {
                    self.refresh_account_and_reminet_state();
                }
                if matches!(screen, Screen::Options) {
                    self.reload_flagship_config();
                }
                Task::none()
            }

            Message::SetPowerMode(enabled) => {
                if self.screen == Screen::Options {
                    self.persist_options_text_fields();
                }
                self.power_mode = enabled;
                self.settings.power_mode = enabled;
                let _ = self.core.save_settings(&self.settings);
                if !enabled
                    && matches!(
                        self.screen,
                        Screen::Instances | Screen::InstanceDetail | Screen::Java
                    )
                {
                    self.screen = Screen::Play;
                }
                let resize_task = window::latest().then(move |opt_id| {
                    let Some(id) = opt_id else {
                        return Task::none();
                    };
                    if enabled {
                        Task::batch([
                            window::set_resizable(id, true),
                            window::set_min_size(
                                id,
                                Some(Size::new(POWER_MIN_WIDTH, POWER_MIN_HEIGHT)),
                            ),
                            window::resize(id, Size::new(POWER_WIDTH, POWER_HEIGHT)),
                        ])
                    } else {
                        Task::batch([
                            window::set_resizable(id, true),
                            window::set_min_size(
                                id,
                                Some(Size::new(NORMAL_MIN_WIDTH, NORMAL_MIN_HEIGHT)),
                            ),
                            window::resize(id, Size::new(NORMAL_WIDTH, NORMAL_HEIGHT)),
                        ])
                    }
                });
                Task::batch([resize_task, self.refresh_summaries_task()])
            }

            Message::ToggleInternalChannels(enabled) => {
                self.settings.show_internal_channels = enabled;
                if !enabled && self.is_internal_channel_active() {
                    let default_ch = self.core.flagship.default_channel.clone();
                    self.active_channel_id = default_ch.clone();
                    self.settings.active_channel = Some(default_ch);
                    self.reload_flagship_config();
                }
                let _ = self.core.save_settings(&self.settings);
                self.refresh_summaries_task()
            }

            Message::SelectFlagshipChannel(ch_id) => {
                if let Some(ch) = self.core.flagship.channel(&ch_id).cloned() {
                    match self.core.ensure_flagship_channel_instance(&ch) {
                        Ok(_) => {
                            self.active_channel_id = ch_id.clone();
                            self.settings.active_channel = Some(ch_id);
                            let _ = self.core.save_settings(&self.settings);
                            self.reload_flagship_config();
                            self.status_error = None;
                            self.status_notice = None;
                            return self.refresh_summaries_task();
                        }
                        Err(e) => {
                            self.status_error = Some(format!("{e:#}"));
                        }
                    }
                }
                Task::none()
            }

            Message::ToggleDirectJoin(enabled) => {
                self.settings.direct_join_flagship = enabled;
                let _ = self.core.save_settings(&self.settings);
                Task::none()
            }

            Message::ToggleOptionsAdvanced => {
                self.options_advanced_open = !self.options_advanced_open;
                Task::none()
            }

            Message::FlagshipMemoryChanged(mb) => {
                if let Some(cfg) = self.ensure_flagship_config_mut() {
                    cfg.memory_max_mb = Some(mb);
                    self.save_flagship_config();
                }
                Task::none()
            }

            Message::FlagshipMemoryAuto => {
                if let Some(cfg) = self.ensure_flagship_config_mut() {
                    cfg.memory_max_mb = None;
                    self.save_flagship_config();
                }
                Task::none()
            }

            Message::FlagshipJvmPresetChanged(preset) => {
                if let Some(cfg) = self.ensure_flagship_config_mut() {
                    cfg.jvm_preset = preset;
                    self.save_flagship_config();
                }
                Task::none()
            }

            Message::FlagshipPickJavaExe => Task::perform(
                async {
                    rfd::AsyncFileDialog::new()
                        .pick_file()
                        .await
                        .map(|h| h.path().to_path_buf())
                },
                Message::FlagshipJavaPicked,
            ),

            Message::FlagshipJavaPicked(opt) => {
                if let Some(path) = opt
                    && let Some(cfg) = self.ensure_flagship_config_mut()
                {
                    cfg.java_override = Some(path);
                    self.save_flagship_config();
                }
                Task::none()
            }

            Message::FlagshipClearJavaOverride => {
                if let Some(cfg) = self.ensure_flagship_config_mut() {
                    cfg.java_override = None;
                    self.save_flagship_config();
                }
                Task::none()
            }

            Message::FlagshipJvmArgsChanged(v) => {
                self.flagship_jvm_args_input = v;
                Task::none()
            }

            Message::MsaClientIdChanged(v) => {
                self.msa_client_id_input = v;
                Task::none()
            }

            Message::CommitOptionsTextFields => {
                self.persist_options_text_fields();
                Task::none()
            }

            Message::OpenDataFolder => {
                if let Err(e) = crate::open_ext::open_target(&self.core.data_root) {
                    self.status_error = Some(format!("{e}"));
                }
                Task::none()
            }

            // Play / Sync / Stop
            Message::PlayFlagship => {
                let id = self.flagship_instance_id();
                if let Some(ch) = self.active_flagship_channel().cloned()
                    && let Err(e) = self.core.ensure_flagship_channel_instance(&ch)
                {
                    self.set_error_with_recovery(format!("{e:#}"));
                    return Task::none();
                }
                self.update(Message::PlayInstance(id))
            }

            Message::PlayFlagshipOffline => {
                if self.running_instance_id.is_some() || self.active_progress.is_some() {
                    return Task::none();
                }
                let instance_id = self.flagship_instance_id();
                self.last_action_instance_id = Some(instance_id.clone());
                self.clear_error();
                self.status_notice = None;
                self.last_crash = None;
                self.console_lines.clear();
                let offline_opts = PlayOptions {
                    skip_pack_update: true,
                    allow_offline: true,
                    ..PlayOptions::default()
                };
                if self.active_account().is_none() && !self.has_msa_client_id {
                    self.active_progress = Some(ProgressState {
                        instance_id: instance_id.clone(),
                        stage: "Preparing offline".to_owned(),
                        fraction: 0.05,
                    });
                    let core = Arc::clone(&self.core);
                    let tx = self.event_tx.clone();
                    return Task::perform(
                        async move {
                            core.launch_via_official_launcher(
                                &instance_id,
                                offline_opts,
                                None,
                                true,
                                tx,
                            )
                            .await
                            .map(Box::new)
                            .map_err(|e| format!("{e:#}"))
                        },
                        Message::OfficialLaunchFinished,
                    );
                }
                self.active_progress = Some(ProgressState {
                    instance_id: instance_id.clone(),
                    stage: "Starting offline".to_owned(),
                    fraction: 0.05,
                });
                let core = Arc::clone(&self.core);
                let tx = self.event_tx.clone();
                Task::perform(
                    async move {
                        core.play_instance(&instance_id, offline_opts, tx)
                            .await
                            .map_err(|e| format!("{e:#}"))
                    },
                    Message::PlayTaskFinished,
                )
            }

            Message::PlayInstance(instance_id) => {
                if self.running_instance_id.is_some() || self.active_progress.is_some() {
                    return Task::none();
                }
                self.last_action_instance_id = Some(instance_id.clone());
                self.clear_error();
                self.status_notice = None;
                self.last_crash = None;
                self.console_lines.clear();

                // Until an approved Microsoft Entra Client ID is configured (or a local account is active),
                // hand off seamlessly to the Official Minecraft Launcher for genuine Mojang authentication.
                if self.active_account().is_none() && !self.has_msa_client_id {
                    self.active_progress = Some(ProgressState {
                        instance_id: instance_id.clone(),
                        stage: "Preparing".to_owned(),
                        fraction: 0.02,
                    });
                    let core = Arc::clone(&self.core);
                    let tx = self.event_tx.clone();
                    return Task::perform(
                        async move {
                            core.launch_via_official_launcher(
                                &instance_id,
                                PlayOptions::default(),
                                None,
                                true,
                                tx,
                            )
                            .await
                            .map(Box::new)
                            .map_err(|e| format!("{e:#}"))
                        },
                        Message::OfficialLaunchFinished,
                    );
                }

                self.active_progress = Some(ProgressState {
                    instance_id: instance_id.clone(),
                    stage: "Starting".to_owned(),
                    fraction: 0.02,
                });
                let core = Arc::clone(&self.core);
                let tx = self.event_tx.clone();
                Task::perform(
                    async move {
                        core.play_instance(&instance_id, PlayOptions::default(), tx)
                            .await
                            .map_err(|e| format!("{e:#}"))
                    },
                    Message::PlayTaskFinished,
                )
            }

            Message::OfficialLaunchFinished(res) => {
                self.finish_progress_task();
                self.refresh_account_and_reminet_state();
                match res {
                    Ok(receipt) => {
                        self.clear_error();
                        self.status_notice = Some(if receipt.launcher_already_running {
                            "Restart Minecraft Launcher to load updated profile".to_owned()
                        } else if receipt.launcher_opened {
                            "Opened Minecraft Launcher — press Play".to_owned()
                        } else {
                            "Profile ready in Minecraft Launcher".to_owned()
                        });
                    }
                    Err(err) => {
                        self.set_error_with_recovery(err);
                    }
                }
                self.javas = self.core.list_all_javas().unwrap_or_default();
                self.reload_flagship_config();
                if let Some(id) = self.selected_instance_id.clone() {
                    self.load_selected_instance(&id);
                }
                self.refresh_summaries_task()
            }

            Message::OpenOfficialLauncher => {
                self.clear_error();
                let mc_dir = ss_core::official_minecraft_dir().ok();
                match ss_core::spawn_official_launcher_with_managed(
                    &self.core.data_root,
                    mc_dir.as_deref(),
                ) {
                    Ok(_) => {
                        self.refresh_account_and_reminet_state();
                        self.status_notice = Some("Opened Minecraft Launcher".to_owned());
                    }
                    Err(e) => {
                        self.set_error_with_recovery(format!("{e:#}"));
                    }
                }
                Task::none()
            }

            Message::InstallOfficialLauncher => {
                if self.installing_official_launcher || self.active_progress.is_some() {
                    return Task::none();
                }
                self.clear_error();
                self.status_notice = None;
                self.installing_official_launcher = true;
                self.active_progress = Some(ProgressState {
                    instance_id: "official-launcher".to_owned(),
                    stage: "Downloading Minecraft Launcher".to_owned(),
                    fraction: 0.05,
                });
                let core = Arc::clone(&self.core);
                let tx = self.event_tx.clone();
                Task::perform(
                    async move {
                        core.ensure_official_launcher(false, tx)
                            .await
                            .map(|t| t.description)
                            .map_err(|e| format!("{e:#}"))
                    },
                    Message::OfficialLauncherInstalled,
                )
            }

            Message::OfficialLauncherInstalled(res) => {
                self.installing_official_launcher = false;
                self.finish_progress_task();
                match res {
                    Ok(desc) => {
                        self.official_launcher_detected = Some(desc);
                        self.clear_error();
                        self.status_notice = Some("Minecraft Launcher ready".to_owned());
                    }
                    Err(err) => {
                        self.set_error_with_recovery(err);
                    }
                }
                Task::none()
            }

            Message::RemoteConfigRefreshed(has_cid) => {
                self.has_msa_client_id = has_cid;
                Task::none()
            }

            Message::OpenAdvancedOptions => {
                self.options_advanced_open = true;
                self.screen = Screen::Options;
                self.reload_flagship_config();
                Task::none()
            }

            Message::RunRecovery(action) => match action {
                RecoveryAction::RetryPlay => self.update(Message::PlayFlagship),
                RecoveryAction::PlayOffline => self.update(Message::PlayFlagshipOffline),
                RecoveryAction::RepairPack => {
                    let target = self
                        .last_action_instance_id
                        .clone()
                        .unwrap_or_else(|| self.flagship_instance_id());
                    self.update(Message::RepairInstance(target))
                }
                RecoveryAction::BrowseJava => {
                    self.options_advanced_open = true;
                    self.screen = Screen::Options;
                    self.reload_flagship_config();
                    self.update(Message::FlagshipPickJavaExe)
                }
                RecoveryAction::OpenMinecraftDownload => {
                    let _ = crate::open_ext::open_target(OFFICIAL_MINECRAFT_DOWNLOAD_URL);
                    Task::none()
                }
                RecoveryAction::BackupRepairOfficialProfiles => {
                    match ss_core::official_minecraft_dir()
                        .and_then(|d| ss_core::backup_and_reset_official_profiles(&d))
                    {
                        Ok(_) => {
                            self.clear_error();
                            self.status_notice =
                                Some("Backed up and repaired launcher_profiles.json".to_owned());
                        }
                        Err(e) => self.set_error_with_recovery(format!("{e:#}")),
                    }
                    Task::none()
                }
                RecoveryAction::OpenAdvancedOptions => self.update(Message::OpenAdvancedOptions),
                RecoveryAction::OpenOfficialDir => {
                    if let Ok(dir) = ss_core::official_minecraft_dir() {
                        let _ = crate::open_ext::open_target(dir);
                    }
                    Task::none()
                }
                RecoveryAction::RevealOfficialLauncher => {
                    if let Err(e) =
                        ss_core::reveal_official_launcher_in_file_manager(&self.core.data_root)
                    {
                        self.set_error_with_recovery(format!("{e:#}"));
                    }
                    Task::none()
                }
                RecoveryAction::ViewLog => self.update(Message::Navigate(Screen::Console)),
            },

            Message::PlayTaskFinished(res) => {
                match res {
                    Ok(()) => {
                        let _ = self.drain_launcher_events();
                    }
                    Err(err) => {
                        self.finish_progress_task();
                        self.set_error_with_recovery(err);
                    }
                }
                self.refresh_summaries_task()
            }

            Message::StopRunningGame => {
                if let Some(id) = self.running_instance_id.clone() {
                    let core = Arc::clone(&self.core);
                    self.status_notice = Some("Stopping".to_owned());
                    return Task::perform(
                        async move {
                            core.stop_instance(&id).await;
                            Ok(())
                        },
                        Message::PlayTaskFinished,
                    );
                }
                Task::none()
            }

            Message::CheckFlagshipUpdate => {
                let id = self.flagship_instance_id();
                self.update(Message::SyncInstance(id, true))
            }

            Message::RepairFlagshipPack => {
                let id = self.flagship_instance_id();
                self.update(Message::RepairInstance(id))
            }

            Message::SyncInstance(instance_id, force) => {
                if self.active_progress.is_some() || self.running_instance_id.is_some() {
                    return Task::none();
                }
                self.last_action_instance_id = Some(instance_id.clone());
                self.status_error = None;
                self.status_notice = None;
                self.active_progress = Some(ProgressState {
                    instance_id: instance_id.clone(),
                    stage: "Checking updates".to_owned(),
                    fraction: 0.05,
                });
                let core = Arc::clone(&self.core);
                let tx = self.event_tx.clone();
                Task::perform(
                    async move {
                        core.sync_instance_pack(&instance_id, force, tx)
                            .await
                            .map_err(|e| format!("{e:#}"))
                    },
                    Message::SyncTaskFinished,
                )
            }

            Message::RepairInstance(instance_id) => {
                if self.active_progress.is_some() || self.running_instance_id.is_some() {
                    return Task::none();
                }
                self.last_action_instance_id = Some(instance_id.clone());
                self.clear_error();
                self.status_notice = None;
                self.active_progress = Some(ProgressState {
                    instance_id: instance_id.clone(),
                    stage: "Verifying pack files".to_owned(),
                    fraction: 0.05,
                });
                let core = Arc::clone(&self.core);
                let tx = self.event_tx.clone();
                Task::perform(
                    async move {
                        core.repair_instance_pack(&instance_id, tx)
                            .await
                            .map_err(|e| format!("{e:#}"))
                    },
                    Message::RepairTaskFinished,
                )
            }

            Message::SyncTaskFinished(res) => {
                self.finish_progress_task();
                match res {
                    Ok(ver) => {
                        self.clear_error();
                        if self.status_notice.is_none() {
                            self.status_notice = Some(if ver == "up to date" {
                                "Up to date".to_owned()
                            } else {
                                format!("Updated to {ver}")
                            });
                        }
                    }
                    Err(err) => {
                        self.set_error_with_recovery(err);
                    }
                }
                self.reload_flagship_config();
                if let Some(id) = self.selected_instance_id.clone() {
                    self.load_selected_instance(&id);
                }
                self.refresh_summaries_task()
            }

            Message::RepairTaskFinished(res) => {
                self.finish_progress_task();
                match res {
                    Ok(rep) => {
                        self.clear_error();
                        self.status_notice =
                            if rep.missing_restored > 0 || rep.corrupted_repaired > 0 {
                                Some(format!(
                                    "Repaired {} missing, {} corrupted ({})",
                                    rep.missing_restored, rep.corrupted_repaired, rep.pack_version
                                ))
                            } else {
                                Some(format!("Verified {} (all files intact)", rep.pack_version))
                            };
                    }
                    Err(err) => {
                        self.set_error_with_recovery(err);
                    }
                }
                self.reload_flagship_config();
                if let Some(id) = self.selected_instance_id.clone() {
                    self.load_selected_instance(&id);
                }
                self.refresh_summaries_task()
            }

            // Accounts & Auth
            Message::StartBrowserLogin => {
                self.status_error = None;
                self.status_notice = None;
                if !self.has_msa_client_id {
                    self.status_error =
                        Some("Microsoft client ID not set (Options > Advanced)".to_owned());
                    return Task::none();
                }
                self.cancel_auth_listener();
                self.pending_auth = Some(PendingAuthFlow::Browser);
                let core = Arc::clone(&self.core);
                let cancel_slot = Arc::clone(&self.auth_cancel);
                Task::perform(
                    async move {
                        let mut pending = core
                            .begin_microsoft_browser_login()
                            .await
                            .map_err(|e| (format!("{e:#}"), AuthDiagnostics::default()))?;
                        let url = pending.auth_url.clone();
                        let _ = crate::open_ext::open_target(&url);
                        if let Ok(mut guard) = cancel_slot.lock() {
                            *guard = pending.cancel_tx.take();
                        }
                        let mut diag = AuthDiagnostics::default();
                        let code = match pending.callback_rx.await {
                            Ok(Ok(c)) => c,
                            Ok(Err(e)) => return Err((format!("{e:#}"), diag)),
                            Err(_) => return Err(("Sign-in cancelled".to_owned(), diag)),
                        };
                        let profile = core
                            .complete_microsoft_browser_login(
                                &code,
                                &pending.redirect_uri,
                                &pending.code_verifier,
                                &mut diag,
                            )
                            .await
                            .map_err(|e| (format!("{e:#}"), diag.clone()))?;
                        Ok((profile, diag))
                    },
                    Message::AuthCompleted,
                )
            }

            Message::StartDeviceCodeLogin => {
                self.status_error = None;
                self.status_notice = None;
                if !self.has_msa_client_id {
                    self.status_error =
                        Some("Microsoft client ID not set (Options > Advanced)".to_owned());
                    return Task::none();
                }
                self.cancel_auth_listener();
                self.pending_auth = Some(PendingAuthFlow::Browser);
                let core = Arc::clone(&self.core);
                Task::perform(
                    async move {
                        let mut diag = AuthDiagnostics::default();
                        core.begin_microsoft_device_code_login(&mut diag)
                            .await
                            .map_err(|e| format!("{e:#}"))
                    },
                    Message::DeviceCodeStarted,
                )
            }

            Message::DeviceCodeStarted(res) => match res {
                Ok(challenge) => {
                    let _ = crate::open_ext::open_target(&challenge.verification_uri);
                    self.pending_auth = Some(PendingAuthFlow::DeviceCode {
                        challenge: challenge.clone(),
                    });
                    let core = Arc::clone(&self.core);
                    Task::perform(
                        async move {
                            let mut diag = AuthDiagnostics::default();
                            match core
                                .poll_microsoft_device_code_login(&challenge, &mut diag)
                                .await
                            {
                                Ok(profile) => Ok((profile, diag)),
                                Err(e) => Err((format!("{e:#}"), diag)),
                            }
                        },
                        Message::AuthCompleted,
                    )
                }
                Err(e) => {
                    self.pending_auth = None;
                    self.status_error = Some(e);
                    Task::none()
                }
            },

            Message::AuthCompleted(res) => {
                let was_pending = self.pending_auth.take().is_some();
                if let Ok(mut guard) = self.auth_cancel.lock() {
                    guard.take();
                }
                match res {
                    Ok((_, diag)) => {
                        self.auth_diagnostics = diag;
                        self.reload_accounts();
                        self.status_error = None;
                        self.status_notice = None;
                    }
                    Err((err, diag)) => {
                        self.auth_diagnostics = diag;
                        if was_pending {
                            self.status_error = Some(err);
                        }
                    }
                }
                Task::none()
            }

            Message::CancelPendingAuth => {
                self.pending_auth = None;
                self.cancel_auth_listener();
                self.clear_error();
                Task::none()
            }

            Message::SignOutMicrosoft => {
                self.pending_auth = None;
                self.cancel_auth_listener();
                match self.core.auth.sign_out_microsoft_accounts() {
                    Ok(_) => {
                        self.reload_accounts();
                        self.refresh_account_and_reminet_state();
                        self.clear_error();
                        self.status_notice = Some("Signed out".to_owned());
                    }
                    Err(e) => self.set_error_with_recovery(format!("{e:#}")),
                }
                Task::none()
            }

            Message::SwitchMicrosoftAccount => {
                let _ = self.core.auth.sign_out_microsoft_accounts();
                self.reload_accounts();
                self.refresh_account_and_reminet_state();
                self.update(Message::StartBrowserLogin)
            }

            Message::ReminetUsernameChanged(v) => {
                self.reminet_mc_username_input = v;
                Task::none()
            }

            Message::LinkReminetAndPlay => {
                self.play_after_reminet = true;
                self.update(Message::StartReminetLogin(false))
            }

            Message::SkipReminetAndPlay => {
                self.skip_reminet_gate = true;
                self.play_after_reminet = false;
                if self.reminet_pending {
                    let _ = self.update(Message::CancelReminetLogin);
                }
                self.update(Message::PlayFlagship)
            }

            Message::StartReminetLogin(force_login) => {
                if self.reminet_pending {
                    return Task::none();
                }
                self.clear_error();
                self.reminet_manual_error = None;
                self.reminet_manual_open = false;
                self.reminet_manual_input.clear();
                self.reminet_tls_blocked = false;
                self.reminet_auth_url = None;
                self.cancel_reminet_listener();

                let known_uuid = self.core.active_minecraft_identity().map(|p| p.uuid);
                let typed_username = self.reminet_mc_username_input.trim().to_owned();
                if known_uuid.is_none() && typed_username.is_empty() {
                    self.status_error = Some(
                        "Enter your Minecraft username (or open Minecraft Launcher once) first"
                            .to_owned(),
                    );
                    return Task::none();
                }

                self.reminet_pending = true;
                let core = Arc::clone(&self.core);
                let fid = self.flagship_instance_id();
                let session_slot = Arc::clone(&self.reminet_session);

                Task::perform(
                    async move {
                        let mc_uuid = match known_uuid {
                            Some(id) => id,
                            None => {
                                core.resolve_minecraft_profile(&typed_username)
                                    .await
                                    .map_err(|e| format!("{e:#}"))?
                                    .uuid
                            }
                        };
                        let mut pending = core
                            .begin_reminet_login(&fid, &mc_uuid, force_login)
                            .await
                            .map_err(|e| format!("{e:#}"))?;
                        let url = pending.auth_url.clone();
                        let params = pending.params.clone();
                        if let Ok(mut guard) = session_slot.lock() {
                            *guard = Some(ActiveReminetSession {
                                auth_url: url.clone(),
                                params: params.clone(),
                                tls_detected: Arc::clone(&pending.tls_detected),
                                cancel_tx: pending.cancel_tx.take(),
                            });
                        }
                        let open_url = url.clone();
                        match tokio::task::spawn_blocking(move || {
                            crate::open_ext::open_target(&open_url)
                        })
                        .await
                        {
                            Ok(Ok(())) => {}
                            Ok(Err(e)) => {
                                tracing::warn!(error = %e, "failed to open RemiNET auth URL in browser");
                            }
                            Err(e) => {
                                tracing::warn!(error = %e, "browser opener task panicked");
                            }
                        }
                        let code = match pending.callback_rx.await {
                            Ok(Ok(c)) => c,
                            Ok(Err(e)) => return Err(format!("{e:#}")),
                            Err(_) => return Err("RemiNET login cancelled".to_owned()),
                        };
                        core.complete_reminet_login(&fid, &params, &code)
                            .await
                            .map_err(|e| format!("{e:#}"))
                    },
                    Message::ReminetCompleted,
                )
            }

            Message::ToggleReminetManualPaste => {
                self.reminet_manual_open = !self.reminet_manual_open;
                self.reminet_manual_error = None;
                Task::none()
            }

            Message::ReminetManualInputChanged(v) => {
                self.reminet_manual_input = v;
                self.reminet_manual_error = None;
                Task::none()
            }

            Message::SubmitReminetManualCallback => {
                let params_opt = self
                    .reminet_session
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(|s| s.params.clone()));
                let Some(params) = params_opt else {
                    self.reminet_manual_error =
                        Some("No active RemiNET login session. Start again.".to_owned());
                    return Task::none();
                };
                let code = match ss_core::parse_manual_callback_code(
                    &self.reminet_manual_input,
                    &params.state,
                ) {
                    Ok(c) => c,
                    Err(e) => {
                        self.reminet_manual_error = Some(format!("{e:#}"));
                        return Task::none();
                    }
                };
                self.cancel_reminet_listener();
                let core = Arc::clone(&self.core);
                let fid = self.flagship_instance_id();
                Task::perform(
                    async move {
                        core.complete_reminet_login(&fid, &params, &code)
                            .await
                            .map_err(|e| format!("{e:#}"))
                    },
                    Message::ReminetCompleted,
                )
            }

            Message::CancelReminetLogin => {
                self.reminet_pending = false;
                self.play_after_reminet = false;
                self.reminet_auth_url = None;
                self.reminet_tls_blocked = false;
                self.reminet_manual_open = false;
                self.reminet_manual_input.clear();
                self.reminet_manual_error = None;
                self.cancel_reminet_listener();
                self.clear_error();
                Task::none()
            }

            Message::ClearReminetHandoff => {
                let fid = self.flagship_instance_id();
                ss_core::clear_reminet_handoff(&self.core.game_dir(&fid));
                self.refresh_account_and_reminet_state();
                Task::none()
            }

            Message::ReminetCompleted(res) => {
                let was_pending = self.reminet_pending;
                let auto_play = std::mem::take(&mut self.play_after_reminet);
                self.reminet_pending = false;
                self.reminet_auth_url = None;
                self.reminet_tls_blocked = false;
                self.reminet_manual_open = false;
                self.reminet_manual_input.clear();
                self.reminet_manual_error = None;
                if let Ok(mut guard) = self.reminet_session.lock() {
                    guard.take();
                }
                match res {
                    Ok(receipt) => {
                        self.clear_error();
                        self.reminet_mc_username_input.clear();
                        self.refresh_account_and_reminet_state();
                        self.status_notice = Some(match receipt.handle {
                            Some(h) => format!(
                                "RemiNET ready ({h}) — launch and join within {}m",
                                receipt.minutes_left
                            ),
                            None => format!(
                                "RemiNET ready — launch and join within {}m",
                                receipt.minutes_left
                            ),
                        });
                        if auto_play {
                            return self.update(Message::PlayFlagship);
                        }
                    }
                    Err(err) => {
                        if was_pending && err != "RemiNET login cancelled" {
                            self.status_error = Some(err);
                        }
                    }
                }
                Task::none()
            }

            Message::DevUsernameChanged(v) => {
                self.dev_username_input = v;
                Task::none()
            }

            Message::AddDevAccount => {
                match self.core.auth.add_dev_account(&self.dev_username_input) {
                    Ok(_) => {
                        self.dev_username_input.clear();
                        self.reload_accounts();
                        self.status_error = None;
                    }
                    Err(e) => self.status_error = Some(format!("{e:#}")),
                }
                Task::none()
            }

            Message::SetActiveAccount(uuid) => {
                match self.core.auth.set_active_account(&uuid) {
                    Ok(_) => {
                        self.reload_accounts();
                        self.status_error = None;
                    }
                    Err(e) => self.status_error = Some(format!("{e:#}")),
                }
                Task::none()
            }

            Message::RemoveAccount(uuid) => {
                match self.core.auth.remove_account(&uuid) {
                    Ok(_) => {
                        self.reload_accounts();
                        self.status_error = None;
                    }
                    Err(e) => self.status_error = Some(format!("{e:#}")),
                }
                Task::none()
            }

            Message::CopyText(value) => iced::clipboard::write(value),

            Message::OpenUrl(url) => {
                if let Err(e) = crate::open_ext::open_target(&url) {
                    self.status_error = Some(format!("{e}"));
                }
                Task::none()
            }

            // Instances
            Message::ToggleImportMenu => {
                self.import_menu_open = !self.import_menu_open;
                Task::none()
            }

            Message::OpenNewInstanceModal => {
                self.import_menu_open = false;
                self.new_instance = NewInstanceDraft {
                    open: true,
                    ..NewInstanceDraft::default()
                };
                Task::none()
            }

            Message::CloseNewInstanceModal => {
                self.new_instance.open = false;
                Task::none()
            }

            Message::NewInstanceNameChanged(v) => {
                self.new_instance.name = v;
                Task::none()
            }

            Message::NewInstanceMcChanged(v) => {
                self.new_instance.minecraft = v;
                Task::none()
            }

            Message::NewInstanceLoaderChanged(fam) => {
                self.new_instance.loader_family = fam;
                if fam == LoaderFamily::Vanilla {
                    self.new_instance.loader_version.clear();
                }
                Task::none()
            }

            Message::NewInstanceLoaderVerChanged(v) => {
                self.new_instance.loader_version = v;
                Task::none()
            }

            Message::NewInstanceMemoryChanged(v) => {
                self.new_instance.memory_mb = v;
                Task::none()
            }

            Message::FetchMojangReleases => {
                self.loading_releases = true;
                let core = Arc::clone(&self.core);
                Task::perform(
                    async move {
                        core.fetch_mojang_release_versions()
                            .await
                            .map_err(|e| format!("{e:#}"))
                    },
                    Message::MojangReleasesLoaded,
                )
            }

            Message::MojangReleasesLoaded(res) => {
                self.loading_releases = false;
                match res {
                    Ok(list) => {
                        self.mojang_releases = list.into_iter().take(40).collect();
                    }
                    Err(e) => self.status_error = Some(e),
                }
                Task::none()
            }

            Message::CreateNewInstanceSubmit => {
                let name = self.new_instance.name.trim();
                let mc = self.new_instance.minecraft.trim();
                if name.is_empty() || mc.is_empty() {
                    self.status_error = Some("Name and version are required".to_owned());
                    return Task::none();
                }
                let loader_version = (!self.new_instance.loader_version.trim().is_empty())
                    .then(|| self.new_instance.loader_version.trim().to_owned());
                if self.new_instance.loader_family != LoaderFamily::Vanilla
                    && loader_version.is_none()
                {
                    self.status_error = Some("Loader version is required".to_owned());
                    return Task::none();
                }
                let memory_max_mb = self.new_instance.memory_mb.trim().parse::<u32>().ok();
                match self.core.create_instance(&CreateInstanceRequest {
                    name: name.to_owned(),
                    minecraft: mc.to_owned(),
                    loader: LoaderSpec {
                        family: self.new_instance.loader_family,
                        version: loader_version,
                        installer_sha256: None,
                    },
                    memory_max_mb,
                    quick_play_server: None,
                }) {
                    Ok(cfg) => {
                        self.new_instance.open = false;
                        self.status_error = None;
                        self.load_selected_instance(&cfg.id);
                        self.screen = Screen::InstanceDetail;
                        self.detail_tab = DetailTab::Overview;
                        return self.refresh_summaries_task();
                    }
                    Err(e) => self.status_error = Some(format!("{e:#}")),
                }
                Task::none()
            }

            Message::OpenInstanceDetail(id) => {
                self.load_selected_instance(&id);
                self.detail_tab = DetailTab::Overview;
                self.screen = Screen::InstanceDetail;
                Task::none()
            }

            Message::SelectDetailTab(tab) => {
                self.detail_tab = tab;
                self.confirm_delete_id = None;
                if let Some(id) = self.selected_instance_id.clone() {
                    self.selected_mods = self.core.list_instance_mods(&id).unwrap_or_default();
                    self.selected_patch_ledger =
                        self.core.load_patch_ledger(&id).unwrap_or_default();
                }
                Task::none()
            }

            Message::RequestDeleteInstance(id) => {
                self.confirm_delete_id = Some(id);
                Task::none()
            }

            Message::CancelDeleteInstance => {
                self.confirm_delete_id = None;
                Task::none()
            }

            Message::ConfirmDeleteInstance(id) => {
                self.confirm_delete_id = None;
                match self.core.delete_instance(&id) {
                    Ok(()) => {
                        if self.selected_instance_id.as_deref() == Some(id.as_str()) {
                            self.selected_instance_id = None;
                            self.selected_config = None;
                            self.screen = Screen::Instances;
                        }
                        self.status_error = None;
                        return self.refresh_summaries_task();
                    }
                    Err(e) => self.status_error = Some(format!("{e:#}")),
                }
                Task::none()
            }

            Message::OpenInstanceFolder(id) => {
                let dir = self.core.game_dir(&id);
                let _ = std::fs::create_dir_all(&dir);
                if let Err(e) = crate::open_ext::open_target(&dir) {
                    self.status_error = Some(format!("{e}"));
                }
                Task::none()
            }

            Message::ImportPrismZip => {
                self.import_menu_open = false;
                let core = Arc::clone(&self.core);
                Task::perform(
                    async move {
                        let picked = rfd::AsyncFileDialog::new()
                            .add_filter("Prism / MultiMC Export", &["zip"])
                            .pick_file()
                            .await;
                        let Some(file) = picked else {
                            return Err("cancelled".to_owned());
                        };
                        core.import_prism_zip_instance(file.path())
                            .map(Box::new)
                            .map_err(|e| format!("{e:#}"))
                    },
                    Message::ImportFinished,
                )
            }

            Message::ImportMrpack => {
                self.import_menu_open = false;
                let core = Arc::clone(&self.core);
                Task::perform(
                    async move {
                        let picked = rfd::AsyncFileDialog::new()
                            .add_filter("Modrinth Modpack", &["mrpack"])
                            .pick_file()
                            .await;
                        let Some(file) = picked else {
                            return Err("cancelled".to_owned());
                        };
                        core.import_mrpack_as_instance(file.path())
                            .map(Box::new)
                            .map_err(|e| format!("{e:#}"))
                    },
                    Message::ImportFinished,
                )
            }

            Message::ImportPackwizDir => {
                self.import_menu_open = false;
                let core = Arc::clone(&self.core);
                Task::perform(
                    async move {
                        let picked = rfd::AsyncFileDialog::new().pick_folder().await;
                        let Some(dir) = picked else {
                            return Err("cancelled".to_owned());
                        };
                        core.import_local_packwiz_as_instance(dir.path())
                            .map(Box::new)
                            .map_err(|e| format!("{e:#}"))
                    },
                    Message::ImportFinished,
                )
            }

            Message::ImportFinished(res) => {
                match res {
                    Ok(cfg) => {
                        self.status_error = None;
                        self.load_selected_instance(&cfg.id);
                        self.screen = Screen::InstanceDetail;
                        return self.refresh_summaries_task();
                    }
                    Err(e) if e == "cancelled" => {}
                    Err(e) => self.status_error = Some(e),
                }
                Task::none()
            }

            // Mods & Detail editing
            Message::ModSearchChanged(v) => {
                self.mod_search = v;
                Task::none()
            }

            Message::ToggleMod(filename) => {
                if let Some(id) = self.selected_instance_id.clone() {
                    match self.core.toggle_instance_mod(&id, &filename) {
                        Ok(_) => {
                            self.selected_mods =
                                self.core.list_instance_mods(&id).unwrap_or_default();
                        }
                        Err(e) => self.status_error = Some(format!("{e:#}")),
                    }
                }
                Task::none()
            }

            Message::RemoveMod(filename) => {
                if let Some(id) = self.selected_instance_id.clone() {
                    match self.core.remove_instance_mod(&id, &filename) {
                        Ok(()) => {
                            self.selected_mods =
                                self.core.list_instance_mods(&id).unwrap_or_default();
                            return self.refresh_summaries_task();
                        }
                        Err(e) => self.status_error = Some(format!("{e:#}")),
                    }
                }
                Task::none()
            }

            Message::AddLocalModJar => {
                let Some(id) = self.selected_instance_id.clone() else {
                    return Task::none();
                };
                let core = Arc::clone(&self.core);
                Task::perform(
                    async move {
                        let picked = rfd::AsyncFileDialog::new()
                            .add_filter("Minecraft Mod JAR", &["jar"])
                            .pick_file()
                            .await;
                        let Some(file) = picked else {
                            return Err("cancelled".to_owned());
                        };
                        core.add_local_mod_jar(&id, file.path())
                            .map(|p| p.display().to_string())
                            .map_err(|e| format!("{e:#}"))
                    },
                    Message::AddLocalModFinished,
                )
            }

            Message::AddLocalModFinished(res) => {
                match res {
                    Ok(_) => {
                        if let Some(id) = self.selected_instance_id.clone() {
                            self.selected_mods =
                                self.core.list_instance_mods(&id).unwrap_or_default();
                        }
                        return self.refresh_summaries_task();
                    }
                    Err(e) if e == "cancelled" => {}
                    Err(e) => self.status_error = Some(e),
                }
                Task::none()
            }

            Message::DetailMcChanged(v) => {
                self.detail_draft.minecraft = v;
                Task::none()
            }
            Message::DetailLoaderFamilyChanged(f) => {
                self.detail_draft.loader_family = f;
                if f == LoaderFamily::Vanilla {
                    self.detail_draft.loader_version.clear();
                }
                Task::none()
            }
            Message::DetailLoaderVerChanged(v) => {
                self.detail_draft.loader_version = v;
                Task::none()
            }
            Message::DetailJavaMajorChanged(v) => {
                self.detail_draft.java_major = v;
                Task::none()
            }
            Message::DetailJavaOverrideChanged(v) => {
                self.detail_draft.java_override = v;
                Task::none()
            }
            Message::DetailJvmPresetChanged(preset) => {
                self.detail_draft.jvm_preset = preset;
                Task::none()
            }
            Message::DetailPickJavaExe => Task::perform(
                async {
                    rfd::AsyncFileDialog::new()
                        .pick_file()
                        .await
                        .map(|h| h.path().to_path_buf())
                },
                Message::DetailJavaPicked,
            ),
            Message::DetailJavaPicked(opt) => {
                if let Some(p) = opt {
                    self.detail_draft.java_override = p.display().to_string();
                }
                Task::none()
            }
            Message::DetailMemorySliderChanged(mb) => {
                self.detail_draft.memory_max_mb = mb;
                Task::none()
            }
            Message::DetailJvmArgsChanged(v) => {
                self.detail_draft.extra_jvm_args = v;
                Task::none()
            }
            Message::DetailQuickPlayChanged(v) => {
                self.detail_draft.quick_play_server = v;
                Task::none()
            }
            Message::DetailQuickPlayToggle(v) => {
                self.detail_draft.quick_play_enabled = v;
                Task::none()
            }
            Message::DetailWinWidthChanged(v) => {
                self.detail_draft.window_width = v;
                Task::none()
            }
            Message::DetailWinHeightChanged(v) => {
                self.detail_draft.window_height = v;
                Task::none()
            }

            Message::SaveInstanceDetail => {
                if let Some(mut cfg) = self.selected_config.clone() {
                    cfg.minecraft = self.detail_draft.minecraft.trim().to_owned();
                    cfg.loader = LoaderSpec {
                        family: self.detail_draft.loader_family,
                        version: (!self.detail_draft.loader_version.trim().is_empty())
                            .then(|| self.detail_draft.loader_version.trim().to_owned()),
                        installer_sha256: None,
                    };
                    cfg.java_major = self.detail_draft.java_major.trim().parse::<u32>().ok();
                    cfg.java_override = (!self.detail_draft.java_override.trim().is_empty())
                        .then(|| PathBuf::from(self.detail_draft.java_override.trim()));
                    cfg.jvm_preset = self.detail_draft.jvm_preset;
                    cfg.memory_max_mb = Some(self.detail_draft.memory_max_mb);
                    cfg.extra_jvm_args = self
                        .detail_draft
                        .extra_jvm_args
                        .split_whitespace()
                        .map(str::to_owned)
                        .collect();
                    cfg.quick_play_server =
                        (!self.detail_draft.quick_play_server.trim().is_empty())
                            .then(|| self.detail_draft.quick_play_server.trim().to_owned());
                    cfg.quick_play_enabled = self.detail_draft.quick_play_enabled;
                    cfg.window_width = self.detail_draft.window_width.trim().parse::<u32>().ok();
                    cfg.window_height = self.detail_draft.window_height.trim().parse::<u32>().ok();
                    match self.core.save_instance(&cfg) {
                        Ok(()) => {
                            let is_flagship = cfg.id == self.flagship_instance_id();
                            self.selected_config = Some(cfg);
                            if is_flagship {
                                self.reload_flagship_config();
                            }
                            self.status_error = None;
                            return self.refresh_summaries_task();
                        }
                        Err(e) => self.status_error = Some(format!("{e:#}")),
                    }
                }
                Task::none()
            }

            // Console
            Message::SetLogFilter(f) => {
                self.console_filter = f;
                Task::none()
            }
            Message::ConsoleSearchChanged(s) => {
                self.console_search = s;
                Task::none()
            }
            Message::ToggleAutoScroll(v) => {
                self.console_auto_scroll = v;
                Task::none()
            }
            Message::CopyConsoleLog => {
                let dump: String = self
                    .filtered_console_lines()
                    .into_iter()
                    .map(|r| format!("[{} {}] {}", r.level.as_str(), r.thread, r.message))
                    .collect::<Vec<_>>()
                    .join("\n");
                iced::clipboard::write(dump)
            }
            Message::CopyAuthDiagnostics => {
                iced::clipboard::write(self.auth_diagnostics.format_report())
            }
            Message::ClearConsole => {
                self.console_lines.clear();
                self.last_crash = None;
                Task::none()
            }
            Message::OpenCrashReport(path) => {
                let _ = crate::open_ext::open_target(&path);
                Task::none()
            }

            // Java (Power Mode)
            Message::RefreshJavas => {
                self.javas = self.core.list_all_javas().unwrap_or_default();
                Task::none()
            }
            Message::InstallManagedJava(major) => {
                if self.installing_java_major.is_some() {
                    return Task::none();
                }
                self.installing_java_major = Some(major);
                self.status_error = None;
                let core = Arc::clone(&self.core);
                let tx = self.event_tx.clone();
                Task::perform(
                    async move {
                        core.java
                            .ensure_managed_java(&core.net, major, move |prog| {
                                let frac = if prog.total_bytes > 0 {
                                    prog.downloaded_bytes as f32 / prog.total_bytes as f32
                                } else {
                                    0.2
                                };
                                let _ = tx.send(LauncherEvent::Progress {
                                    instance_id: format!("java-{major}"),
                                    stage: format!("Temurin {major}: {}", prog.stage),
                                    fraction: frac,
                                    detail: String::new(),
                                });
                            })
                            .await
                            .map_err(|e| format!("{e:#}"))
                    },
                    Message::JavaInstalled,
                )
            }
            Message::JavaInstalled(res) => {
                self.installing_java_major = None;
                self.finish_progress_task();
                match res {
                    Ok(_) => {
                        self.javas = self.core.list_all_javas().unwrap_or_default();
                        self.status_error = None;
                    }
                    Err(e) => self.status_error = Some(e),
                }
                Task::none()
            }

            Message::RefreshedSummaries(res) => {
                if let Ok(list) = res {
                    self.instances = list;
                }
                Task::none()
            }
        }
    }

    pub fn view(&self) -> Element<'_, Message> {
        let strip = self.view_strip();
        let statusbar = self.view_statusbar();

        let body_content: Element<'_, Message> = match self.screen {
            Screen::Play => views::play::view(self),
            Screen::Instances => views::instances::view(self),
            Screen::InstanceDetail => views::instance_detail::view(self),
            Screen::Console => views::console::view(self),
            Screen::Java => views::java::view(self),
            Screen::Accounts => views::accounts::view(self),
            Screen::Options => views::options::view(self),
        };

        let main_area = container(body_content)
            .style(theme::body_style)
            .width(Length::Fill)
            .height(Length::Fill);

        let workspace: Element<'_, Message> = if self.power_mode {
            row![
                self.view_rail(),
                theme::v_rule(1, theme::BORDER_CHROME),
                main_area,
            ]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
        } else {
            main_area.into()
        };

        let app_chrome = column![strip, workspace, statusbar]
            .width(Length::Fill)
            .height(Length::Fill);

        container(
            stack![app_chrome, view_resize_handles()]
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .style(theme::window_frame_style)
        .padding(1)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    fn view_strip(&self) -> Element<'_, Message> {
        let subscreen_title = if self.power_mode {
            None
        } else {
            match self.screen {
                Screen::Options => Some("OPTIONS"),
                Screen::Accounts => Some("ACCOUNT"),
                Screen::Console => Some("CONSOLE"),
                _ => None,
            }
        };

        let left_and_drag: Element<'_, Message> = if let Some(title) = subscreen_title {
            let drag_title = mouse_area(
                row![
                    text(title)
                        .size(16)
                        .font(theme::FONT_MINCHO)
                        .color(theme::REMILIA_NAVY),
                    space::horizontal(),
                ]
                .align_y(Alignment::Center)
                .width(Length::Fill)
                .height(Length::Fill),
            )
            .on_press(Message::DragWindow)
            .on_double_click(Message::ToggleMaximizeWindow);

            row![
                button(
                    container(text("Back").size(12))
                        .align_y(Alignment::Center)
                        .height(Length::Fill),
                )
                .style(theme::silver_button_style)
                .height(22)
                .padding([0, 12])
                .on_press(Message::Navigate(Screen::Play)),
                drag_title,
            ]
            .spacing(12)
            .align_y(Alignment::Center)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
        } else {
            mouse_area(
                row![
                    image(self.icon_handle.clone()).width(16).height(16),
                    text("Miladycraft Launcher")
                        .size(16)
                        .font(theme::FONT_MINCHO)
                        .color(theme::REMILIA_NAVY),
                    space::horizontal(),
                ]
                .spacing(8)
                .align_y(Alignment::Center)
                .width(Length::Fill)
                .height(Length::Fill),
            )
            .on_press(Message::DragWindow)
            .on_double_click(Message::ToggleMaximizeWindow)
            .into()
        };

        let mut right = row![].spacing(4).align_y(Alignment::Center);
        if subscreen_title.is_none() {
            let acct_label = self.active_display_username().unwrap_or("Account");
            right = right
                .push(
                    button(
                        container(text(acct_label).size(12))
                            .align_y(Alignment::Center)
                            .height(Length::Fill),
                    )
                    .style(theme::silver_button_style)
                    .height(22)
                    .padding([0, 10])
                    .on_press(Message::Navigate(Screen::Accounts)),
                )
                .push(
                    button(
                        container(text("Options").size(12))
                            .align_y(Alignment::Center)
                            .height(Length::Fill),
                    )
                    .style(theme::silver_button_style)
                    .height(22)
                    .padding([0, 10])
                    .on_press(Message::Navigate(Screen::Options)),
                )
                .push(Space::new().width(4));
        }

        right = right.push(self.view_window_controls());

        let bar = container(
            row![left_and_drag, right]
                .spacing(8)
                .align_y(Alignment::Center)
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .style(theme::strip_style)
        .padding([0, 8])
        .width(Length::Fill)
        .height(30);

        column![bar, theme::h_rule(2, theme::BORDER_CHROME)]
            .width(Length::Fill)
            .into()
    }

    fn view_statusbar(&self) -> Element<'_, Message> {
        let (left_text, left_color, dot_color) = if self.power_mode
            && let Some(err) = &self.status_error
        {
            (
                truncate_line(err, 90),
                theme::STATUS_DANGER,
                theme::STATUS_DANGER,
            )
        } else if self.power_mode
            && let Some(id) = &self.running_instance_id
        {
            (
                format!("RUNNING · {}", id.to_ascii_uppercase()),
                theme::INK_PRIMARY,
                theme::STATUS_SUCCESS,
            )
        } else {
            let label = if self.is_internal_channel_active() {
                "MILADYCRAFT DEV".to_owned()
            } else {
                "MILADYCRAFT".to_owned()
            };
            let dot = if self.running_instance_id.is_some() {
                theme::STATUS_SUCCESS
            } else if self.active_progress.is_some() {
                theme::REMILIA_PINK
            } else {
                theme::REMILIA_NAVY
            };
            (label, theme::INK_PRIMARY, dot)
        };

        let bar = container(
            row![
                container(Space::new())
                    .width(6)
                    .height(6)
                    .style(move |_t: &iced::Theme| container::Style {
                        background: Some(iced::Background::Color(dot_color)),
                        ..Default::default()
                    }),
                text(left_text).size(10).color(left_color),
                space::horizontal(),
                text(&self.clock_text).size(10).color(theme::INK_SECONDARY),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .width(Length::Fill)
            .height(Length::Fill),
        )
        .style(theme::statusbar_style)
        .padding([0, 12])
        .width(Length::Fill)
        .height(23);

        column![theme::h_rule(1, theme::BORDER_CHROME), bar]
            .width(Length::Fill)
            .into()
    }

    fn view_rail(&self) -> Element<'_, Message> {
        let nav = |label: &'static str, target: Screen| {
            let active = self.screen == target
                || (target == Screen::Instances && self.screen == Screen::InstanceDetail);
            button(
                container(text(label).size(14))
                    .align_y(Alignment::Center)
                    .height(Length::Fill),
            )
            .style(theme::nav_button_style(active))
            .height(32)
            .padding([0, 12])
            .width(Length::Fill)
            .on_press(Message::Navigate(target))
        };

        container(
            column![
                nav("Play", Screen::Play),
                nav("Instances", Screen::Instances),
                nav("Console", Screen::Console),
                nav("Java", Screen::Java),
            ]
            .spacing(4)
            .width(Length::Fill),
        )
        .style(theme::rail_style)
        .padding(12)
        .width(200)
        .height(Length::Fill)
        .into()
    }

    fn view_window_controls(&self) -> Element<'_, Message> {
        row![
            button(
                container(image(self.win_min_icon.clone()).width(8).height(8))
                    .center_x(Length::Fill)
                    .center_y(Length::Fill),
            )
            .style(theme::silver_button_style)
            .width(22)
            .height(20)
            .padding(0)
            .on_press(Message::MinimizeWindow),
            button(
                container(image(self.win_max_icon.clone()).width(8).height(8))
                    .center_x(Length::Fill)
                    .center_y(Length::Fill),
            )
            .style(theme::silver_button_style)
            .width(22)
            .height(20)
            .padding(0)
            .on_press(Message::ToggleMaximizeWindow),
            button(
                container(image(self.win_close_icon.clone()).width(8).height(8))
                    .center_x(Length::Fill)
                    .center_y(Length::Fill),
            )
            .style(theme::window_close_style)
            .width(22)
            .height(20)
            .padding(0)
            .on_press(Message::CloseWindow),
        ]
        .spacing(4)
        .align_y(Alignment::Center)
        .into()
    }

    pub fn filtered_console_lines(&self) -> Vec<&LogRecord> {
        let query = self.console_search.trim().to_ascii_lowercase();
        self.console_lines
            .iter()
            .filter(|rec| {
                let level_ok = match self.console_filter {
                    LogFilter::All => true,
                    LogFilter::Info => rec.level >= LogLevel::Info,
                    LogFilter::Warn => rec.level >= LogLevel::Warn,
                    LogFilter::Error => rec.level >= LogLevel::Error,
                };
                if !level_ok {
                    return false;
                }
                if query.is_empty() {
                    return true;
                }
                rec.message.to_ascii_lowercase().contains(&query)
                    || rec.thread.to_ascii_lowercase().contains(&query)
            })
            .collect()
    }
}

pub fn truncate_line(input: &str, max_chars: usize) -> String {
    let single = input.lines().next().unwrap_or(input).trim();
    let count = single.chars().count();
    if count <= max_chars {
        single.to_owned()
    } else {
        let mut s: String = single.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

fn build_window_icon_handles() -> (image::Handle, image::Handle, image::Handle) {
    // 24x24 (3x HiDPI for 8x8 logical) crisp geometric glyphs sharing identical stroke weight & #1F2A2C ink.
    const N: u32 = 24;
    const INK: [u8; 3] = [31, 42, 44]; // #1F2A2C

    let render = |cov: &dyn Fn(f32, f32) -> f32| -> image::Handle {
        let mut rgba = vec![0_u8; (N * N * 4) as usize];
        for y in 0..N {
            for x in 0..N {
                let a = (cov(x as f32 + 0.5, y as f32 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
                let idx = ((y * N + x) * 4) as usize;
                rgba[idx] = INK[0];
                rgba[idx + 1] = INK[1];
                rgba[idx + 2] = INK[2];
                rgba[idx + 3] = a;
            }
        }
        image::Handle::from_rgba(N, N, rgba)
    };

    let seg_dist = |px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32| -> f32 {
        let abx = bx - ax;
        let aby = by - ay;
        let len2 = abx * abx + aby * aby;
        let t = (((px - ax) * abx + (py - ay) * aby) / len2).clamp(0.0, 1.0);
        let dx = px - (ax + t * abx);
        let dy = py - (ay + t * aby);
        (dx * dx + dy * dy).sqrt()
    };

    let min_icon = render(&|x, y| {
        if (1.5..=22.5).contains(&x) && (9.75..=14.25).contains(&y) {
            1.0
        } else {
            0.0
        }
    });

    let max_icon = render(&|x, y| {
        let in_outer = (1.5..=22.5).contains(&x) && (1.5..=22.5).contains(&y);
        let in_inner = (6.0..=18.0).contains(&x) && (6.0..=18.0).contains(&y);
        if in_outer && !in_inner { 1.0 } else { 0.0 }
    });

    let close_icon = render(&|x, y| {
        let d1 = seg_dist(x, y, 3.5, 3.5, 20.5, 20.5);
        let d2 = seg_dist(x, y, 20.5, 3.5, 3.5, 20.5);
        let d = d1.min(d2);
        // Half-stroke 2.25 px (4.5 px total = 1.5 logical px, exact match to min & max!)
        (2.65 - d) / 0.8
    });

    (min_icon, max_icon, close_icon)
}

fn view_resize_handles() -> Element<'static, Message> {
    let corner = |dir: window::Direction, cursor: mouse::Interaction| {
        mouse_area(Space::new().width(6).height(6))
            .interaction(cursor)
            .on_press(Message::DragResizeWindow(dir))
    };

    let top = row![
        corner(
            window::Direction::NorthWest,
            mouse::Interaction::ResizingDiagonallyDown
        ),
        mouse_area(Space::new().width(Length::Fill).height(3))
            .interaction(mouse::Interaction::ResizingVertically)
            .on_press(Message::DragResizeWindow(window::Direction::North)),
        corner(
            window::Direction::NorthEast,
            mouse::Interaction::ResizingDiagonallyUp
        ),
    ]
    .width(Length::Fill);

    let middle = row![
        mouse_area(Space::new().width(4).height(Length::Fill))
            .interaction(mouse::Interaction::ResizingHorizontally)
            .on_press(Message::DragResizeWindow(window::Direction::West)),
        Space::new().width(Length::Fill).height(Length::Fill),
        mouse_area(Space::new().width(4).height(Length::Fill))
            .interaction(mouse::Interaction::ResizingHorizontally)
            .on_press(Message::DragResizeWindow(window::Direction::East)),
    ]
    .width(Length::Fill)
    .height(Length::Fill);

    let bottom = row![
        corner(
            window::Direction::SouthWest,
            mouse::Interaction::ResizingDiagonallyUp
        ),
        mouse_area(Space::new().width(Length::Fill).height(4))
            .interaction(mouse::Interaction::ResizingVertically)
            .on_press(Message::DragResizeWindow(window::Direction::South)),
        corner(
            window::Direction::SouthEast,
            mouse::Interaction::ResizingDiagonallyDown
        ),
    ]
    .width(Length::Fill);

    column![top, middle, bottom]
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn decode_rgba_handle(bytes: &[u8]) -> image::Handle {
    if let Ok(img) = ::image::load_from_memory(bytes) {
        let rgba = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        image::Handle::from_rgba(w, h, rgba.into_raw())
    } else {
        image::Handle::from_rgba(1, 1, vec![0, 0, 0, 0])
    }
}

fn classify_recovery_actions(err: &str, can_play_offline: bool) -> Vec<RecoveryAction> {
    let lower = err.to_ascii_lowercase();
    if lower.contains("launcher_profiles.json")
        && (lower.contains("invalid json") || lower.contains("non-object"))
    {
        return vec![
            RecoveryAction::BackupRepairOfficialProfiles,
            RecoveryAction::OpenOfficialDir,
        ];
    }
    if lower.contains("does not publish an official") {
        return vec![
            RecoveryAction::OpenAdvancedOptions,
            RecoveryAction::OpenMinecraftDownload,
        ];
    }
    if lower.contains("rosetta") || lower.contains("minecraft.app") {
        return vec![
            RecoveryAction::RevealOfficialLauncher,
            RecoveryAction::ViewLog,
        ];
    }
    if lower.contains("minecraft.exe")
        || lower.contains("minecraft.dmg")
        || lower.contains("minecraft.tar.gz")
        || lower.contains("hdiutil")
        || lower.contains("ditto")
        || lower.contains("official minecraft launcher")
    {
        return vec![
            RecoveryAction::OpenMinecraftDownload,
            RecoveryAction::RetryPlay,
        ];
    }
    if lower.contains("java") || lower.contains("temurin") || lower.contains("adoptium") {
        return vec![RecoveryAction::BrowseJava, RecoveryAction::RetryPlay];
    }
    if (lower.contains("corrupt")
        || lower.contains("missing from content store")
        || lower.contains("corrupted pack artifact"))
        && !lower.contains("manifest sha-256 mismatch")
    {
        return vec![RecoveryAction::RepairPack, RecoveryAction::RetryPlay];
    }
    if can_play_offline
        && (lower.contains("pack")
            || lower.contains("dns")
            || lower.contains("timed out")
            || lower.contains("connect")
            || lower.contains("update.miladycraft.net")
            || lower.contains("unreachable")
            || lower.contains("http"))
    {
        return vec![RecoveryAction::PlayOffline, RecoveryAction::RetryPlay];
    }
    vec![RecoveryAction::RetryPlay, RecoveryAction::ViewLog]
}
