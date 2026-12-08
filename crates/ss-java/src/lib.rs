use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ss_net::NetClient;
use ss_store::{FileLock, atomic_write_json, rename_with_retry};
use ss_types::{Arch, HashSpec, Os, TargetPlatform, safe_join};
use sysinfo::System;
use tar::Archive;
use zip::ZipArchive;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JavaRuntimeInfo {
    pub major: u32,
    pub version_string: String,
    pub vendor: String,
    pub arch: String,
    pub java_executable: PathBuf,
    pub home_dir: PathBuf,
    pub managed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JavaInstallProgress {
    pub major: u32,
    pub stage: String,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ManagedRuntimeReceipt {
    schema: u32,
    major: u32,
    semver: String,
    vendor: String,
    platform: String,
    package_sha256: String,
    installed_at: String,
    relative_java: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryPlan {
    pub min_mb: u32,
    pub max_mb: u32,
    pub system_total_mb: u32,
}

/// Returns total physical memory in MiB (floored to 4096 MiB if unavailable).
pub fn system_total_memory_mb() -> u32 {
    let mut sys = System::new();
    sys.refresh_memory();
    ((sys.total_memory() / (1024 * 1024)) as u32).max(4096)
}

/// Safe maximum JVM heap ceiling for a host with `total_mb` physical RAM:
/// reserves ~2.4 GiB on <= 10 GiB systems (allowing ~5.1 GiB on 8 GB laptops)
/// and 3 GiB on larger hosts.
pub fn safe_memory_ceiling_mb(total_mb: u32) -> u32 {
    let os_reserve = if total_mb <= 10_240 { 2400 } else { 3072 };
    total_mb.saturating_sub(os_reserve).max(1024)
}

/// Computes the clamped maximum JVM heap (`-Xmx`) for a host with `total_mb` physical RAM.
pub fn clamp_memory_mb(
    recommended_mb: u32,
    min_required_mb: u32,
    user_override_mb: Option<u32>,
    total_mb: u32,
) -> u32 {
    let safe_ceiling = safe_memory_ceiling_mb(total_mb);
    let desired = user_override_mb.unwrap_or(recommended_mb);
    desired
        .max(min_required_mb.min(safe_ceiling))
        .min(safe_ceiling)
}

/// Computes safe JVM heap bounds for general hardware down to 8 GB RAM,
/// using `safe_memory_ceiling_mb` and a modest `-Xms` to avoid over-committing RAM.
pub fn plan_memory(
    recommended_mb: u32,
    min_required_mb: u32,
    user_override_mb: Option<u32>,
) -> MemoryPlan {
    let total_mb = system_total_memory_mb();
    let max_mb = clamp_memory_mb(recommended_mb, min_required_mb, user_override_mb, total_mb);
    let min_mb = (max_mb / 3).clamp(1024.min(max_mb), 2048.min(max_mb));
    MemoryPlan {
        min_mb,
        max_mb,
        system_total_mb: total_mb,
    }
}

/// Manages Eclipse Temurin JRE runtimes (Java 8, 17, 21, 25, and future majors)
/// plus detection of system-installed JDKs/JREs for Power Mode.
pub struct JavaManager {
    runtimes_dir: PathBuf,
    platform: TargetPlatform,
}

impl JavaManager {
    pub fn new(runtimes_dir: PathBuf) -> Self {
        Self {
            runtimes_dir,
            platform: TargetPlatform::current(),
        }
    }

    pub fn with_platform(runtimes_dir: PathBuf, platform: TargetPlatform) -> Self {
        Self {
            runtimes_dir,
            platform,
        }
    }

    pub fn runtimes_dir(&self) -> &Path {
        &self.runtimes_dir
    }

    fn effective_platform_for_major(&self, major: u32) -> TargetPlatform {
        // Java 8 on Apple Silicon has no arm64 Temurin build; use x64 under Rosetta (matches x64 LWJGL).
        if major <= 8 && self.platform.os == Os::MacOs && self.platform.arch == Arch::Arm64 {
            TargetPlatform {
                os: Os::MacOs,
                arch: Arch::X64,
            }
        } else {
            self.platform
        }
    }

    /// Lists all managed Temurin runtimes currently installed in `runtimes_dir`.
    pub fn list_managed(&self) -> Result<Vec<JavaRuntimeInfo>> {
        if !self.runtimes_dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut found = Vec::new();
        for entry in fs::read_dir(&self.runtimes_dir)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let receipt_path = path.join("runtime-receipt.json");
            if !receipt_path.is_file() {
                continue;
            }
            if let Ok(receipt) =
                serde_json::from_slice::<ManagedRuntimeReceipt>(&fs::read(&receipt_path)?)
            {
                let java_exe = path.join(&receipt.relative_java);
                if java_exe.is_file() {
                    let home_dir = java_exe
                        .parent()
                        .and_then(Path::parent)
                        .unwrap_or(&path)
                        .to_path_buf();
                    found.push(JavaRuntimeInfo {
                        major: receipt.major,
                        version_string: receipt.semver,
                        vendor: receipt.vendor,
                        arch: receipt.platform,
                        java_executable: java_exe,
                        home_dir,
                        managed: true,
                    });
                }
            }
        }
        found.sort_by_key(|r| r.major);
        Ok(found)
    }

    /// Ensures a managed Eclipse Temurin JRE for `major` (e.g. 8, 17, 21, 25) is
    /// installed, downloading and SHA-256 verifying via Adoptium API v3 if missing.
    pub async fn ensure_managed_java<F>(
        &self,
        net: &NetClient,
        major: u32,
        on_progress: F,
    ) -> Result<JavaRuntimeInfo>
    where
        F: Fn(JavaInstallProgress) + Send + Sync + 'static,
    {
        fs::create_dir_all(&self.runtimes_dir)?;
        let _lock = FileLock::acquire(&self.runtimes_dir.join(format!(".temurin-{major}.lock")))?;

        // Clean up any stale failed staging directories before checking/installing.
        self.cleanup_stale_staging(major);

        let effective_platform = self.effective_platform_for_major(major);
        let expected_arch = effective_platform.label();

        for existing in self
            .list_managed()?
            .into_iter()
            .filter(|r| r.major == major)
        {
            if existing.arch != expected_arch {
                tracing::warn!(
                    path = %existing.java_executable.display(),
                    major,
                    existing_arch = %existing.arch,
                    expected_arch,
                    "managed Java runtime architecture mismatch; removing for native reinstall"
                );
                self.remove_managed_runtime_dir(&existing);
                continue;
            }
            if verify_java_runs_major(&existing.java_executable, Some(major)).is_ok() {
                return Ok(existing);
            }
            tracing::warn!(
                path = %existing.java_executable.display(),
                major,
                "managed Java runtime failed health check; removing for clean reinstall"
            );
            self.remove_managed_runtime_dir(&existing);
        }

        let api_url = format!(
            "{}/v3/assets/latest/{major}/hotspot?os={}&architecture={}&image_type=jre&vendor=eclipse",
            net.endpoints.adoptium_api.trim_end_matches('/'),
            effective_platform.adoptium_os(),
            effective_platform.adoptium_arch(),
        );
        on_progress(JavaInstallProgress {
            major,
            stage: format!("Querying Eclipse Temurin Java {major}"),
            downloaded_bytes: 0,
            total_bytes: 0,
        });

        let assets: Vec<Value> = net
            .get_json(&api_url)
            .await
            .with_context(|| format!("failed to query Adoptium API for Java {major}"))?;
        let asset = assets.first().ok_or_else(|| {
            anyhow!(
                "Adoptium returned no Temurin JRE {major} build for {}",
                effective_platform.label()
            )
        })?;
        let pkg = &asset["binary"]["package"];
        let link = pkg["link"]
            .as_str()
            .ok_or_else(|| anyhow!("Adoptium response missing binary.package.link"))?
            .to_owned();
        let checksum = pkg["checksum"]
            .as_str()
            .ok_or_else(|| anyhow!("Adoptium response missing binary.package.checksum"))?
            .to_owned();
        let total_bytes = pkg["size"].as_u64().unwrap_or(0);
        let semver = asset["version"]["semver"]
            .as_str()
            .unwrap_or(&major.to_string())
            .to_owned();

        let staging = tempfile::Builder::new()
            .prefix(&format!(".tmp-temurin-{major}-"))
            .tempdir_in(&self.runtimes_dir)?;
        let archive_ext = if Path::new(&link)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
        {
            "zip"
        } else {
            "tar.gz"
        };
        let archive_path = staging.path().join(format!("temurin.{archive_ext}"));

        let expected = HashSpec::sha256(&checksum)?;
        let downloaded = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let last_reported = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let downloaded_cb = std::sync::Arc::clone(&downloaded);
        let reported_cb = std::sync::Arc::clone(&last_reported);
        let progress_cb = std::sync::Arc::new(on_progress);
        let progress_dl = std::sync::Arc::clone(&progress_cb);

        let semver_dl = semver.clone();
        net.download_to_path(
            std::slice::from_ref(&link),
            &archive_path,
            Some(&expected),
            move |n| {
                let so_far = downloaded_cb.fetch_add(n, std::sync::atomic::Ordering::Relaxed) + n;
                let prev = reported_cb.load(std::sync::atomic::Ordering::Relaxed);
                if so_far.saturating_sub(prev) >= 512 * 1024
                    || (total_bytes > 0 && so_far >= total_bytes)
                {
                    reported_cb.store(so_far, std::sync::atomic::Ordering::Relaxed);
                    progress_dl(JavaInstallProgress {
                        major,
                        stage: format!("Downloading Eclipse Temurin {semver_dl}"),
                        downloaded_bytes: so_far,
                        total_bytes,
                    });
                }
            },
        )
        .await
        .with_context(|| format!("failed to download Temurin Java {major}"))?;

        progress_cb(JavaInstallProgress {
            major,
            stage: format!("Extracting Eclipse Temurin {semver}"),
            downloaded_bytes: total_bytes,
            total_bytes,
        });

        let extract_dir = staging.path().join("extracted");
        fs::create_dir_all(&extract_dir)?;
        if archive_ext == "zip" {
            extract_zip_safe(&archive_path, &extract_dir)?;
        } else {
            extract_targz_safe(&archive_path, &extract_dir)?;
        }

        let java_exe =
            locate_java_executable(&extract_dir, effective_platform.os).ok_or_else(|| {
                anyhow!("extracted Temurin {semver} archive contained no java binary")
            })?;
        let rel_java = java_exe
            .strip_prefix(&extract_dir)?
            .to_string_lossy()
            .replace('\\', "/");

        // Verify the binary executes cleanly and reports the expected major on current host.
        if effective_platform == self.platform {
            verify_java_runs_major(&java_exe, Some(major))?;
        }

        let safe_ver = semver.replace(
            |c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '-',
            "_",
        );
        let final_dir = self.runtimes_dir.join(format!(
            "temurin-{major}-{safe_ver}-{}",
            effective_platform.label()
        ));
        if final_dir.exists() {
            let _ = fs::remove_dir_all(&final_dir);
        }

        let receipt = ManagedRuntimeReceipt {
            schema: 1,
            major,
            semver: semver.clone(),
            vendor: "Eclipse Temurin".to_owned(),
            platform: effective_platform.label().to_owned(),
            package_sha256: expected.value,
            installed_at: Utc::now().to_rfc3339(),
            relative_java: rel_java.clone(),
        };
        atomic_write_json(&extract_dir.join("runtime-receipt.json"), &receipt)?;
        rename_with_retry(&extract_dir, &final_dir)?;

        let final_java = final_dir.join(&rel_java);
        let home_dir = final_java
            .parent()
            .and_then(Path::parent)
            .unwrap_or(&final_dir)
            .to_path_buf();
        Ok(JavaRuntimeInfo {
            major,
            version_string: semver,
            vendor: "Eclipse Temurin".to_owned(),
            arch: effective_platform.label().to_owned(),
            java_executable: final_java,
            home_dir,
            managed: true,
        })
    }

    /// Scans the system for installed JDKs/JREs by inspecting `release` files
    /// (zero subprocess spawning for fast Power Mode settings).
    pub fn detect_system_javas(&self) -> Vec<JavaRuntimeInfo> {
        let mut homes = Vec::<PathBuf>::new();
        if let Ok(java_home) = std::env::var("JAVA_HOME")
            && !java_home.is_empty()
        {
            homes.push(PathBuf::from(java_home));
        }
        #[cfg(windows)]
        {
            for root in [
                r"C:\Program Files\Eclipse Adoptium",
                r"C:\Program Files\Java",
                r"C:\Program Files\Microsoft",
                r"C:\Program Files\Zulu",
                r"C:\Program Files\Amazon Corretto",
                r"C:\Program Files\BellSoft",
            ] {
                if let Ok(entries) = fs::read_dir(root) {
                    for e in entries.flatten() {
                        if e.path().is_dir() {
                            homes.push(e.path());
                        }
                    }
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            if let Ok(entries) = fs::read_dir("/Library/Java/JavaVirtualMachines") {
                for e in entries.flatten() {
                    let home = e.path().join("Contents/Home");
                    if home.is_dir() {
                        homes.push(home);
                    }
                }
            }
        }
        #[cfg(target_os = "linux")]
        {
            if let Ok(entries) = fs::read_dir("/usr/lib/jvm") {
                for e in entries.flatten() {
                    if e.path().is_dir() {
                        homes.push(e.path());
                    }
                }
            }
        }
        if let Some(home) = directories::UserDirs::new().map(|u| u.home_dir().to_path_buf()) {
            for sub in [".jdks", ".sdkman/candidates/java"] {
                let dir = home.join(sub);
                if let Ok(entries) = fs::read_dir(dir) {
                    for e in entries.flatten() {
                        if e.path().is_dir() {
                            homes.push(e.path());
                        }
                    }
                }
            }
        }

        let mut seen = std::collections::BTreeSet::new();
        let mut results = Vec::new();
        for home in homes {
            let Ok(canonical) = fs::canonicalize(&home) else {
                continue;
            };
            if !seen.insert(canonical.clone()) {
                continue;
            }
            if let Some(info) = inspect_java_home(&canonical, self.platform, false) {
                results.push(info);
            }
        }
        results.sort_by(|a, b| {
            b.major
                .cmp(&a.major)
                .then(a.version_string.cmp(&b.version_string))
        });
        results
    }

    /// Resolves a healthy Java executable for `required_major`:
    /// optional explicit user override (verified executable & major >= required) ->
    /// managed Eclipse Temurin (verified executable & matching major; corrupted installs
    /// are automatically purged so `ensure_managed_java` repairs them cleanly).
    pub fn find_existing_for_major(
        &self,
        required_major: u32,
        explicit_override: Option<&Path>,
    ) -> Result<Option<JavaRuntimeInfo>> {
        if let Some(override_path) = explicit_override {
            if override_path.is_file() {
                match verify_java_runs_major(override_path, None) {
                    Ok(actual_major) if actual_major >= required_major => {
                        let home = override_path
                            .parent()
                            .and_then(Path::parent)
                            .unwrap_or(override_path);
                        if let Some(info) = inspect_java_home(home, self.platform, false) {
                            return Ok(Some(info));
                        }
                        return Ok(Some(JavaRuntimeInfo {
                            major: actual_major,
                            version_string: format!("{actual_major}"),
                            vendor: "Custom".to_owned(),
                            arch: self.platform.label().to_owned(),
                            java_executable: override_path.to_path_buf(),
                            home_dir: home.to_path_buf(),
                            managed: false,
                        }));
                    }
                    Ok(actual_major) => {
                        tracing::warn!(
                            path = %override_path.display(),
                            actual_major,
                            required_major,
                            "custom Java override is older than required major; falling back to managed Temurin"
                        );
                    }
                    Err(err) => {
                        tracing::warn!(
                            path = %override_path.display(),
                            error = %err,
                            "custom Java override failed health check; falling back to managed Temurin"
                        );
                    }
                }
            } else {
                tracing::warn!(
                    path = %override_path.display(),
                    "custom Java override is missing or misplaced; falling back to managed Temurin"
                );
            }
        }

        let expected_arch = self.effective_platform_for_major(required_major).label();
        for managed in self
            .list_managed()?
            .into_iter()
            .filter(|r| r.major == required_major)
        {
            if managed.arch != expected_arch {
                tracing::warn!(
                    path = %managed.java_executable.display(),
                    major = required_major,
                    existing_arch = %managed.arch,
                    expected_arch,
                    "managed Java runtime architecture mismatch; purging for native reinstall"
                );
                self.remove_managed_runtime_dir(&managed);
                continue;
            }
            if verify_java_runs_major(&managed.java_executable, Some(required_major)).is_ok() {
                return Ok(Some(managed));
            }
            tracing::warn!(
                path = %managed.java_executable.display(),
                major = required_major,
                "managed Java runtime failed health check; purging broken installation for automatic repair"
            );
            self.remove_managed_runtime_dir(&managed);
        }

        self.purge_corrupt_managed_dirs(required_major);
        Ok(None)
    }

    fn cleanup_stale_staging(&self, major: u32) {
        let prefix = format!(".tmp-temurin-{major}-");
        if let Ok(entries) = fs::read_dir(&self.runtimes_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with(&prefix) {
                    let _ = fs::remove_dir_all(entry.path());
                }
            }
        }
    }

    fn purge_corrupt_managed_dirs(&self, major: u32) {
        let prefix = format!("temurin-{major}-");
        if let Ok(entries) = fs::read_dir(&self.runtimes_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if !p.is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.starts_with(&prefix) {
                    continue;
                }
                let receipt_path = p.join("runtime-receipt.json");
                let healthy = receipt_path.is_file()
                    && fs::read(&receipt_path)
                        .ok()
                        .and_then(|b| serde_json::from_slice::<ManagedRuntimeReceipt>(&b).ok())
                        .is_some_and(|r| {
                            let exe = p.join(&r.relative_java);
                            exe.is_file() && verify_java_runs_major(&exe, Some(major)).is_ok()
                        });
                if !healthy {
                    let _ = fs::remove_dir_all(&p);
                }
            }
        }
    }

    fn remove_managed_runtime_dir(&self, info: &JavaRuntimeInfo) {
        if let Ok(entries) = fs::read_dir(&self.runtimes_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() && info.java_executable.starts_with(&p) {
                    let _ = fs::remove_dir_all(&p);
                    return;
                }
            }
        }
    }
}

pub fn inspect_java_home(
    home: &Path,
    platform: TargetPlatform,
    managed: bool,
) -> Option<JavaRuntimeInfo> {
    let java_exe = home.join("bin").join(platform.java_executable_name());
    if !java_exe.is_file() {
        return None;
    }
    let release_text = fs::read_to_string(home.join("release")).ok()?;
    let mut version = None;
    let mut vendor = "Unknown".to_owned();
    let mut arch = None;
    for line in release_text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            let cleaned = v.trim().trim_matches('"').to_owned();
            match k.trim() {
                "JAVA_VERSION" => version = Some(cleaned),
                "IMPLEMENTOR" => vendor = cleaned,
                "OS_ARCH" => arch = Some(cleaned),
                _ => {}
            }
        }
    }
    let version_str = version?;
    let major = parse_java_major(&version_str)?;
    let arch_str = arch.unwrap_or_else(|| platform.label().to_owned());
    // Reject 32-bit JVMs on 64-bit hosts.
    if platform.arch != Arch::X86
        && matches!(
            arch_str.to_ascii_lowercase().as_str(),
            "i386" | "i586" | "x86"
        )
    {
        return None;
    }
    Some(JavaRuntimeInfo {
        major,
        version_string: version_str,
        vendor,
        arch: arch_str,
        java_executable: java_exe,
        home_dir: home.to_path_buf(),
        managed,
    })
}

pub fn parse_java_major(version: &str) -> Option<u32> {
    let parts: Vec<&str> = version.split('.').collect();
    if parts.first() == Some(&"1") {
        parts.get(1)?.parse().ok()
    } else {
        let first = parts.first()?;
        let digits: String = first.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    }
}

fn locate_java_executable(root: &Path, os: Os) -> Option<PathBuf> {
    let exe_name = if os == Os::Windows {
        "java.exe"
    } else {
        "java"
    };
    // Check direct, one-level-deep (Temurin zip/tar root), and macOS Contents/Home!
    let direct = root.join("bin").join(exe_name);
    if direct.is_file() {
        return Some(direct);
    }
    for entry in fs::read_dir(root).ok()?.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let candidate = p.join("bin").join(exe_name);
        if candidate.is_file() {
            return Some(candidate);
        }
        let mac_candidate = p.join("Contents").join("Home").join("bin").join(exe_name);
        if mac_candidate.is_file() {
            return Some(mac_candidate);
        }
    }
    None
}

fn parse_java_version_output(text: &str) -> Option<u32> {
    for line in text.lines() {
        if let Some(start) = line.find('"')
            && let Some(rest) = line.get(start + 1..)
            && let Some(end) = rest.find('"')
            && let Some(major) = parse_java_major(&rest[..end])
        {
            return Some(major);
        }
    }
    None
}

fn verify_java_runs_major(java_exe: &Path, expected_major: Option<u32>) -> Result<u32> {
    let mut cmd = Command::new(java_exe);
    cmd.arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let output = cmd
        .output()
        .with_context(|| format!("failed to execute {}", java_exe.display()))?;
    if !output.status.success() {
        bail!(
            "Java runtime failed self-check ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    let actual = parse_java_version_output(&combined)
        .ok_or_else(|| anyhow!("unable to parse Java version from {}", java_exe.display()))?;
    if let Some(expected) = expected_major
        && actual != expected
    {
        bail!(
            "Java runtime {} reported major {actual}, expected {expected}",
            java_exe.display()
        );
    }
    Ok(actual)
}

fn extract_zip_safe(archive_path: &Path, dest: &Path) -> Result<()> {
    let file = File::open(archive_path)?;
    let mut archive = ZipArchive::new(file)?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let raw_name = entry.name().to_owned();
        if entry.is_dir() || raw_name.ends_with('/') {
            continue;
        }
        let target = safe_join(dest, &raw_name)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = File::create(&target)?;
        io::copy(&mut entry, &mut out)?;
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&target, fs::Permissions::from_mode(mode));
        }
    }
    Ok(())
}

fn extract_targz_safe(archive_path: &Path, dest: &Path) -> Result<()> {
    let file = File::open(archive_path)?;
    let gz = GzDecoder::new(file);
    let mut archive = Archive::new(gz);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let rel = entry.path()?.to_string_lossy().replace('\\', "/");
        if entry.header().entry_type().is_dir() {
            continue;
        }
        let trimmed = rel.trim_start_matches("./").trim_end_matches('/');
        if trimmed.is_empty() || trimmed == "." {
            continue;
        }
        let target = safe_join(dest, trimmed)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        entry.unpack(&target)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_legacy_and_modern_java_majors() {
        assert_eq!(parse_java_major("1.8.0_432"), Some(8));
        assert_eq!(parse_java_major("17.0.12"), Some(17));
        assert_eq!(parse_java_major("21.0.4"), Some(21));
        assert_eq!(parse_java_major("25.0.5.1+2"), Some(25));
    }

    #[test]
    fn memory_plan_never_sets_xms_equal_xmx_for_normal_heaps() {
        let plan = plan_memory(6144, 2048, None);
        assert!(plan.max_mb >= 1024);
        assert!(plan.min_mb <= plan.max_mb);
        if plan.max_mb > 1024 {
            assert!(plan.min_mb < plan.max_mb);
        }
    }

    #[test]
    fn parses_java_version_stderr_and_purges_corrupt_managed_runtimes() {
        assert_eq!(
            parse_java_version_output("openjdk version \"25.0.5.1\" 2026-10-20 LTS\n"),
            Some(25)
        );
        assert_eq!(
            parse_java_version_output("openjdk version \"1.8.0_432\"\n"),
            Some(8)
        );

        let tmp = tempfile::tempdir().unwrap();
        let mgr = JavaManager::new(tmp.path().join("runtimes"));
        let bad_dir = mgr.runtimes_dir().join("temurin-25-25.0.5-windows-x64");
        let bin_dir = bad_dir.join("jdk-25/bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let exe_name = TargetPlatform::current().java_executable_name();
        fs::write(bin_dir.join(exe_name), b"not-a-valid-binary").unwrap();
        let receipt = ManagedRuntimeReceipt {
            schema: 1,
            major: 25,
            semver: "25.0.5".to_owned(),
            vendor: "Eclipse Temurin".to_owned(),
            platform: TargetPlatform::current().label().to_owned(),
            package_sha256: "0".repeat(64),
            installed_at: "2026-12-07T00:00:00Z".to_owned(),
            relative_java: format!("jdk-25/bin/{exe_name}"),
        };
        atomic_write_json(&bad_dir.join("runtime-receipt.json"), &receipt).unwrap();

        let missing = tmp.path().join("nonexistent-java.exe");
        let found = mgr.find_existing_for_major(25, Some(&missing)).unwrap();
        assert!(found.is_none());
        assert!(
            !bad_dir.exists(),
            "corrupted managed Java directory should be purged for automatic reinstall"
        );
    }

    #[test]
    fn purges_wrong_arch_managed_java_on_apple_silicon() {
        let tmp = tempfile::tempdir().unwrap();
        let arm_mac = TargetPlatform {
            os: Os::MacOs,
            arch: Arch::Arm64,
        };
        let mgr = JavaManager::with_platform(tmp.path().join("runtimes"), arm_mac);
        let x64_dir = mgr.runtimes_dir().join("temurin-21-21.0.5-macos-x64");
        let bin_dir = x64_dir.join("Contents/Home/bin");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::write(bin_dir.join("java"), b"stub").unwrap();
        let receipt = ManagedRuntimeReceipt {
            schema: 1,
            major: 21,
            semver: "21.0.5".to_owned(),
            vendor: "Eclipse Temurin".to_owned(),
            platform: "macos-x64".to_owned(),
            package_sha256: "0".repeat(64),
            installed_at: "2026-12-07T00:00:00Z".to_owned(),
            relative_java: "Contents/Home/bin/java".to_owned(),
        };
        atomic_write_json(&x64_dir.join("runtime-receipt.json"), &receipt).unwrap();

        let found = mgr.find_existing_for_major(21, None).unwrap();
        assert!(found.is_none());
        assert!(
            !x64_dir.exists(),
            "Intel macos-x64 Java 21 must be purged on Apple Silicon so native macos-arm64 is installed"
        );
    }
}
