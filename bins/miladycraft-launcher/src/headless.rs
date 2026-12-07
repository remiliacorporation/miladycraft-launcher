use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, bail};
use clap::Subcommand;
use ss_auth::AuthDiagnostics;
use ss_core::{CreateInstanceRequest, LauncherCore, LauncherEvent, PlayOptions};
use ss_types::{LoaderFamily, LoaderSpec, TargetPlatform};
use tokio::sync::mpsc;

#[derive(Subcommand, Debug)]
pub enum HeadlessCmd {
    /// Print launcher diagnostics, data paths, detected Javas, flagship profile, and instances.
    Doctor,
    /// Manage instances headlessly.
    Instances {
        #[command(subcommand)]
        cmd: InstancesCmd,
    },
    /// Manage Eclipse Temurin & local Java runtimes.
    Java {
        #[command(subcommand)]
        cmd: JavaCmd,
    },
    /// Manage Minecraft accounts headlessly.
    Auth {
        #[command(subcommand)]
        cmd: AuthCmd,
    },
    /// Force-sync an instance's bound Smoothstone/Packwiz pack without launching.
    Sync {
        instance_id: String,
        #[arg(long)]
        force: bool,
    },
    /// Verify SHA-256 of every managed pack file, evict corrupted objects, and repair cleanly.
    Repair { instance_id: String },
    /// Pre-provision Java + Minecraft + Loader for an instance (supports 1.21.1, 26.1.2+, etc.).
    Prepare { instance_id: String },
    /// Sync, prepare runtime, and launch an instance streaming logs to stdout.
    Play {
        instance_id: String,
        #[arg(long)]
        skip_update: bool,
        #[arg(long)]
        offline: bool,
        #[arg(long)]
        server: Option<String>,
    },
    /// Sync pack, provision Temurin Java + Loader into .minecraft, update launcher_profiles.json,
    /// and open the Official Minecraft Launcher for immediate genuine Mojang authentication.
    LaunchOfficial {
        instance_id: String,
        #[arg(long)]
        skip_update: bool,
        #[arg(long)]
        offline: bool,
        /// Update .minecraft and launcher_profiles.json without spawning the Official Launcher.
        #[arg(long)]
        no_open: bool,
        /// Override target .minecraft directory (useful for isolated testing).
        #[arg(long)]
        official_dir: Option<PathBuf>,
    },
    /// Inspect or auto-install Mojang's official standalone Minecraft Launcher (zero-admin).
    Official {
        #[command(subcommand)]
        cmd: OfficialCmd,
    },
    /// Inspect or run RemiNET OIDC account linking (handed off cleanly to in-game reminet-connect).
    Reminet {
        #[command(subcommand)]
        cmd: ReminetCmd,
    },
}

#[derive(Subcommand, Debug)]
pub enum ReminetCmd {
    Status {
        #[arg(long, default_value = "miladycraft-smp")]
        instance_id: String,
    },
    Login {
        #[arg(long, default_value = "miladycraft-smp")]
        instance_id: String,
        #[arg(long)]
        username: Option<String>,
        #[arg(long)]
        force_login: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum OfficialCmd {
    Status,
    Install {
        /// Download a managed copy into `<data_root>/official-launcher/` even if a system copy exists.
        #[arg(long)]
        force_managed: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum InstancesCmd {
    List,
    Create {
        name: String,
        #[arg(long)]
        mc: String,
        #[arg(long, default_value = "vanilla")]
        loader: String,
        #[arg(long)]
        loader_version: Option<String>,
        #[arg(long)]
        memory_mb: Option<u32>,
    },
    Delete {
        id: String,
    },
    ImportPrism {
        zip: PathBuf,
    },
    ImportMrpack {
        mrpack: PathBuf,
    },
    ImportPackwiz {
        dir: PathBuf,
    },
}

#[derive(Subcommand, Debug)]
pub enum JavaCmd {
    List,
    Install { major: u32 },
}

#[derive(Subcommand, Debug)]
pub enum AuthCmd {
    List,
    DevAdd { username: String },
    DeviceLogin,
    BrowserLogin,
    Remove { uuid: String },
}

pub async fn run(cmd: HeadlessCmd, data_dir: Option<PathBuf>, portable: bool) -> Result<()> {
    let core = Arc::new(LauncherCore::open_with_overrides(
        data_dir.as_deref(),
        portable,
    )?);
    match cmd {
        HeadlessCmd::Doctor => {
            let platform = TargetPlatform::current();
            let accounts = core.auth.load_accounts()?;
            let instances = core.list_instance_summaries().await?;
            let javas = core.list_all_javas()?;
            println!("Miladycraft Launcher {}", env!("CARGO_PKG_VERSION"));
            println!("Platform:      {}", platform.label());
            println!(
                "Install mode:  {}",
                if core.is_portable_mode() {
                    "portable"
                } else {
                    "standard"
                }
            );
            println!("Data root:     {}", core.data_root.display());
            println!("Vault backend: {}", core.auth.vault_backend_description());
            println!(
                "MSA Client ID: {}",
                core.effective_msa_client_id().as_deref().map_or(
                    "not configured (using Official Minecraft Launcher handoff)",
                    |_| "configured (direct PKCE login)"
                )
            );
            println!(
                "Official MC:   {}",
                ss_core::detect_official_launcher_with_managed(&core.data_root).map_or_else(
                    || "auto-install on first Play".to_owned(),
                    |t| t.description
                )
            );
            if let Ok(mc_dir) = ss_core::official_minecraft_dir() {
                println!("Official dir:  {}", mc_dir.display());
            }
            if let Some(prof) = core.active_minecraft_identity() {
                println!("MC profile:    {} ({})", prof.username, prof.uuid);
            }
            let fid = format!("miladycraft-{}", core.flagship.default_channel);
            println!("RemiNET ({fid}): {:?}", core.reminet_status(&fid));
            println!(
                "Flagship:      {} (default channel: {})",
                core.flagship.brand_title, core.flagship.default_channel
            );
            println!("Accounts ({}):", accounts.accounts.len());
            for a in &accounts.accounts {
                let mark = if accounts.active_uuid.as_deref() == Some(a.uuid.as_str()) {
                    "*"
                } else {
                    " "
                };
                println!(
                    "  {mark} {} [{}] status={:?} msa={}",
                    a.username, a.uuid, a.status, a.is_microsoft
                );
            }
            println!("Java runtimes ({}):", javas.len());
            for j in &javas {
                println!(
                    "  Java {} ({}, {}) [{}] -> {}",
                    j.major,
                    j.vendor,
                    j.version_string,
                    if j.managed { "managed" } else { "system" },
                    j.java_executable.display()
                );
            }
            println!("Instances ({}):", instances.len());
            for i in &instances {
                println!(
                    "  {} ({}) MC {} / {} {} [mods={}]",
                    i.id,
                    i.name,
                    i.minecraft,
                    i.loader.family.as_str(),
                    i.loader.version.as_deref().unwrap_or("-"),
                    i.mod_count
                );
            }
        }
        HeadlessCmd::Instances { cmd } => match cmd {
            InstancesCmd::List => {
                let list = core.list_instance_summaries().await?;
                println!("{}", serde_json::to_string_pretty(&list)?);
            }
            InstancesCmd::Create {
                name,
                mc,
                loader,
                loader_version,
                memory_mb,
            } => {
                let family = parse_loader_family(&loader)?;
                let inst = core.create_instance(&CreateInstanceRequest {
                    name,
                    minecraft: mc,
                    loader: LoaderSpec {
                        family,
                        version: loader_version,
                        installer_sha256: None,
                    },
                    memory_max_mb: memory_mb,
                    quick_play_server: None,
                })?;
                println!("Created instance '{}' ({})", inst.id, inst.name);
            }
            InstancesCmd::Delete { id } => {
                core.delete_instance(&id)?;
                println!("Deleted instance '{id}'");
            }
            InstancesCmd::ImportPrism { zip } => {
                let inst = core.import_prism_zip_instance(&zip)?;
                println!("Imported Prism instance '{}' ({})", inst.id, inst.name);
            }
            InstancesCmd::ImportMrpack { mrpack } => {
                let inst = core.import_mrpack_as_instance(&mrpack)?;
                println!("Imported Modrinth pack '{}' ({})", inst.id, inst.name);
            }
            InstancesCmd::ImportPackwiz { dir } => {
                let inst = core.import_local_packwiz_as_instance(&dir)?;
                println!("Imported Packwiz pack '{}' ({})", inst.id, inst.name);
            }
        },
        HeadlessCmd::Java { cmd } => match cmd {
            JavaCmd::List => {
                let javas = core.list_all_javas()?;
                println!("{}", serde_json::to_string_pretty(&javas)?);
            }
            JavaCmd::Install { major } => {
                let info = core
                    .java
                    .ensure_managed_java(&core.net, major, move |prog| {
                        if let Some(pct) =
                            (prog.downloaded_bytes * 100).checked_div(prog.total_bytes)
                        {
                            eprintln!("[java {major}] {} ({pct}%)", prog.stage);
                        } else {
                            eprintln!("[java {major}] {}", prog.stage);
                        }
                    })
                    .await?;
                println!(
                    "Installed Eclipse Temurin Java {} ({}) at {}",
                    info.major,
                    info.version_string,
                    info.java_executable.display()
                );
            }
        },
        HeadlessCmd::Auth { cmd } => match cmd {
            AuthCmd::List => {
                let file = core.auth.load_accounts()?;
                println!("{}", serde_json::to_string_pretty(&file)?);
            }
            AuthCmd::DevAdd { username } => {
                let p = core.auth.add_dev_account(&username)?;
                println!("Added local dev profile '{}' ({})", p.username, p.uuid);
            }
            AuthCmd::Remove { uuid } => {
                core.auth.remove_account(&uuid)?;
                println!("Removed account {uuid}");
            }
            AuthCmd::DeviceLogin => {
                let mut diag = AuthDiagnostics::default();
                let challenge = core.begin_microsoft_device_code_login(&mut diag).await?;
                println!("{}", challenge.message);
                println!("Verification URL: {}", challenge.verification_uri);
                println!("User Code:        {}", challenge.user_code);
                let _ = crate::open_ext::open_target(&challenge.verification_uri);
                let profile = core
                    .poll_microsoft_device_code_login(&challenge, &mut diag)
                    .await?;
                println!("Signed in as {} ({})", profile.username, profile.uuid);
            }
            AuthCmd::BrowserLogin => {
                let mut diag = AuthDiagnostics::default();
                let pending = core.begin_microsoft_browser_login().await?;
                println!("Open in browser to sign in:\n{}", pending.auth_url);
                let _ = crate::open_ext::open_target(&pending.auth_url);
                let code = pending.callback_rx.await??;
                let profile = core
                    .complete_microsoft_browser_login(
                        &code,
                        &pending.redirect_uri,
                        &pending.code_verifier,
                        &mut diag,
                    )
                    .await?;
                println!("Signed in as {} ({})", profile.username, profile.uuid);
            }
        },
        HeadlessCmd::Sync { instance_id, force } => {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let printer = tokio::spawn(async move {
                while let Some(ev) = rx.recv().await {
                    print_event(&ev);
                }
            });
            let ver = core.sync_instance_pack(&instance_id, force, tx).await?;
            let _ = printer.await;
            println!("Synced '{instance_id}' to pack version {ver}");
        }
        HeadlessCmd::Repair { instance_id } => {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let printer = tokio::spawn(async move {
                while let Some(ev) = rx.recv().await {
                    print_event(&ev);
                }
            });
            let report = core.repair_instance_pack(&instance_id, tx).await?;
            let _ = printer.await;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        HeadlessCmd::Prepare { instance_id } => {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let printer = tokio::spawn(async move {
                while let Some(ev) = rx.recv().await {
                    print_event(&ev);
                }
            });
            let (java, prepared) = core.prepare_instance_runtime(&instance_id, tx).await?;
            let _ = printer.await;
            println!(
                "Prepared '{}' -> profile={}, mainClass={}, java={} ({})",
                instance_id,
                prepared.profile.id,
                prepared.profile.main_class,
                java.major,
                java.java_executable.display()
            );
        }
        HeadlessCmd::Play {
            instance_id,
            skip_update,
            offline,
            server,
        } => {
            let (tx, mut rx) = mpsc::unbounded_channel();
            core.play_instance(
                &instance_id,
                PlayOptions {
                    skip_pack_update: skip_update,
                    allow_offline: offline,
                    quick_play_override: server,
                    force_demo: false,
                },
                tx,
            )
            .await?;
            while let Some(ev) = rx.recv().await {
                print_event(&ev);
                if matches!(ev, LauncherEvent::GameExited { .. }) {
                    break;
                }
            }
        }
        HeadlessCmd::LaunchOfficial {
            instance_id,
            skip_update,
            offline,
            no_open,
            official_dir,
        } => {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let printer = tokio::spawn(async move {
                while let Some(ev) = rx.recv().await {
                    print_event(&ev);
                }
            });
            let receipt = core
                .launch_via_official_launcher(
                    &instance_id,
                    PlayOptions {
                        skip_pack_update: skip_update,
                        allow_offline: offline,
                        quick_play_override: None,
                        force_demo: false,
                    },
                    official_dir.as_deref(),
                    !no_open,
                    tx,
                )
                .await?;
            let _ = printer.await;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
        }
        HeadlessCmd::Official { cmd } => match cmd {
            OfficialCmd::Status => {
                let sys = ss_core::detect_official_launcher();
                let managed = ss_core::detect_managed_official_launcher(&core.data_root);
                println!(
                    "System:  {}",
                    sys.map_or_else(|| "not installed".to_owned(), |t| t.description)
                );
                println!(
                    "Managed: {}",
                    managed.map_or_else(|| "not installed".to_owned(), |t| t.description)
                );
                if let Ok(dir) = ss_core::official_minecraft_dir() {
                    println!("MC dir:  {}", dir.display());
                }
            }
            OfficialCmd::Install { force_managed } => {
                let (tx, mut rx) = mpsc::unbounded_channel();
                let printer = tokio::spawn(async move {
                    while let Some(ev) = rx.recv().await {
                        print_event(&ev);
                    }
                });
                let target = core.ensure_official_launcher(force_managed, tx).await?;
                let _ = printer.await;
                println!(
                    "Official Minecraft Launcher ready: {} (managed={})",
                    target.description, target.managed
                );
            }
        },
        HeadlessCmd::Reminet { cmd } => match cmd {
            ReminetCmd::Status { instance_id } => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&core.reminet_status(&instance_id))?
                );
            }
            ReminetCmd::Login {
                instance_id,
                username,
                force_login,
            } => {
                let mc_uuid = match username {
                    Some(u) => core.resolve_minecraft_profile(&u).await?.uuid,
                    None => core
                        .active_minecraft_identity()
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "No Minecraft profile detected; pass --username <minecraft_name>"
                            )
                        })?
                        .uuid,
                };
                let pending = core
                    .begin_reminet_login(&instance_id, &mc_uuid, force_login)
                    .await?;
                println!(
                    "Open in browser to sign in to RemiNET:\n{}",
                    pending.auth_url
                );
                let _ = crate::open_ext::open_target(&pending.auth_url);
                let code = pending.callback_rx.await??;
                let receipt = core
                    .complete_reminet_login(&instance_id, &pending.params, &code)
                    .await?;
                println!("{}", serde_json::to_string_pretty(&receipt)?);
            }
        },
    }
    Ok(())
}

fn parse_loader_family(s: &str) -> Result<LoaderFamily> {
    match s.to_ascii_lowercase().as_str() {
        "vanilla" => Ok(LoaderFamily::Vanilla),
        "neoforge" => Ok(LoaderFamily::NeoForge),
        "fabric" => Ok(LoaderFamily::Fabric),
        "quilt" => Ok(LoaderFamily::Quilt),
        "forge" => Ok(LoaderFamily::Forge),
        other => {
            bail!("unsupported loader '{other}' (expected vanilla, neoforge, fabric, quilt, forge)")
        }
    }
}

fn print_event(ev: &LauncherEvent) {
    match ev {
        LauncherEvent::Progress {
            stage,
            fraction,
            detail,
            ..
        } => eprintln!("[{:3.0}%] {stage}: {detail}", fraction * 100.0),
        LauncherEvent::PackSynced {
            pack_version,
            downloaded,
            cached,
            patch_actions,
            ..
        } => eprintln!(
            "[pack] synced {pack_version} (downloaded={downloaded}, cached={cached}, patches={patch_actions})"
        ),
        LauncherEvent::GameStarted { pid, .. } => {
            eprintln!("[game] started (pid={pid:?})");
        }
        LauncherEvent::GameLog { record, .. } => {
            println!(
                "[{} {}] {}",
                record.level.as_str(),
                record.thread,
                record.message
            );
        }
        LauncherEvent::GameExited {
            exit_code,
            diagnosis,
            ..
        } => {
            eprintln!("[game] exited with code {exit_code}");
            if let Some(d) = diagnosis {
                eprintln!("[crash] {}: {}", d.category, d.summary);
                eprintln!("[hint]  {}", d.suggestion);
            }
        }
        LauncherEvent::Error { message, .. } => eprintln!("[error] {message}"),
    }
}
