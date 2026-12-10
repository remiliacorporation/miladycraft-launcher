use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use chrono::{SecondsFormat, Utc};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use ss_net::NetClient;
use ss_store::{FileLock, atomic_write_json, rename_with_retry};
use ss_types::safe_join;

/// Official Mojang standalone zero-admin downloads.
pub const MOJANG_WIN_EXE_URL: &str = "https://launcher.mojang.com/download/Minecraft.exe";
pub const MOJANG_MAC_DMG_URL: &str = "https://launcher.mojang.com/download/Minecraft.dmg";
pub const MOJANG_LINUX_TGZ_URL: &str = "https://launcher.mojang.com/download/Minecraft.tar.gz";
pub const OFFICIAL_MINECRAFT_DOWNLOAD_URL: &str = "https://www.minecraft.net/download";

/// Public display profile detected read-only from `.minecraft/launcher_accounts*.json`
/// (never reads tokens or credentials).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfficialMinecraftProfile {
    pub uuid: String,
    pub username: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OfficialLauncherKind {
    Executable(PathBuf),
    WindowsStoreApp(String),
    MacOsApp(PathBuf),
    Flatpak(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfficialLauncherTarget {
    pub description: String,
    pub managed: bool,
    pub kind: OfficialLauncherKind,
}

#[derive(Debug, Clone)]
pub struct OfficialInstallProgress {
    pub stage: String,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct OfficialProfileSpec {
    pub profile_key: String,
    pub name: String,
    pub version_id: String,
    pub game_dir: PathBuf,
    pub java_executable: PathBuf,
    pub java_args: Vec<String>,
    pub icon_png: Option<Vec<u8>>,
    pub resolution: Option<(u32, u32)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OfficialLaunchReceipt {
    pub minecraft_dir: PathBuf,
    pub profile_key: String,
    pub profile_name: String,
    pub version_id: String,
    pub game_dir: PathBuf,
    pub java_executable: PathBuf,
    pub java_major: u32,
    pub updated_profile_files: Vec<PathBuf>,
    pub launcher_opened: bool,
    pub launcher_target: Option<String>,
    pub launcher_managed: bool,
    pub launcher_already_running: bool,
    pub pack_version: Option<String>,
}

/// Directory where our launcher stores a managed standalone copy of Mojang's official launcher
/// on fresh machines that do not already have it installed.
pub fn managed_official_launcher_dir(data_root: &Path) -> PathBuf {
    data_root.join("official-launcher")
}

/// Resolves the OS-standard Official Minecraft Launcher data directory:
/// - Windows: `%APPDATA%\.minecraft`
/// - macOS: `~/Library/Application Support/minecraft`
/// - Linux/BSD: `~/.minecraft`
pub fn official_minecraft_dir() -> Result<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("APPDATA")
            && !appdata.is_empty()
        {
            return Ok(PathBuf::from(appdata).join(".minecraft"));
        }
        let base = directories::BaseDirs::new()
            .ok_or_else(|| anyhow!("failed to resolve %APPDATA% for .minecraft"))?;
        Ok(base.data_dir().join(".minecraft"))
    }
    #[cfg(target_os = "macos")]
    {
        let base = directories::BaseDirs::new()
            .ok_or_else(|| anyhow!("failed to resolve macOS Application Support directory"))?;
        Ok(base.data_dir().join("minecraft"))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let base = directories::BaseDirs::new()
            .ok_or_else(|| anyhow!("failed to resolve home directory for .minecraft"))?;
        Ok(base.home_dir().join(".minecraft"))
    }
}

/// Windows Shell AppUserModelID URI for the Microsoft Store / Xbox App Official Minecraft Launcher.
#[cfg(any(target_os = "windows", test))]
const WINDOWS_STORE_LAUNCHER_URI: &str =
    r"shell:AppsFolder\Microsoft.4297127D64EC6_8wekyb3d8bbwe!Minecraft";

/// Returns true when `exe` sits inside a Microsoft GDK / Xbox Gaming Services packaged directory
/// (containing `MicrosoftGame.Config` or `gamelaunchhelper.exe`).
///
/// Inside `C:\XboxGames\Minecraft Launcher\Content\`, `Minecraft.exe` is Gaming Services-encrypted
/// (`Access denied` to direct readers) and MUST NOT be spawned directly via `CreateProcess`, which
/// triggers Windows' "Unsupported 16-Bit Application" dialog; activate the Store package via
/// `shell:AppsFolder\Microsoft.4297127D64EC6_8wekyb3d8bbwe!Minecraft` instead.
#[cfg(any(target_os = "windows", test))]
fn is_gdk_packaged_exe(exe: &Path) -> bool {
    let Some(parent) = exe.parent() else {
        return false;
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.eq_ignore_ascii_case("MicrosoftGame.Config")
            || name.eq_ignore_ascii_case("gamelaunchhelper.exe")
        {
            return true;
        }
    }
    false
}

/// Detects an already-installed system Official Minecraft Launcher on Windows, macOS, or Linux.
pub fn detect_official_launcher() -> Option<OfficialLauncherTarget> {
    #[cfg(target_os = "windows")]
    {
        let store_target = || OfficialLauncherTarget {
            description: "Microsoft Store Minecraft Launcher".to_owned(),
            managed: false,
            kind: OfficialLauncherKind::WindowsStoreApp(WINDOWS_STORE_LAUNCHER_URI.to_owned()),
        };

        // 1. Prefer the Microsoft Store / Xbox App package when actively installed.
        //    Never spawn `C:\XboxGames\Minecraft Launcher\Content\Minecraft.exe` directly:
        //    it is GDK-encrypted and must be activated through the Windows Shell / GameLaunchHelper.
        let xbox_content = PathBuf::from(r"C:\XboxGames\Minecraft Launcher\Content");
        if xbox_content.join("gamelaunchhelper.exe").is_file()
            || xbox_content.join("appxmanifest.xml").is_file()
            || xbox_content.join("MicrosoftGame.Config").is_file()
        {
            return Some(store_target());
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let local_root = PathBuf::from(&local);
            let windows_apps_alias = local_root
                .join("Microsoft")
                .join("WindowsApps")
                .join("Minecraft.exe");
            if fs::symlink_metadata(&windows_apps_alias).is_ok() {
                return Some(store_target());
            }
            let store_pkg = local_root
                .join("Packages")
                .join("Microsoft.4297127D64EC6_8wekyb3d8bbwe");
            let has_store_accounts = official_minecraft_dir()
                .ok()
                .is_some_and(|mc| mc.join("launcher_accounts_microsoft_store.json").is_file());
            if store_pkg.join("LocalState").is_dir() || (store_pkg.is_dir() && has_store_accounts) {
                return Some(store_target());
            }
        }

        // 2. Classic Win32 standalone Official Minecraft Launcher installs (PE-validated).
        for path in [
            PathBuf::from(r"C:\Program Files (x86)\Minecraft Launcher\MinecraftLauncher.exe"),
            PathBuf::from(r"C:\Program Files\Minecraft Launcher\MinecraftLauncher.exe"),
        ] {
            if !is_gdk_packaged_exe(&path) && is_valid_pe_executable(&path) {
                return Some(OfficialLauncherTarget {
                    description: path.display().to_string(),
                    managed: false,
                    kind: OfficialLauncherKind::Executable(path),
                });
            }
        }

        // 3. Fallback: Store package directory exists without LocalState yet.
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let store_pkg = PathBuf::from(local)
                .join("Packages")
                .join("Microsoft.4297127D64EC6_8wekyb3d8bbwe");
            if store_pkg.is_dir() {
                return Some(store_target());
            }
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        let mut candidates = vec![PathBuf::from("/Applications/Minecraft.app")];
        if let Some(base) = directories::BaseDirs::new() {
            candidates.push(base.home_dir().join("Applications/Minecraft.app"));
        }
        for path in candidates {
            if path.join("Contents/Info.plist").is_file() {
                return Some(OfficialLauncherTarget {
                    description: path.display().to_string(),
                    managed: false,
                    kind: OfficialLauncherKind::MacOsApp(path),
                });
            }
        }
        None
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(path) = find_in_path("minecraft-launcher") {
            return Some(OfficialLauncherTarget {
                description: path.display().to_string(),
                managed: false,
                kind: OfficialLauncherKind::Executable(path),
            });
        }
        for candidate in [
            "/usr/bin/minecraft-launcher",
            "/usr/local/bin/minecraft-launcher",
            "/opt/minecraft-launcher/minecraft-launcher",
        ] {
            let p = PathBuf::from(candidate);
            if p.is_file() {
                return Some(OfficialLauncherTarget {
                    description: p.display().to_string(),
                    managed: false,
                    kind: OfficialLauncherKind::Executable(p),
                });
            }
        }
        let mut flatpak_dirs = vec![PathBuf::from("/var/lib/flatpak/app/com.mojang.Minecraft")];
        if let Some(base) = directories::BaseDirs::new() {
            flatpak_dirs.push(
                base.home_dir()
                    .join(".local/share/flatpak/app/com.mojang.Minecraft"),
            );
        }
        if flatpak_dirs.iter().any(|p| p.is_dir()) && find_in_path("flatpak").is_some() {
            return Some(OfficialLauncherTarget {
                description: "Flatpak (com.mojang.Minecraft)".to_owned(),
                managed: false,
                kind: OfficialLauncherKind::Flatpak("com.mojang.Minecraft".to_owned()),
            });
        }
        None
    }
}

/// Detects a managed standalone copy previously auto-installed into `<data_root>/official-launcher/`.
pub fn detect_managed_official_launcher(data_root: &Path) -> Option<OfficialLauncherTarget> {
    let dir = managed_official_launcher_dir(data_root);
    #[cfg(target_os = "windows")]
    {
        let exe = dir.join("Minecraft.exe");
        if is_valid_pe_executable(&exe) {
            return Some(OfficialLauncherTarget {
                description: format!("{} (managed)", exe.display()),
                managed: true,
                kind: OfficialLauncherKind::Executable(exe),
            });
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        let app = dir.join("Minecraft.app");
        if app.join("Contents/Info.plist").is_file() {
            return Some(OfficialLauncherTarget {
                description: format!("{} (managed)", app.display()),
                managed: true,
                kind: OfficialLauncherKind::MacOsApp(app),
            });
        }
        None
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let exe = dir.join("minecraft-launcher").join("minecraft-launcher");
        if is_valid_elf_executable(&exe) {
            return Some(OfficialLauncherTarget {
                description: format!("{} (managed)", exe.display()),
                managed: true,
                kind: OfficialLauncherKind::Executable(exe),
            });
        }
        None
    }
}

/// Detects either an existing system Official Minecraft Launcher (preferred so existing Microsoft
/// logins are reused immediately) or a managed auto-installed copy inside `data_root`.
pub fn detect_official_launcher_with_managed(data_root: &Path) -> Option<OfficialLauncherTarget> {
    detect_official_launcher().or_else(|| detect_managed_official_launcher(data_root))
}

/// Ensures an Official Minecraft Launcher is available on this machine — preferring any existing
/// system install (unless `force_managed` is true), and otherwise automatically downloading and
/// installing Mojang's official zero-admin standalone launcher into `<data_root>/official-launcher/`.
///
/// - **Windows:** downloads Mojang-signed standalone `Minecraft.exe` (`asInvoker`, ~3.2 MB, zero UAC/Store).
/// - **macOS:** downloads `Minecraft.dmg` (~2.5 MB), mounts read-only via `hdiutil`, copies notarized
///   `Minecraft.app` via `ditto` into `<data_root>/official-launcher/Minecraft.app`, and detaches cleanly.
/// - **Linux (`x86_64`):** downloads `Minecraft.tar.gz` (~1.1 MB) and extracts `minecraft-launcher`
///   with `0755` permissions (zero `sudo`/Flatpak).
/// - **Linux (`aarch64`):** returns a clear error because Mojang does not ship an official Linux ARM64 launcher.
pub async fn ensure_official_launcher_installed<F>(
    net: &NetClient,
    data_root: &Path,
    force_managed: bool,
    on_progress: F,
) -> Result<OfficialLauncherTarget>
where
    F: Fn(OfficialInstallProgress) + Send + Sync + 'static,
{
    if !force_managed && let Some(found) = detect_official_launcher_with_managed(data_root) {
        return Ok(found);
    }
    if let Some(managed) = detect_managed_official_launcher(data_root) {
        return Ok(managed);
    }

    let lock_dir = data_root.join("cache").join("locks");
    fs::create_dir_all(&lock_dir)?;
    let _lock = FileLock::acquire(&lock_dir.join("official-launcher-install.lock"))?;

    // Double-check after acquiring lock in case another task finished installing.
    if let Some(managed) = detect_managed_official_launcher(data_root) {
        return Ok(managed);
    }

    let install_dir = managed_official_launcher_dir(data_root);
    fs::create_dir_all(&install_dir)?;

    #[cfg(target_os = "windows")]
    {
        let staging = install_dir.join("Minecraft.exe.download");
        let final_exe = install_dir.join("Minecraft.exe");
        let approx_total = 3_400_000_u64;
        let downloaded = Arc::new(AtomicU64::new(0));
        on_progress(OfficialInstallProgress {
            stage: "Downloading Minecraft Launcher".to_owned(),
            downloaded_bytes: 0,
            total_bytes: approx_total,
        });
        let dl_counter = Arc::clone(&downloaded);
        net.download_to_path(
            &[MOJANG_WIN_EXE_URL.to_owned()],
            &staging,
            None,
            move |chunk| {
                let so_far = dl_counter.fetch_add(chunk, Ordering::Relaxed) + chunk;
                on_progress(OfficialInstallProgress {
                    stage: "Downloading Minecraft Launcher".to_owned(),
                    downloaded_bytes: so_far.min(approx_total),
                    total_bytes: approx_total,
                });
            },
        )
        .await
        .context("failed to download official Minecraft Launcher (Minecraft.exe) from Mojang")?;

        if !is_valid_pe_executable(&staging) {
            let _ = fs::remove_file(&staging);
            bail!("downloaded Minecraft.exe is not a valid Windows executable");
        }
        rename_with_retry(&staging, &final_exe)?;
        Ok(OfficialLauncherTarget {
            description: format!("{} (managed)", final_exe.display()),
            managed: true,
            kind: OfficialLauncherKind::Executable(final_exe),
        })
    }

    #[cfg(target_os = "macos")]
    {
        let tmp = tempfile::tempdir().context("failed to create temp dir for Minecraft.dmg")?;
        let dmg_path = tmp.path().join("Minecraft.dmg");
        let mount_point = tmp.path().join("mnt");
        fs::create_dir_all(&mount_point)?;

        let approx_total = 2_700_000_u64;
        let downloaded = Arc::new(AtomicU64::new(0));
        let progress_ref = Arc::new(on_progress);
        progress_ref(OfficialInstallProgress {
            stage: "Downloading Minecraft Launcher".to_owned(),
            downloaded_bytes: 0,
            total_bytes: approx_total,
        });
        let progress_dl = Arc::clone(&progress_ref);
        let dl_counter = Arc::clone(&downloaded);
        net.download_to_path(
            &[MOJANG_MAC_DMG_URL.to_owned()],
            &dmg_path,
            None,
            move |chunk| {
                let so_far = dl_counter.fetch_add(chunk, Ordering::Relaxed) + chunk;
                progress_dl(OfficialInstallProgress {
                    stage: "Downloading Minecraft Launcher".to_owned(),
                    downloaded_bytes: so_far.min(approx_total),
                    total_bytes: approx_total,
                });
            },
        )
        .await
        .context("failed to download official Minecraft Launcher (Minecraft.dmg) from Mojang")?;

        progress_ref(OfficialInstallProgress {
            stage: "Installing Minecraft Launcher".to_owned(),
            downloaded_bytes: approx_total,
            total_bytes: approx_total,
        });

        // Prefer `~/Applications/Minecraft.app` so LaunchServices / Spotlight index it
        // cleanly and Mojang's built-in updater has full user write permission.
        let target_parent = directories::BaseDirs::new()
            .map(|b| b.home_dir().join("Applications"))
            .filter(|dir| fs::create_dir_all(dir).is_ok())
            .unwrap_or_else(|| install_dir.clone());
        let final_app = target_parent.join("Minecraft.app");
        let staging_app = target_parent.join(".Minecraft.app.staging");
        let dmg_clone = dmg_path.clone();
        let mnt_clone = mount_point.clone();
        let staging_clone = staging_app.clone();
        let final_clone = final_app.clone();

        tokio::task::spawn_blocking(move || -> Result<()> {
            if staging_clone.exists() {
                let _ = fs::remove_dir_all(&staging_clone);
            }
            let attach = Command::new("hdiutil")
                .args(["attach", "-nobrowse", "-readonly", "-mountpoint"])
                .arg(&mnt_clone)
                .arg(&dmg_clone)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .context("failed to invoke hdiutil to mount Minecraft.dmg")?;
            if !attach.status.success() {
                bail!(
                    "hdiutil attach failed: {}",
                    String::from_utf8_lossy(&attach.stderr).trim()
                );
            }

            let copy_res = (|| -> Result<()> {
                let src_app = mnt_clone.join("Minecraft.app");
                if !src_app.join("Contents/Info.plist").is_file() {
                    bail!("mounted Minecraft.dmg did not contain Minecraft.app");
                }
                let ditto = Command::new("ditto")
                    .arg(&src_app)
                    .arg(&staging_clone)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .output()
                    .context("failed to copy Minecraft.app with ditto")?;
                if !ditto.status.success() {
                    bail!(
                        "ditto failed copying Minecraft.app: {}",
                        String::from_utf8_lossy(&ditto.stderr).trim()
                    );
                }
                let exe = resolve_macos_bundle_executable(&staging_clone);
                if !exe.is_file() {
                    bail!(
                        "copied Minecraft.app is missing executable {}",
                        exe.display()
                    );
                }
                // Strip any inherited quarantine flag before moving into place.
                let _ = Command::new("/usr/bin/xattr")
                    .args(["-dr", "com.apple.quarantine"])
                    .arg(&staging_clone)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                Ok(())
            })();

            // Always detach the DMG even if copying failed.
            let _ = Command::new("hdiutil")
                .args(["detach", "-force"])
                .arg(&mnt_clone)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();

            copy_res?;

            if final_clone.exists() {
                let _ = fs::remove_dir_all(&final_clone);
            }
            rename_with_retry(&staging_clone, &final_clone)?;
            Ok(())
        })
        .await??;

        Ok(OfficialLauncherTarget {
            description: format!("{} (managed)", final_app.display()),
            managed: true,
            kind: OfficialLauncherKind::MacOsApp(final_app),
        })
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if !cfg!(target_arch = "x86_64") {
            let _ = (net, on_progress);
            bail!(
                "Mojang does not publish an official Minecraft Launcher binary for Linux {}. Set a Microsoft client ID in Options > Advanced for native direct login.",
                std::env::consts::ARCH
            );
        }

        let tmp = tempfile::tempdir().context("failed to create temp dir for Minecraft.tar.gz")?;
        let tgz_path = tmp.path().join("Minecraft.tar.gz");
        let approx_total = 1_150_000_u64;
        let downloaded = Arc::new(AtomicU64::new(0));
        let progress_ref = Arc::new(on_progress);
        progress_ref(OfficialInstallProgress {
            stage: "Downloading Minecraft Launcher".to_owned(),
            downloaded_bytes: 0,
            total_bytes: approx_total,
        });
        let progress_dl = Arc::clone(&progress_ref);
        let dl_counter = Arc::clone(&downloaded);
        net.download_to_path(
            &[MOJANG_LINUX_TGZ_URL.to_owned()],
            &tgz_path,
            None,
            move |chunk| {
                let so_far = dl_counter.fetch_add(chunk, Ordering::Relaxed) + chunk;
                progress_dl(OfficialInstallProgress {
                    stage: "Downloading Minecraft Launcher".to_owned(),
                    downloaded_bytes: so_far.min(approx_total),
                    total_bytes: approx_total,
                });
            },
        )
        .await
        .context("failed to download official Minecraft Launcher (Minecraft.tar.gz) from Mojang")?;

        progress_ref(OfficialInstallProgress {
            stage: "Installing Minecraft Launcher".to_owned(),
            downloaded_bytes: approx_total,
            total_bytes: approx_total,
        });

        let install_dir_clone = install_dir.clone();
        let tgz_clone = tgz_path.clone();
        let final_exe = tokio::task::spawn_blocking(move || {
            extract_linux_official_tar_gz(&tgz_clone, &install_dir_clone)
        })
        .await??;

        Ok(OfficialLauncherTarget {
            description: format!("{} (managed)", final_exe.display()),
            managed: true,
            kind: OfficialLauncherKind::Executable(final_exe),
        })
    }
}

/// Safely extracts Mojang's official Linux `Minecraft.tar.gz` archive into `install_dir`,
/// validating archive paths against traversal, verifying the ELF header, and setting `0755`.
pub fn extract_linux_official_tar_gz(tgz_path: &Path, install_dir: &Path) -> Result<PathBuf> {
    let staging = install_dir.join(".staging-linux");
    if staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    fs::create_dir_all(&staging)?;

    let file =
        File::open(tgz_path).with_context(|| format!("failed to open {}", tgz_path.display()))?;
    let gz = GzDecoder::new(file);
    let mut archive = tar::Archive::new(gz);

    for entry_res in archive.entries()? {
        let mut entry = entry_res?;
        let kind = entry.header().entry_type();
        let rel = entry.path()?.to_path_buf();
        let rel_norm = rel.to_string_lossy().replace('\\', "/");
        let trimmed = rel_norm.trim_start_matches("./").trim_end_matches('/');
        if trimmed.is_empty() || trimmed == "." {
            continue;
        }
        let dest = safe_join(&staging, trimmed)?;
        if kind.is_dir() {
            fs::create_dir_all(&dest)?;
        } else if kind.is_file() {
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out = File::create(&dest)?;
            std::io::copy(&mut entry, &mut out)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(mode) = entry.header().mode() {
                    let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(mode));
                }
            }
        }
    }

    let staged_bundle = staging.join("minecraft-launcher");
    let staged_exe = staged_bundle.join("minecraft-launcher");
    if !is_valid_elf_executable(&staged_exe) {
        let _ = fs::remove_dir_all(&staging);
        bail!("extracted Minecraft.tar.gz did not contain a valid minecraft-launcher ELF binary");
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&staged_exe, fs::Permissions::from_mode(0o755))?;
    }

    let final_bundle = install_dir.join("minecraft-launcher");
    if final_bundle.exists() {
        let _ = fs::remove_dir_all(&final_bundle);
    }
    rename_with_retry(&staged_bundle, &final_bundle)?;
    let _ = fs::remove_dir_all(&staging);

    Ok(final_bundle.join("minecraft-launcher"))
}

#[cfg(any(target_os = "windows", test))]
fn is_valid_pe_executable(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let Ok(meta) = f.metadata() else {
        return false;
    };
    if meta.len() < 64 * 1024 {
        return false;
    }
    let mut magic = [0u8; 2];
    f.read_exact(&mut magic).is_ok() && magic == *b"MZ"
}

fn is_valid_elf_executable(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).is_ok() && magic == [0x7F, b'E', b'L', b'F']
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn find_in_path(bin: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(bin);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// Prefers `javaw.exe` beside `java.exe` on Windows so the Official Minecraft Launcher
/// starts Minecraft cleanly without opening an extra console window.
pub fn resolve_gui_java_executable(java_exe: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let javaw = java_exe.with_file_name("javaw.exe");
        if javaw.is_file() {
            return javaw;
        }
    }
    java_exe.to_path_buf()
}

/// Formats JVM flags for Mojang's `launcher_profiles.json` `javaArgs` string.
pub fn format_official_java_args(args: &[String]) -> String {
    args.iter()
        .filter(|a| !a.trim().is_empty())
        .map(|arg| {
            if arg.chars().any(char::is_whitespace) {
                format!("\"{}\"", arg.replace('"', "\\\""))
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Writes a dedicated 1-level `inheritsFrom`-compatible custom version JSON at
/// `<dot_minecraft>/versions/<target_id>/<target_id>.json` cloned from `base_version_id`
/// with `--quickPlayMultiplayer <server>` appended to `arguments.game` so Mojang's
/// Official Minecraft Launcher joins the server directly on launch without mutating the
/// shared base NeoForge/Fabric/Vanilla version JSON.
///
/// If `custom_version_id == base_version_id`, `-quickplay` is appended so the base version
/// JSON is never overwritten. Also copies the parent client JAR into the custom version
/// directory when missing or size-mismatched so Mojang's launcher skips re-downloading it.
pub fn write_official_quick_play_version_json(
    dot_minecraft: &Path,
    base_version_id: &str,
    custom_version_id: &str,
    quick_play_server: &str,
) -> Result<String> {
    let server = quick_play_server.trim();
    if server.is_empty() {
        bail!("quick_play_server must not be empty");
    }
    let versions_dir = dot_minecraft.join("versions");
    let base_dir = safe_join(&versions_dir, base_version_id)?;
    let base_json_path = base_dir.join(format!("{base_version_id}.json"));
    let base_bytes = fs::read(&base_json_path).with_context(|| {
        format!(
            "failed to read base version JSON {}",
            base_json_path.display()
        )
    })?;
    let trimmed = base_bytes
        .strip_prefix(&[0xEF, 0xBB, 0xBF])
        .unwrap_or(&base_bytes);
    let mut doc: Value = serde_json::from_slice(trimmed).with_context(|| {
        format!(
            "base version JSON {} is invalid JSON",
            base_json_path.display()
        )
    })?;

    let target_id = if custom_version_id.trim() == base_version_id.trim() {
        format!("{}-quickplay", custom_version_id.trim())
    } else {
        custom_version_id.trim().to_owned()
    };
    let target_dir = safe_join(&versions_dir, &target_id)?;
    fs::create_dir_all(&target_dir)?;

    let inherits_from = doc
        .get("inheritsFrom")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    let obj = doc
        .as_object_mut()
        .ok_or_else(|| anyhow!("base version JSON root must be an object"))?;
    obj.insert("id".to_owned(), Value::String(target_id.clone()));

    let is_legacy_minecraft_args =
        obj.get("arguments").is_none() && obj.get("minecraftArguments").is_some();
    if is_legacy_minecraft_args {
        let (host, port) = split_host_port(server);
        if let Some(raw) = obj.get("minecraftArguments").and_then(Value::as_str) {
            let mut tokens: Vec<String> = Vec::new();
            let mut iter = raw.split_whitespace();
            while let Some(tok) = iter.next() {
                if tok == "--server" || tok == "--port" {
                    let _ = iter.next();
                    continue;
                }
                tokens.push(tok.to_owned());
            }
            tokens.push("--server".to_owned());
            tokens.push(host.to_owned());
            if let Some(p) = port {
                tokens.push("--port".to_owned());
                tokens.push(p.to_owned());
            }
            obj.insert(
                "minecraftArguments".to_owned(),
                Value::String(tokens.join(" ")),
            );
        }
    } else {
        let arguments = obj
            .entry("arguments")
            .or_insert_with(|| Value::Object(Map::new()));
        if !arguments.is_object() {
            *arguments = Value::Object(Map::new());
        }
        let args_obj = arguments
            .as_object_mut()
            .ok_or_else(|| anyhow!("arguments field must be an object"))?;
        let game = args_obj
            .entry("game")
            .or_insert_with(|| Value::Array(Vec::new()));
        if !game.is_array() {
            *game = Value::Array(Vec::new());
        }
        let game_arr = game
            .as_array_mut()
            .ok_or_else(|| anyhow!("arguments.game must be an array"))?;

        let mut cleaned = Vec::with_capacity(game_arr.len() + 2);
        let mut skip_next = false;
        for entry in game_arr.drain(..) {
            if skip_next {
                skip_next = false;
                continue;
            }
            if entry.as_str() == Some("--quickPlayMultiplayer") {
                skip_next = true;
                continue;
            }
            cleaned.push(entry);
        }
        cleaned.push(Value::String("--quickPlayMultiplayer".to_owned()));
        cleaned.push(Value::String(server.to_owned()));
        *game_arr = cleaned;
    }

    let target_jar = target_dir.join(format!("{target_id}.jar"));
    let mut jar_candidates = vec![base_dir.join(format!("{base_version_id}.jar"))];
    if let Some(parent) = inherits_from.as_deref()
        && let Ok(parent_dir) = safe_join(&versions_dir, parent)
    {
        jar_candidates.push(parent_dir.join(format!("{parent}.jar")));
    }
    if let Some(src_jar) = jar_candidates.iter().find(|p| p.is_file()) {
        let same_size = fs::metadata(src_jar)
            .ok()
            .zip(fs::metadata(&target_jar).ok())
            .is_some_and(|(a, b)| a.len() == b.len() && a.len() > 0);
        if !same_size {
            let tmp_jar = target_dir.join(format!("{target_id}.jar.tmp"));
            if fs::copy(src_jar, &tmp_jar).is_ok() {
                let _ = rename_with_retry(&tmp_jar, &target_jar);
            }
        }
    }

    let target_json_path = target_dir.join(format!("{target_id}.json"));
    atomic_write_json(&target_json_path, &doc)?;
    Ok(target_id)
}

fn split_host_port(addr: &str) -> (&str, Option<&str>) {
    if let Some(rest) = addr.strip_prefix('[')
        && let Some((host, tail)) = rest.split_once(']')
    {
        let port = tail.strip_prefix(':').filter(|p| !p.is_empty());
        return (host, port);
    }
    if let Some((host, port)) = addr.rsplit_once(':')
        && !host.contains(':')
        && !port.is_empty()
        && port.chars().all(|c| c.is_ascii_digit())
    {
        return (host, Some(port));
    }
    (addr, None)
}

/// Atomically upserts a single custom installation entry inside `.minecraft/launcher_profiles.json`
/// (and `launcher_profiles_microsoft_store.json` if already present), preserving every existing
/// user profile, launcher setting, and unknown top-level field.
pub fn upsert_official_profile(
    dot_minecraft: &Path,
    spec: &OfficialProfileSpec,
) -> Result<Vec<PathBuf>> {
    fs::create_dir_all(dot_minecraft).with_context(|| {
        format!(
            "failed to create Official Minecraft directory {}",
            dot_minecraft.display()
        )
    })?;

    let mut targets = vec![dot_minecraft.join("launcher_profiles.json")];
    let ms_store_profiles = dot_minecraft.join("launcher_profiles_microsoft_store.json");
    if ms_store_profiles.is_file() {
        targets.push(ms_store_profiles);
    }

    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let icon_data_uri = spec.icon_png.as_deref().map(|png| {
        format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(png)
        )
    });
    let game_dir_str = clean_native_path(&spec.game_dir);
    let java_dir_str = clean_native_path(&spec.java_executable);
    let java_args_str = format_official_java_args(&spec.java_args);

    let mut updated = Vec::with_capacity(targets.len());
    for path in targets {
        let mut root: Value = if path.is_file() {
            let bytes =
                fs::read(&path).with_context(|| format!("failed to read {}", path.display()))?;
            let json_bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
            if json_bytes.iter().all(u8::is_ascii_whitespace) {
                json!({ "profiles": {}, "settings": {}, "version": 3 })
            } else {
                serde_json::from_slice(json_bytes).with_context(|| {
                    format!(
                        "{} contains invalid JSON; refusing to overwrite",
                        path.display()
                    )
                })?
            }
        } else {
            json!({ "profiles": {}, "settings": {}, "version": 3 })
        };

        let root_obj = root
            .as_object_mut()
            .ok_or_else(|| anyhow!("{} root JSON must be an object", path.display()))?;
        let profiles_val = root_obj
            .entry("profiles")
            .or_insert_with(|| Value::Object(Map::new()));
        if !profiles_val.is_object() {
            bail!(
                "{} has a non-object 'profiles' field; refusing to overwrite",
                path.display()
            );
        }
        let profiles_map = profiles_val
            .as_object_mut()
            .ok_or_else(|| anyhow!("missing profiles object"))?;

        let existing_created = profiles_map
            .get(&spec.profile_key)
            .and_then(|v| v.get("created"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);

        let mut entry = Map::new();
        entry.insert(
            "created".to_owned(),
            Value::String(existing_created.unwrap_or_else(|| now.clone())),
        );
        entry.insert("gameDir".to_owned(), Value::String(game_dir_str.clone()));
        if let Some(icon) = &icon_data_uri {
            entry.insert("icon".to_owned(), Value::String(icon.clone()));
        }
        if !java_args_str.is_empty() {
            entry.insert("javaArgs".to_owned(), Value::String(java_args_str.clone()));
        }
        entry.insert("javaDir".to_owned(), Value::String(java_dir_str.clone()));
        entry.insert("lastUsed".to_owned(), Value::String(now.clone()));
        entry.insert(
            "lastVersionId".to_owned(),
            Value::String(spec.version_id.clone()),
        );
        entry.insert("name".to_owned(), Value::String(spec.name.clone()));
        if let Some((w, h)) = spec.resolution {
            entry.insert("resolution".to_owned(), json!({ "width": w, "height": h }));
        }
        entry.insert("type".to_owned(), Value::String("custom".to_owned()));

        profiles_map.insert(spec.profile_key.clone(), Value::Object(entry));

        atomic_write_json(&path, &root)?;
        updated.push(path);
    }

    Ok(updated)
}

/// Detects the active public Minecraft username & UUID (read-only metadata; never reads tokens)
/// from `.minecraft/launcher_accounts_microsoft_store.json` or `launcher_accounts.json`.
pub fn detect_official_minecraft_profile(dot_minecraft: &Path) -> Option<OfficialMinecraftProfile> {
    #[derive(Deserialize)]
    struct PublicAccountsFile {
        #[serde(rename = "activeAccountLocalId")]
        active_id: Option<String>,
        #[serde(default)]
        accounts: std::collections::BTreeMap<String, PublicAccountEntry>,
    }
    #[derive(Deserialize)]
    struct PublicAccountEntry {
        #[serde(rename = "minecraftProfile")]
        minecraft_profile: Option<PublicProfile>,
    }
    #[derive(Deserialize)]
    struct PublicProfile {
        id: String,
        name: String,
    }

    for filename in [
        "launcher_accounts_microsoft_store.json",
        "launcher_accounts.json",
    ] {
        let path = dot_minecraft.join(filename);
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let trimmed = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
        let Ok(parsed) = serde_json::from_slice::<PublicAccountsFile>(trimmed) else {
            continue;
        };
        let active_entry = parsed
            .active_id
            .as_deref()
            .and_then(|id| parsed.accounts.get(id))
            .or_else(|| {
                parsed
                    .accounts
                    .values()
                    .find(|a| a.minecraft_profile.is_some())
            });
        if let Some(prof) = active_entry.and_then(|e| e.minecraft_profile.as_ref())
            && let Ok(uuid) = uuid::Uuid::parse_str(prof.id.trim())
            && !prof.name.trim().is_empty()
        {
            return Some(OfficialMinecraftProfile {
                uuid: uuid.hyphenated().to_string(),
                username: prof.name.trim().to_owned(),
            });
        }
    }
    None
}

/// Returns true when a Windows process image name matches the Official Minecraft Launcher.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn is_official_windows_launcher_image(name: &std::ffi::OsStr) -> bool {
    name.eq_ignore_ascii_case("Minecraft.exe") || name.eq_ignore_ascii_case("MinecraftLauncher.exe")
}

/// Best-effort check whether an Official Minecraft Launcher process is currently open.
pub fn is_official_launcher_running() -> bool {
    #[cfg(target_os = "windows")]
    {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
        let mut sys = System::new();
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing(),
        );
        sys.processes()
            .values()
            .any(|proc_info| is_official_windows_launcher_image(proc_info.name()))
    }
    #[cfg(target_os = "macos")]
    {
        if Command::new("/usr/bin/pgrep")
            .args(["-f", r"Minecraft\.app/Contents/MacOS/launcher"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
        {
            return true;
        }
        for name in ["Minecraft", "Minecraft Launcher"] {
            if Command::new("/usr/bin/pgrep")
                .args(["-x", name])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
            {
                return true;
            }
        }
        false
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        Command::new("pgrep")
            .args(["-x", "minecraft-launcher"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
}

/// Recovery helper when `.minecraft/launcher_profiles.json` is corrupt JSON: renames the corrupt
/// file aside with a timestamped `.bak` suffix and initializes a clean empty `launcher_profiles.json`.
pub fn backup_and_reset_official_profiles(dot_minecraft: &Path) -> Result<PathBuf> {
    fs::create_dir_all(dot_minecraft)?;
    let profiles_path = dot_minecraft.join("launcher_profiles.json");
    let stamp = Utc::now().format("%Y%m%d-%H%M%S");
    let backup_path = dot_minecraft.join(format!("launcher_profiles.json.bak-{stamp}"));
    if profiles_path.is_file() {
        rename_with_retry(&profiles_path, &backup_path)?;
    }
    atomic_write_json(
        &profiles_path,
        &json!({ "profiles": {}, "settings": {}, "version": 3 }),
    )?;
    Ok(backup_path)
}

/// Spawns a resolved Official Minecraft Launcher target detached in the background.
///
/// For managed standalone installs, sets `current_dir` to the launcher's own directory so Mojang's
/// self-updater keeps `game/` and `tools/` neatly inside `<data_root>/official-launcher/` and
/// passes `--workDir` when targeting an explicit `.minecraft` directory.
pub fn spawn_official_launcher_target(
    target: &OfficialLauncherTarget,
    work_dir: Option<&Path>,
    explicit_work_dir: bool,
) -> Result<String> {
    let pass_work_dir = work_dir.filter(|_| target.managed || explicit_work_dir);

    match &target.kind {
        OfficialLauncherKind::Executable(exe) => {
            #[cfg(target_os = "windows")]
            {
                if is_gdk_packaged_exe(exe) {
                    return spawn_windows_store_app(WINDOWS_STORE_LAUNCHER_URI)
                        .map(|()| "Microsoft Store Minecraft Launcher".to_owned());
                }
                if !is_valid_pe_executable(exe) {
                    bail!(
                        "Official Minecraft Launcher at {} is not a directly launchable Windows executable; install or launch the Microsoft Store Minecraft Launcher instead",
                        exe.display()
                    );
                }
            }
            let mut cmd = Command::new(exe);
            if let Some(parent) = exe.parent() {
                cmd.current_dir(parent);
            }
            if let Some(dir) = pass_work_dir {
                cmd.arg("--workDir").arg(clean_native_path(dir));
            }
            scrub_linux_appimage_env(&mut cmd);
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            cmd.spawn()
                .with_context(|| format!("failed to launch {}", exe.display()))?;
        }
        OfficialLauncherKind::WindowsStoreApp(app_uri) => {
            spawn_windows_store_app(app_uri)?;
        }
        OfficialLauncherKind::MacOsApp(app_bundle) => {
            // Mojang's Minecraft.app uses `~/Library/Application Support/minecraft` by default;
            // only pass `--args --workDir` when the user explicitly overrode the directory.
            let mac_work_dir = work_dir.filter(|_| explicit_work_dir);
            return launch_macos_official_app(app_bundle, target, mac_work_dir);
        }
        OfficialLauncherKind::Flatpak(app_id) => {
            let mut cmd = Command::new("flatpak");
            cmd.arg("run").arg(app_id);
            if let Some(dir) = pass_work_dir {
                cmd.arg("--workDir").arg(clean_native_path(dir));
            }
            scrub_linux_appimage_env(&mut cmd);
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .with_context(|| format!("failed to launch Flatpak {app_id}"))?;
        }
    }

    Ok(target.description.clone())
}

fn spawn_windows_store_app(app_uri: &str) -> Result<()> {
    let mut cmd = Command::new("explorer.exe");
    cmd.arg(app_uri)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd.spawn()
        .context("failed to open Microsoft Store Minecraft Launcher")?;
    Ok(())
}

/// Reveals the resolved Official Minecraft Launcher in Finder / Explorer / file manager
/// (helpful on Apple Silicon Macs where double-clicking `Minecraft.app` triggers Apple's
/// native Rosetta 2 install prompt with zero Terminal).
pub fn reveal_official_launcher_in_file_manager(data_root: &Path) -> Result<PathBuf> {
    let target = detect_official_launcher_with_managed(data_root)
        .ok_or_else(|| anyhow!("Official Minecraft Launcher is not installed yet"))?;
    let path = match target.kind {
        OfficialLauncherKind::MacOsApp(p) | OfficialLauncherKind::Executable(p) => p,
        OfficialLauncherKind::WindowsStoreApp(_) | OfficialLauncherKind::Flatpak(_) => {
            official_minecraft_dir()?
        }
    };

    #[cfg(target_os = "macos")]
    {
        let out = Command::new("/usr/bin/open")
            .arg("-R")
            .arg(&path)
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("failed to reveal {} in Finder", path.display()))?;
        if !out.status.success() {
            bail!(
                "Finder reveal failed for {}: {}",
                path.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let dir = path.parent().unwrap_or(&path);
        Command::new("explorer.exe")
            .arg(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()
            .with_context(|| format!("failed to open {}", dir.display()))?;
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let dir = path.parent().unwrap_or(&path);
        let mut cmd = Command::new("xdg-open");
        cmd.arg(dir);
        scrub_linux_appimage_env(&mut cmd);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("failed to open {}", dir.display()))?;
    }

    Ok(path)
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn scrub_linux_appimage_env(cmd: &mut Command) {
    let restored_ld = std::env::var("SYSTEM_LD_LIBRARY_PATH")
        .or_else(|_| std::env::var("ORIG_LD_LIBRARY_PATH"))
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());
    for key in [
        "APPIMAGE",
        "APPDIR",
        "ARGV0",
        "OWD",
        "LD_LIBRARY_PATH",
        "LD_PRELOAD",
        "QT_PLUGIN_PATH",
        "QT_QPA_PLATFORM_PLUGIN_PATH",
        "GTK_PATH",
        "GIO_EXTRA_MODULES",
    ] {
        cmd.env_remove(key);
    }
    if let Some(ld) = restored_ld {
        cmd.env("LD_LIBRARY_PATH", ld);
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn scrub_linux_appimage_env(_cmd: &mut Command) {}

#[cfg(target_os = "macos")]
fn is_apple_silicon_host() -> bool {
    ss_types::TargetPlatform::current().arch == ss_types::Arch::Arm64
}

#[cfg(target_os = "macos")]
fn is_rosetta2_installed() -> bool {
    if Path::new("/Library/Apple/usr/share/rosetta/rosetta").exists() {
        return true;
    }
    Command::new("/usr/bin/arch")
        .args(["-x86_64", "/usr/bin/true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(target_os = "macos")]
fn launch_macos_official_app(
    app_bundle: &Path,
    target: &OfficialLauncherTarget,
    mac_work_dir: Option<&Path>,
) -> Result<String> {
    use std::thread;
    use std::time::{Duration, Instant};

    let bundle_exe = resolve_macos_bundle_executable(app_bundle);
    if !bundle_exe.is_file() {
        bail!(
            "Official Minecraft Launcher bundle {} is incomplete (missing {})",
            app_bundle.display(),
            bundle_exe.display()
        );
    }

    if target.managed {
        let _ = Command::new("/usr/bin/xattr")
            .args(["-dr", "com.apple.quarantine"])
            .arg(app_bundle)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    let needs_rosetta = is_apple_silicon_host() && macho_binary_requires_x86_64(&bundle_exe);
    let rosetta_ready = !needs_rosetta || is_rosetta2_installed();

    // Launch the `.app` bundle directly via `/usr/bin/open` (without `-a`) and check its
    // exit status and stderr rather than ignoring failures from `.spawn()`.
    let mut open_cmd = Command::new("/usr/bin/open");
    open_cmd.arg(app_bundle);
    if let Some(dir) = mac_work_dir {
        open_cmd
            .arg("--args")
            .arg("--workDir")
            .arg(clean_native_path(dir));
    }
    let open_out = open_cmd.stdin(Stdio::null()).output().with_context(|| {
        format!(
            "failed to invoke /usr/bin/open for {}",
            app_bundle.display()
        )
    })?;

    if open_out.status.success() {
        if needs_rosetta && !rosetta_ready {
            thread::sleep(Duration::from_millis(350));
            if !is_official_launcher_running() {
                bail!(
                    "Mojang's official Minecraft Launcher (Minecraft.app) is Intel-only and requires Rosetta 2 on Apple Silicon. Click 'Reveal Minecraft.app' and double-click Minecraft to install Rosetta 2 (or run 'softwareupdate --install-rosetta --agree-to-license' in Terminal), then click PLAY again."
                );
            }
        }
        return Ok(target.description.clone());
    }

    let open_stderr = String::from_utf8_lossy(&open_out.stderr).trim().to_owned();
    let lower_err = open_stderr.to_ascii_lowercase();
    if (needs_rosetta && !rosetta_ready)
        || lower_err.contains("-10661")
        || lower_err.contains("bad cpu type")
        || lower_err.contains("rosetta")
    {
        bail!(
            "Mojang's official Minecraft Launcher (Minecraft.app) is Intel-only and requires Rosetta 2 on Apple Silicon ({open_stderr}). Click 'Reveal Minecraft.app' and double-click Minecraft to install Rosetta 2 (or run 'softwareupdate --install-rosetta --agree-to-license' in Terminal), then click PLAY again."
        );
    }

    tracing::warn!(
        app = %app_bundle.display(),
        status = %open_out.status,
        stderr = %open_stderr,
        "/usr/bin/open failed for Minecraft.app; falling back to direct bundle executable"
    );

    // Fallback: execute `<app>/Contents/MacOS/<executable>` directly when LaunchServices
    // refuses an unregistered bundle path or `--args`, probing briefly for early crash.
    let mut direct = Command::new(&bundle_exe);
    if let Some(parent) = bundle_exe.parent() {
        direct.current_dir(parent);
    }
    if let Some(dir) = mac_work_dir {
        direct.arg("--workDir").arg(clean_native_path(dir));
    }
    direct
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut child = direct.spawn().with_context(|| {
        format!(
            "failed to open {} via /usr/bin/open ({open_stderr}) or directly via {}",
            app_bundle.display(),
            bundle_exe.display()
        )
    })?;

    let deadline = Instant::now() + Duration::from_millis(800);
    loop {
        match child.try_wait()? {
            Some(status) if status.success() => {
                return Ok(format!("{} (direct)", target.description));
            }
            Some(status) => {
                let mut err_buf = String::new();
                if let Some(mut se) = child.stderr.take() {
                    let _ = se.read_to_string(&mut err_buf);
                }
                let direct_err = err_buf.trim();
                bail!(
                    "failed to open Official Minecraft Launcher {}: /usr/bin/open failed ({open_stderr}) and direct launch exited with {status}{}",
                    app_bundle.display(),
                    if direct_err.is_empty() {
                        String::new()
                    } else {
                        format!(": {direct_err}")
                    }
                );
            }
            None => {
                if Instant::now() >= deadline {
                    return Ok(format!("{} (direct)", target.description));
                }
                thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn launch_macos_official_app(
    app_bundle: &Path,
    _target: &OfficialLauncherTarget,
    _mac_work_dir: Option<&Path>,
) -> Result<String> {
    bail!(
        "cannot launch macOS bundle {} on this platform",
        app_bundle.display()
    )
}

/// Resolves the executable inside a macOS `.app` bundle using `Contents/Info.plist`'s
/// `CFBundleExecutable`, falling back to `Contents/MacOS/launcher`.
#[allow(dead_code)]
fn resolve_macos_bundle_executable(app_bundle: &Path) -> PathBuf {
    let plist_path = app_bundle.join("Contents/Info.plist");
    if let Ok(text) = fs::read_to_string(&plist_path)
        && let Some(exe_name) = extract_plist_string_value(&text, "CFBundleExecutable")
        && !exe_name.is_empty()
        && !exe_name.contains('/')
        && !exe_name.contains('\\')
    {
        return app_bundle.join("Contents/MacOS").join(exe_name);
    }
    app_bundle.join("Contents/MacOS/launcher")
}

#[allow(dead_code)]
fn extract_plist_string_value(plist_xml: &str, key: &str) -> Option<String> {
    let needle = format!("<key>{key}</key>");
    let start = plist_xml.find(&needle)?;
    let after_key = &plist_xml[start + needle.len()..];
    let str_open = after_key.find("<string>")?;
    let after_open = &after_key[str_open + "<string>".len()..];
    let str_close = after_open.find("</string>")?;
    Some(after_open[..str_close].trim().to_owned())
}

/// Returns `true` when `path` is a Mach-O executable that contains `x86_64` code
/// without an `arm64` slice (i.e. requires Rosetta 2 on Apple Silicon Macs).
#[allow(dead_code)]
fn macho_binary_requires_x86_64(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 4096];
    let Ok(n) = f.read(&mut buf) else {
        return false;
    };
    parse_macho_requires_x86_64(&buf[..n])
}

#[allow(dead_code)]
fn parse_macho_requires_x86_64(bytes: &[u8]) -> bool {
    const CPU_TYPE_X86_64: u32 = 0x0100_0007;
    const CPU_TYPE_ARM64: u32 = 0x0100_000C;

    if bytes.len() < 8 {
        return false;
    }
    let magic_be = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    match magic_be {
        // MH_MAGIC_64 little-endian (`0xCF 0xFA 0xED 0xFE`)
        0xCFFA_EDFE => {
            let cputype = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
            cputype == CPU_TYPE_X86_64
        }
        // FAT_MAGIC big-endian (`0xCA 0xFE 0xBA 0xBE`)
        0xCAFE_BABE => {
            let nfat = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
            let mut has_x86_64 = false;
            let mut has_arm64 = false;
            for i in 0..nfat.min(16) {
                let off = 8 + i * 20;
                if off + 4 > bytes.len() {
                    break;
                }
                let cputype = u32::from_be_bytes([
                    bytes[off],
                    bytes[off + 1],
                    bytes[off + 2],
                    bytes[off + 3],
                ]);
                if cputype == CPU_TYPE_X86_64 {
                    has_x86_64 = true;
                } else if cputype == CPU_TYPE_ARM64 {
                    has_arm64 = true;
                }
            }
            has_x86_64 && !has_arm64
        }
        _ => false,
    }
}

/// Spawns either an installed system Official Minecraft Launcher or our managed copy in `data_root`.
pub fn spawn_official_launcher_with_managed(
    data_root: &Path,
    work_dir: Option<&Path>,
) -> Result<String> {
    let target = detect_official_launcher_with_managed(data_root).ok_or_else(|| {
        anyhow!(
            "Official Minecraft Launcher is not installed yet. Click PLAY to install it automatically, or set a Microsoft client ID in Options > Advanced."
        )
    })?;
    spawn_official_launcher_target(&target, work_dir, false)
}

/// Spawns an already-installed system Official Minecraft Launcher detached in the background.
pub fn spawn_official_launcher() -> Result<String> {
    let target = detect_official_launcher().ok_or_else(|| {
        anyhow!(
            "Official Minecraft Launcher not found. Click PLAY to install it automatically, or set a Microsoft client ID in Options > Advanced."
        )
    })?;
    spawn_official_launcher_target(&target, None, false)
}

fn clean_native_path(p: &Path) -> String {
    let raw = p.to_string_lossy();
    let cleaned = if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        stripped.to_owned()
    } else {
        raw.into_owned()
    };
    #[cfg(windows)]
    {
        cleaned.replace('/', r"\")
    }
    #[cfg(not(windows))]
    {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;

    #[test]
    fn upsert_preserves_existing_profiles_and_top_level_fields() {
        let dir = tempfile::tempdir().unwrap();
        let profiles_path = dir.path().join("launcher_profiles.json");
        let existing = json!({
            "clientToken": "existing-client-token-123",
            "launcherVersion": { "format": 21, "name": "", "profilesFormat": 2 },
            "profiles": {
                "vanilla-latest": {
                    "created": "2024-01-01T00:00:00.000Z",
                    "icon": "Grass",
                    "lastUsed": "2024-06-01T00:00:00.000Z",
                    "lastVersionId": "latest-release",
                    "name": "",
                    "type": "latest-release"
                }
            },
            "settings": {
                "profileSorting": "ByLastPlayed",
                "soundOn": false
            }
        });
        atomic_write_json(&profiles_path, &existing).unwrap();

        let spec = OfficialProfileSpec {
            profile_key: "miladycraft-smp".to_owned(),
            name: "Miladycraft".to_owned(),
            version_id: "neoforge-21.1.264".to_owned(),
            game_dir: dir.path().join("instances/miladycraft-smp/minecraft"),
            java_executable: dir.path().join("runtimes/temurin-25/bin/javaw.exe"),
            java_args: vec![
                "-Xms2048M".to_owned(),
                "-Xmx5222M".to_owned(),
                "-XX:+UseG1GC".to_owned(),
                "-XX:+UseCompactObjectHeaders".to_owned(),
            ],
            icon_png: Some(vec![0x89, 0x50, 0x4E, 0x47]),
            resolution: Some((1280, 720)),
        };

        let updated = upsert_official_profile(dir.path(), &spec).unwrap();
        assert_eq!(updated, vec![profiles_path.clone()]);

        let after: Value = serde_json::from_slice(&fs::read(&profiles_path).unwrap()).unwrap();
        assert_eq!(after["clientToken"], "existing-client-token-123");
        assert_eq!(after["launcherVersion"]["format"], 21);
        assert_eq!(after["settings"]["profileSorting"], "ByLastPlayed");
        assert_eq!(
            after["profiles"]["vanilla-latest"]["lastVersionId"],
            "latest-release"
        );

        let mc = &after["profiles"]["miladycraft-smp"];
        assert_eq!(mc["name"], "Miladycraft");
        assert_eq!(mc["type"], "custom");
        assert_eq!(mc["lastVersionId"], "neoforge-21.1.264");
        assert!(
            mc["javaArgs"]
                .as_str()
                .unwrap()
                .contains("-XX:+UseCompactObjectHeaders")
        );
        assert!(
            mc["icon"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,")
        );
        assert_eq!(mc["resolution"]["width"], 1280);
        assert_eq!(mc["resolution"]["height"], 720);
        let original_created = mc["created"].as_str().unwrap().to_owned();

        let mut upgraded = spec;
        upgraded.version_id = "neoforge-26.1.2.82".to_owned();
        upsert_official_profile(dir.path(), &upgraded).unwrap();
        let after_upgrade: Value =
            serde_json::from_slice(&fs::read(&profiles_path).unwrap()).unwrap();
        assert_eq!(
            after_upgrade["profiles"]["miladycraft-smp"]["created"],
            original_created
        );
        assert_eq!(
            after_upgrade["profiles"]["miladycraft-smp"]["lastVersionId"],
            "neoforge-26.1.2.82"
        );
        assert_eq!(
            after_upgrade["profiles"].as_object().unwrap().len(),
            2,
            "must not duplicate profiles"
        );
    }

    #[test]
    fn upsert_creates_fresh_profiles_file_when_absent() {
        let dir = tempfile::tempdir().unwrap();
        let spec = OfficialProfileSpec {
            profile_key: "miladycraft-smp".to_owned(),
            name: "Miladycraft".to_owned(),
            version_id: "neoforge-21.1.264".to_owned(),
            game_dir: PathBuf::from("/data/instances/miladycraft-smp/minecraft"),
            java_executable: PathBuf::from("/data/runtimes/temurin-25/bin/java"),
            java_args: vec!["-Xmx5222M".to_owned()],
            icon_png: None,
            resolution: None,
        };
        let updated = upsert_official_profile(dir.path(), &spec).unwrap();
        assert_eq!(updated.len(), 1);
        let after: Value = serde_json::from_slice(&fs::read(&updated[0]).unwrap()).unwrap();
        assert_eq!(
            after["profiles"]["miladycraft-smp"]["lastVersionId"],
            "neoforge-21.1.264"
        );
    }

    #[test]
    fn upsert_handles_utf8_bom_in_existing_profiles_json() {
        let dir = tempfile::tempdir().unwrap();
        let profiles_path = dir.path().join("launcher_profiles.json");
        let mut with_bom = vec![0xEF, 0xBB, 0xBF];
        with_bom.extend_from_slice(br#"{"clientToken":"bom-ok","profiles":{}}"#);
        fs::write(&profiles_path, with_bom).unwrap();

        let spec = OfficialProfileSpec {
            profile_key: "miladycraft-smp".to_owned(),
            name: "Miladycraft".to_owned(),
            version_id: "neoforge-21.1.264".to_owned(),
            game_dir: PathBuf::from(r"\\?\C:\Users\Test\data\instances\miladycraft-smp\minecraft"),
            java_executable: PathBuf::from(r"\\?\C:\Program Files\Temurin/bin\javaw.exe"),
            java_args: vec!["-Xmx5222M".to_owned()],
            icon_png: None,
            resolution: None,
        };
        upsert_official_profile(dir.path(), &spec).unwrap();
        let after: Value = serde_json::from_slice(&fs::read(&profiles_path).unwrap()).unwrap();
        assert_eq!(after["clientToken"], "bom-ok");
        assert_eq!(
            after["profiles"]["miladycraft-smp"]["javaDir"],
            r"C:\Program Files\Temurin\bin\javaw.exe"
        );
        assert_eq!(
            after["profiles"]["miladycraft-smp"]["gameDir"],
            r"C:\Users\Test\data\instances\miladycraft-smp\minecraft"
        );
    }

    #[test]
    fn extract_linux_tar_gz_validates_elf_and_installs_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let tgz_path = dir.path().join("Minecraft.tar.gz");
        {
            let f = File::create(&tgz_path).unwrap();
            let enc = GzEncoder::new(f, Compression::default());
            let mut builder = tar::Builder::new(enc);
            // Include a trailing-slash directory entry matching Mojang's real Minecraft.tar.gz!
            let mut dir_hdr = tar::Header::new_gnu();
            dir_hdr.set_entry_type(tar::EntryType::Directory);
            dir_hdr.set_size(0);
            dir_hdr.set_mode(0o755);
            dir_hdr.set_cksum();
            builder
                .append_data(&mut dir_hdr, "minecraft-launcher/", std::io::empty())
                .unwrap();

            let payload = b"\x7fELF\x02\x01\x01\x00fake-launcher-binary";
            let mut header = tar::Header::new_gnu();
            header.set_size(payload.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(
                    &mut header,
                    "minecraft-launcher/minecraft-launcher",
                    &payload[..],
                )
                .unwrap();
            builder.finish().unwrap();
        }
        let install_dir = dir.path().join("official-launcher");
        fs::create_dir_all(&install_dir).unwrap();
        let exe = extract_linux_official_tar_gz(&tgz_path, &install_dir).unwrap();
        assert!(exe.is_file());
        assert!(is_valid_elf_executable(&exe));
        assert!(!install_dir.join(".staging-linux").exists());
    }

    #[test]
    fn format_java_args_quotes_arguments_with_spaces() {
        let formatted = format_official_java_args(&[
            "-Xmx5222M".to_owned(),
            "-Dfoo=bar baz".to_owned(),
            "-XX:+UseG1GC".to_owned(),
        ]);
        assert_eq!(formatted, "-Xmx5222M \"-Dfoo=bar baz\" -XX:+UseG1GC");
    }

    #[test]
    fn detects_public_minecraft_profile_without_reading_tokens_and_repairs_corrupt_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let accounts_json = json!({
            "activeAccountLocalId": "acct-1",
            "accounts": {
                "acct-1": {
                    "accessToken": "ignored-secret",
                    "minecraftProfile": {
                        "id": "11111111222233334444555555555555",
                        "name": "Isopod"
                    }
                }
            }
        });
        atomic_write_json(
            &dir.path().join("launcher_accounts_microsoft_store.json"),
            &accounts_json,
        )
        .unwrap();
        let prof = detect_official_minecraft_profile(dir.path()).unwrap();
        assert_eq!(prof.username, "Isopod");
        assert_eq!(prof.uuid, "11111111-2222-3333-4444-555555555555");

        let corrupt_path = dir.path().join("launcher_profiles.json");
        fs::write(&corrupt_path, b"{not-valid-json").unwrap();
        let backup = backup_and_reset_official_profiles(dir.path()).unwrap();
        assert!(backup.is_file());
        let repaired: Value = serde_json::from_slice(&fs::read(&corrupt_path).unwrap()).unwrap();
        assert!(repaired["profiles"].is_object());
    }

    #[test]
    fn quick_play_version_json_preserves_single_level_inherits_from_without_mutating_base() {
        let dir = tempfile::tempdir().unwrap();
        let mc_dir = dir.path();
        let vanilla_dir = mc_dir.join("versions/1.21.1");
        let nf_dir = mc_dir.join("versions/neoforge-21.1.264");
        fs::create_dir_all(&vanilla_dir).unwrap();
        fs::create_dir_all(&nf_dir).unwrap();
        fs::write(vanilla_dir.join("1.21.1.jar"), b"fake-client-jar-bytes").unwrap();

        let base_json = json!({
            "id": "neoforge-21.1.264",
            "inheritsFrom": "1.21.1",
            "mainClass": "cpw.mods.bootstraplauncher.BootstrapLauncher",
            "arguments": {
                "game": ["--fml.neoForgeVersion", "21.1.264", "--launchTarget", "forgeclient"],
                "jvm": ["-DignoreList=client-extra,${version_name}.jar"]
            }
        });
        let base_path = nf_dir.join("neoforge-21.1.264.json");
        atomic_write_json(&base_path, &base_json).unwrap();

        let custom_id = write_official_quick_play_version_json(
            mc_dir,
            "neoforge-21.1.264",
            "miladycraft-smp",
            "38.246.35.98:25565",
        )
        .unwrap();
        assert_eq!(custom_id, "miladycraft-smp");

        // Shared NeoForge base JSON must remain completely untouched.
        let base_after: Value = serde_json::from_slice(&fs::read(&base_path).unwrap()).unwrap();
        assert_eq!(base_after, base_json);

        // Custom version JSON keeps 1-level inheritsFrom and appends --quickPlayMultiplayer.
        let custom_path = mc_dir.join("versions/miladycraft-smp/miladycraft-smp.json");
        let custom: Value = serde_json::from_slice(&fs::read(&custom_path).unwrap()).unwrap();
        assert_eq!(custom["id"], "miladycraft-smp");
        assert_eq!(custom["inheritsFrom"], "1.21.1");
        let game_args: Vec<&str> = custom["arguments"]["game"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(
            game_args,
            vec![
                "--fml.neoForgeVersion",
                "21.1.264",
                "--launchTarget",
                "forgeclient",
                "--quickPlayMultiplayer",
                "38.246.35.98:25565",
            ]
        );
        // Client JAR was seeded from 1.21.1.jar so Mojang's launcher avoids re-downloading.
        assert_eq!(
            fs::read(mc_dir.join("versions/miladycraft-smp/miladycraft-smp.jar")).unwrap(),
            b"fake-client-jar-bytes"
        );

        // Calling again with a new server replaces rather than duplicating the flag,
        // and custom_id == base_id auto-suffixes to protect the base JSON.
        let vanilla_qp = write_official_quick_play_version_json(
            mc_dir,
            "neoforge-21.1.264",
            "neoforge-21.1.264",
            "play.miladycraft.net:25565",
        )
        .unwrap();
        assert_eq!(vanilla_qp, "neoforge-21.1.264-quickplay");
    }

    #[test]
    fn macho_header_detects_x86_64_only_vs_arm64_and_universal() {
        // Single-arch x86_64 Mach-O (matches Mojang's Minecraft.dmg launcher binary).
        let x64_macho = [0xCF, 0xFA, 0xED, 0xFE, 0x07, 0x00, 0x00, 0x01];
        assert!(parse_macho_requires_x86_64(&x64_macho));

        // Single-arch arm64 Mach-O.
        let arm64_macho = [0xCF, 0xFA, 0xED, 0xFE, 0x0C, 0x00, 0x00, 0x01];
        assert!(!parse_macho_requires_x86_64(&arm64_macho));

        // Universal fat Mach-O containing both x86_64 and arm64 slices.
        let mut universal = Vec::new();
        universal.extend_from_slice(&0xCAFE_BABEu32.to_be_bytes());
        universal.extend_from_slice(&2u32.to_be_bytes());
        universal.extend_from_slice(&0x0100_0007u32.to_be_bytes());
        universal.extend_from_slice(&[0u8; 16]);
        universal.extend_from_slice(&0x0100_000Cu32.to_be_bytes());
        universal.extend_from_slice(&[0u8; 16]);
        assert!(!parse_macho_requires_x86_64(&universal));

        // Plist CFBundleExecutable parsing.
        let plist = "<dict><key>CFBundleExecutable</key><string>launcher</string></dict>";
        assert_eq!(
            extract_plist_string_value(plist, "CFBundleExecutable").as_deref(),
            Some("launcher")
        );
    }

    #[test]
    fn official_windows_launcher_image_matching_is_case_insensitive() {
        use std::ffi::OsStr;
        assert!(is_official_windows_launcher_image(OsStr::new(
            "Minecraft.exe"
        )));
        assert!(is_official_windows_launcher_image(OsStr::new(
            "minecraftlauncher.exe"
        )));
        assert!(!is_official_windows_launcher_image(OsStr::new("javaw.exe")));
    }

    #[test]
    fn gdk_packaged_launcher_dir_is_detected_and_pe_validator_rejects_stubs() {
        let dir = tempfile::tempdir().unwrap();

        // XboxGames / GDK packaged directory containing MicrosoftGame.Config & gamelaunchhelper.exe.
        let gdk_dir = dir.path().join("XboxGames").join("Content");
        fs::create_dir_all(&gdk_dir).unwrap();
        let gdk_exe = gdk_dir.join("Minecraft.exe");
        fs::write(&gdk_exe, b"encrypted-stub").unwrap();
        fs::write(gdk_dir.join("MicrosoftGame.Config"), b"<Game/>").unwrap();
        assert!(is_gdk_packaged_exe(&gdk_exe));
        assert!(!is_valid_pe_executable(&gdk_exe));

        // Standalone Win32 executable (valid >= 64 KiB MZ header, no GDK sidecars).
        let standalone_dir = dir.path().join("Standalone");
        fs::create_dir_all(&standalone_dir).unwrap();
        let standalone_exe = standalone_dir.join("MinecraftLauncher.exe");
        let mut pe_bytes = vec![0u8; 70 * 1024];
        pe_bytes[0] = b'M';
        pe_bytes[1] = b'Z';
        fs::write(&standalone_exe, &pe_bytes).unwrap();
        assert!(!is_gdk_packaged_exe(&standalone_exe));
        assert!(is_valid_pe_executable(&standalone_exe));

        // 0-byte WindowsApps App Execution Alias stub must fail PE validation.
        let alias_exe = standalone_dir.join("Alias.exe");
        fs::write(&alias_exe, b"").unwrap();
        assert!(!is_valid_pe_executable(&alias_exe));
    }
}
