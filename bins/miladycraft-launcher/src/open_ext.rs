use std::ffi::OsStr;
use std::io;
use std::path::Path;

/// Opens a URL or local path in the OS browser/file manager, falling back cleanly
/// to Windows interop (`rundll32.exe` / `wslpath` + `explorer.exe`) when running
/// inside WSL2 where `xdg-open` / `wslview` may not be installed.
pub fn open_target<T: AsRef<OsStr>>(target: T) -> io::Result<()> {
    let raw = target.as_ref();
    if let Ok(()) = open::that_detached(raw) {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    if is_wsl() {
        return open_via_wsl_interop(raw);
    }
    open::that(raw)
}

#[cfg(target_os = "linux")]
fn is_wsl() -> bool {
    if std::env::var_os("WSL_DISTRO_NAME").is_some() || std::env::var_os("WSL_INTEROP").is_some() {
        return true;
    }
    std::fs::read_to_string("/proc/version")
        .is_ok_and(|v| v.to_ascii_lowercase().contains("microsoft"))
}

#[cfg(target_os = "linux")]
fn open_via_wsl_interop(raw: &OsStr) -> io::Result<()> {
    use std::process::{Command, Stdio};

    let s = raw.to_string_lossy();
    if s.starts_with("https://") || s.starts_with("http://") {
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
