use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;

/// Opens a URL or local path in the OS browser or file manager across Windows,
/// macOS, Linux (including AppImage, Flatpak, SteamOS, Wayland, X11), and WSL2.
pub fn open_target<T: AsRef<OsStr>>(target: T) -> io::Result<()> {
    let raw = target.as_ref();

    #[cfg(target_os = "windows")]
    {
        open_windows(raw)
    }

    #[cfg(target_os = "macos")]
    {
        open_macos(raw)
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        open_linux(raw)
    }
}

#[cfg(target_os = "windows")]
fn open_windows(raw: &OsStr) -> io::Result<()> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    // With `shellexecute-on-windows`, `open::that_detached` calls ShellExecuteExW directly
    // (instant, zero PowerShell spawn, preserves OAuth `&` query parameters verbatim).
    if open::that_detached(raw).is_ok() {
        return Ok(());
    }

    let text = raw.to_string_lossy();
    if is_http_url(&text) {
        let spawn_res = Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", text.as_ref()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
        if spawn_res.is_ok() {
            return Ok(());
        }
    }

    open::that(raw)
}

#[cfg(target_os = "macos")]
fn open_macos(raw: &OsStr) -> io::Result<()> {
    if open::that_detached(raw).is_ok() {
        return Ok(());
    }
    open::that(raw)
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn open_linux(raw: &OsStr) -> io::Result<()> {
    use std::process::{Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    if is_wsl() && open_via_wsl_interop(raw).is_ok() {
        return Ok(());
    }

    let text = raw.to_string_lossy();
    let is_url = is_http_url(&text);
    let safe_arg = option_safe_unix_arg(raw);
    let env_map: BTreeMap<String, String> = std::env::vars().collect();
    let clean_env = sanitize_linux_env(&env_map);
    let flatpak = env_map
        .get("FLATPAK_ID")
        .is_some_and(|v| !v.trim().is_empty())
        || Path::new("/.flatpak-info").exists();

    let mut candidates: Vec<(String, Vec<OsString>)> = vec![
        ("xdg-open".to_owned(), vec![safe_arg.clone()]),
        (
            "gio".to_owned(),
            vec![OsString::from("open"), safe_arg.clone()],
        ),
        (
            "kde-open6".to_owned(),
            vec![OsString::from("--"), raw.to_os_string()],
        ),
        (
            "kde-open5".to_owned(),
            vec![OsString::from("--"), raw.to_os_string()],
        ),
        (
            "kde-open".to_owned(),
            vec![OsString::from("--"), raw.to_os_string()],
        ),
        ("gnome-open".to_owned(), vec![safe_arg]),
    ];

    if is_url {
        let url_os = OsString::from(text.as_ref());
        if flatpak {
            candidates.push((
                "gdbus".to_owned(),
                vec![
                    OsString::from("call"),
                    OsString::from("--session"),
                    OsString::from("--dest"),
                    OsString::from("org.freedesktop.portal.Desktop"),
                    OsString::from("--object-path"),
                    OsString::from("/org/freedesktop/portal/desktop"),
                    OsString::from("--method"),
                    OsString::from("org.freedesktop.portal.OpenURI.OpenURI"),
                    OsString::new(),
                    url_os.clone(),
                    OsString::from("{}"),
                ],
            ));
            candidates.push((
                "flatpak-spawn".to_owned(),
                vec![
                    OsString::from("--host"),
                    OsString::from("xdg-open"),
                    url_os.clone(),
                ],
            ));
        } else {
            candidates.push(("sensible-browser".to_owned(), vec![url_os.clone()]));
            for browser in parse_browser_env(env_map.get("BROWSER").map(String::as_str)) {
                candidates.push((browser, vec![url_os.clone()]));
            }
            for browser in LINUX_FALLBACK_BROWSERS {
                candidates.push(((*browser).to_owned(), vec![url_os.clone()]));
            }
        }
    }

    let mut last_err: Option<io::Error> = None;
    for (program, args) in candidates {
        let mut cmd = Command::new(&program);
        cmd.args(&args)
            .env_clear()
            .envs(&clean_env)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                last_err = Some(e);
                continue;
            }
        };

        // Probe briefly: if the desktop opener exits non-zero immediately (e.g. broken
        // xdg-open handler or missing portal), fall through to the next candidate.
        let deadline = Instant::now() + Duration::from_millis(800);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if status.success() {
                        return Ok(());
                    }
                    last_err = Some(io::Error::other(format!("{program} exited with {status}")));
                    break;
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        // Still running after the probe window: browser launched.
                        return Ok(());
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                Err(e) => {
                    last_err = Some(e);
                    break;
                }
            }
        }
    }

    if let Ok(()) = open::that_detached(raw) {
        return Ok(());
    }

    Err(last_err.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("no system browser or opener succeeded for '{text}'"),
        )
    }))
}

#[allow(dead_code)]
const LINUX_SCRUB_ENV: &[&str] = &[
    "LD_LIBRARY_PATH",
    "LD_PRELOAD",
    "QT_PLUGIN_PATH",
    "QT_QPA_PLATFORM_PLUGIN_PATH",
    "QML2_IMPORT_PATH",
    "GTK_PATH",
    "GIO_EXTRA_MODULES",
    "APPIMAGE",
    "APPDIR",
    "ARGV0",
    "OWD",
    "PYTHONHOME",
    "PYTHONPATH",
];

#[allow(dead_code)]
const LINUX_FALLBACK_BROWSERS: &[&str] = &[
    "firefox",
    "google-chrome",
    "google-chrome-stable",
    "chromium",
    "chromium-browser",
    "brave-browser",
    "brave",
    "vivaldi",
    "librewolf",
    "zen-browser",
    "epiphany",
];

#[allow(dead_code)]
fn is_http_url(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

#[allow(dead_code)]
fn option_safe_unix_arg(raw: &OsStr) -> OsString {
    if raw.to_string_lossy().starts_with('-') {
        let mut safe = OsString::from("./");
        safe.push(raw);
        safe
    } else {
        raw.to_os_string()
    }
}

/// Scrubs AppImage / bundled runtime library overrides from child opener environments
/// while restoring `SYSTEM_LD_LIBRARY_PATH` or `ORIG_LD_LIBRARY_PATH` if present.
#[allow(dead_code)]
fn sanitize_linux_env(original: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut cleaned = original.clone();
    let restored_ld = original
        .get("SYSTEM_LD_LIBRARY_PATH")
        .or_else(|| original.get("ORIG_LD_LIBRARY_PATH"))
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    for key in LINUX_SCRUB_ENV {
        cleaned.remove(*key);
    }
    if let Some(ld) = restored_ld {
        cleaned.insert("LD_LIBRARY_PATH".to_owned(), ld);
    }
    cleaned
}

/// Parses POSIX colon-separated `$BROWSER` into clean executable names/paths,
/// skipping shell metacharacters, whitespace, or `%s` format templates.
#[allow(dead_code)]
fn parse_browser_env(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    let mut browsers = Vec::new();
    for entry in raw.split(':') {
        let trimmed = entry.trim();
        if trimmed.is_empty()
            || trimmed.contains(['%', ' ', '\t', ';', '|', '&'])
            || browsers.iter().any(|b| b == trimmed)
        {
            continue;
        }
        browsers.push(trimmed.to_owned());
    }
    browsers
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn is_wsl() -> bool {
    if std::env::var_os("WSL_DISTRO_NAME").is_some() || std::env::var_os("WSL_INTEROP").is_some() {
        return true;
    }
    std::fs::read_to_string("/proc/version")
        .is_ok_and(|v| v.to_ascii_lowercase().contains("microsoft"))
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn open_via_wsl_interop(raw: &OsStr) -> io::Result<()> {
    use std::process::{Command, Stdio};

    let s = raw.to_string_lossy();
    if is_http_url(&s) {
        // `rundll32.exe url.dll,FileProtocolHandler <url>` passes the URL verbatim via argv
        // without cmd.exe shell parsing, preserving `&` query parameters in OAuth URLs.
        Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", s.as_ref()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        return Ok(());
    }

    let path = Path::new(raw);
    let win_path = Command::new("wslpath")
        .arg("-w")
        .arg(path)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());

    if let Some(wp) = win_path
        && !wp.is_empty()
    {
        Command::new("explorer.exe")
            .arg(wp)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        return Ok(());
    }

    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("unable to open '{s}' in WSL (install xdg-utils or wslu)"),
    ))
}

#[allow(dead_code)]
pub fn open_path(path: &Path) -> io::Result<()> {
    open_target(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_linux_env_scrubs_appimage_vars_and_restores_system_ld() {
        let mut env = BTreeMap::new();
        env.insert("DISPLAY".to_owned(), ":0".to_owned());
        env.insert("APPIMAGE".to_owned(), "/tmp/test.AppImage".to_owned());
        env.insert("APPDIR".to_owned(), "/tmp/.mount_test".to_owned());
        env.insert(
            "LD_LIBRARY_PATH".to_owned(),
            "/tmp/.mount_test/lib".to_owned(),
        );
        env.insert(
            "SYSTEM_LD_LIBRARY_PATH".to_owned(),
            "/usr/local/lib".to_owned(),
        );
        env.insert(
            "QT_PLUGIN_PATH".to_owned(),
            "/tmp/.mount_test/qt".to_owned(),
        );

        let cleaned = sanitize_linux_env(&env);
        assert_eq!(cleaned.get("DISPLAY").map(String::as_str), Some(":0"));
        assert!(!cleaned.contains_key("APPIMAGE"));
        assert!(!cleaned.contains_key("APPDIR"));
        assert!(!cleaned.contains_key("QT_PLUGIN_PATH"));
        assert_eq!(
            cleaned.get("LD_LIBRARY_PATH").map(String::as_str),
            Some("/usr/local/lib")
        );
    }

    #[test]
    fn parse_browser_env_filters_templates_and_metacharacters() {
        let browsers = parse_browser_env(Some(
            "firefox:/usr/bin/chromium:evil;rm -rf /:chrome %s:firefox:brave-browser",
        ));
        assert_eq!(
            browsers,
            vec!["firefox", "/usr/bin/chromium", "brave-browser"]
        );
    }

    #[test]
    fn option_safe_unix_arg_protects_dash_leading_paths() {
        assert_eq!(
            option_safe_unix_arg(OsStr::new("-weird.txt")),
            OsString::from("./-weird.txt")
        );
        assert_eq!(
            option_safe_unix_arg(OsStr::new("https://auth.remilia.org/oauth?a=1&b=2")),
            OsString::from("https://auth.remilia.org/oauth?a=1&b=2")
        );
    }
}
