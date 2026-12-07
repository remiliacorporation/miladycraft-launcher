use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use ss_meta::BuiltLaunchArgs;
use ss_store::atomic_write;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Fatal,
}

impl LogLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trace => "TRACE",
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
            Self::Fatal => "FATAL",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogRecord {
    pub seq: u64,
    pub timestamp: String,
    pub thread: String,
    pub level: LogLevel,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrashDiagnosis {
    pub exit_code: i32,
    pub category: String,
    pub summary: String,
    pub suggestion: String,
    pub crash_report_path: Option<PathBuf>,
}

/// Formats a single token for Java 9+ `@argfile` syntax (quoting whitespace,
/// `#`, quotes, and backslashes accurately so Windows paths and non-ASCII
/// usernames never break).
pub fn escape_java_argfile_token(token: &str) -> String {
    let needs_quotes = token.is_empty()
        || token
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '#' | '\\'));
    if !needs_quotes {
        return token.to_owned();
    }
    let mut out = String::with_capacity(token.len() + 8);
    out.push('"');
    for ch in token.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Writes a Java 9+ `@argfile` containing all JVM args, `mainClass`, and game args
/// to sidestep Windows' 32,767-character `CreateProcessW` command-line limit.
pub fn write_java_argfile(path: &Path, args: &BuiltLaunchArgs) -> Result<()> {
    let mut content = String::new();
    for a in &args.jvm_args {
        content.push_str(&escape_java_argfile_token(a));
        content.push('\n');
    }
    content.push_str(&escape_java_argfile_token(&args.main_class));
    content.push('\n');
    for a in &args.game_args {
        content.push_str(&escape_java_argfile_token(a));
        content.push('\n');
    }
    atomic_write(path, content.as_bytes())
}

pub struct SpawnedProcess {
    pub pid: Option<u32>,
    pub child: Child,
    pub argfile_path: Option<PathBuf>,
}

/// Spawns Minecraft directly via argv (never a shell string), using a Java 9+
/// `@argfile` (or `CLASSPATH` env on Java 8) and streaming parsed log lines.
pub fn spawn_minecraft(
    java_exe: &Path,
    java_major: u32,
    game_dir: &Path,
    run_dir: &Path,
    args: &BuiltLaunchArgs,
    log_tx: mpsc::UnboundedSender<LogRecord>,
) -> Result<SpawnedProcess> {
    fs::create_dir_all(game_dir)?;
    fs::create_dir_all(run_dir)?;

    let mut cmd = Command::new(java_exe);
    cmd.current_dir(game_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(false);

    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000);
    }

    let argfile_path = if java_major >= 9 {
        let af = run_dir.join("launch.args");
        write_java_argfile(&af, args)?;
        cmd.arg(format!("@{}", clean_path(&af)));
        Some(af)
    } else {
        // Java 8 has no @argfile: strip -cp <classpath> from argv and pass via CLASSPATH env!
        let mut i = 0;
        let mut env_cp = None;
        while i < args.jvm_args.len() {
            if (args.jvm_args[i] == "-cp" || args.jvm_args[i] == "-classpath")
                && i + 1 < args.jvm_args.len()
            {
                env_cp = Some(args.jvm_args[i + 1].clone());
                i += 2;
                continue;
            }
            cmd.arg(&args.jvm_args[i]);
            i += 1;
        }
        if let Some(cp) = env_cp {
            cmd.env("CLASSPATH", cp);
        }
        cmd.arg(&args.main_class);
        cmd.args(&args.game_args);
        None
    };

    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to spawn Java at {}", java_exe.display()))?;
    let pid = child.id();

    let seq = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1));
    if let Some(stdout) = child.stdout.take() {
        let tx = log_tx.clone();
        let seq_c = std::sync::Arc::clone(&seq);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            let mut xml_buf = String::new();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(rec) = parse_stream_line(&line, &mut xml_buf, LogLevel::Info, &seq_c) {
                    let _ = tx.send(rec);
                }
            }
        });
    }
    if let Some(stderr) = child.stderr.take() {
        let tx = log_tx;
        let seq_c = seq;
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            let mut xml_buf = String::new();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(rec) = parse_stream_line(&line, &mut xml_buf, LogLevel::Error, &seq_c) {
                    let _ = tx.send(rec);
                }
            }
        });
    }

    Ok(SpawnedProcess {
        pid,
        child,
        argfile_path,
    })
}

fn parse_stream_line(
    line: &str,
    xml_buf: &mut String,
    default_level: LogLevel,
    seq: &std::sync::atomic::AtomicU64,
) -> Option<LogRecord> {
    let trimmed = line.trim();
    if trimmed.starts_with("<log4j:Event") || !xml_buf.is_empty() {
        xml_buf.push_str(line);
        xml_buf.push('\n');
        if trimmed.contains("</log4j:Event>") {
            let full = std::mem::take(xml_buf);
            let id = seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Some(parse_log4j_xml(&full, id, default_level));
        }
        return None;
    }
    if trimmed.is_empty() {
        return None;
    }
    let id = seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Some(parse_plain_log_line(line, id, default_level))
}

/// Parses both `<log4j:Event>` XML blocks and `[HH:MM:SS] [Thread/LEVEL]: msg` lines.
pub fn parse_log4j_xml(xml: &str, seq: u64, default_level: LogLevel) -> LogRecord {
    let level =
        extract_xml_attr(xml, "level").map_or(default_level, |s| parse_level(&s, default_level));
    let thread = extract_xml_attr(xml, "thread").unwrap_or_else(|| "main".to_owned());
    let message = if let Some(start) = xml.find("<![CDATA[")
        && let Some(end) = xml[start + 9..].find("]]>")
    {
        xml[start + 9..start + 9 + end].trim().to_owned()
    } else {
        xml.trim().to_owned()
    };
    LogRecord {
        seq,
        timestamp: Utc::now().format("%H:%M:%S").to_string(),
        thread,
        level,
        message,
    }
}

pub fn parse_plain_log_line(line: &str, seq: u64, default_level: LogLevel) -> LogRecord {
    let mut timestamp = Utc::now().format("%H:%M:%S").to_string();
    let mut thread = "game".to_owned();
    let mut level = default_level;
    let mut msg = line;

    if let Some(rest) = line.strip_prefix('[')
        && let Some((ts, after_ts)) = rest.split_once(']')
    {
        if ts.len() >= 8 && ts.contains(':') {
            timestamp = ts.to_owned();
            let after_ts = after_ts.trim_start();
            if let Some(rest2) = after_ts.strip_prefix('[')
                && let Some((tl, after_tl)) = rest2.split_once(']')
            {
                if let Some((th, lv)) = tl.rsplit_once('/') {
                    thread = th.to_owned();
                    level = parse_level(lv, default_level);
                }
                msg = after_tl.trim_start_matches(':').trim_start();
            }
        }
    } else {
        let lower = line.to_ascii_lowercase();
        if lower.contains("exception") || lower.contains("error:") || lower.contains("fatal") {
            level = LogLevel::Error;
        } else if lower.contains("warn") {
            level = LogLevel::Warn;
        }
    }

    LogRecord {
        seq,
        timestamp,
        thread,
        level,
        message: msg.to_owned(),
    }
}

fn extract_xml_attr(xml: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    let start = xml.find(&needle)? + needle.len();
    let end = xml[start..].find('"')?;
    Some(xml[start..start + end].to_owned())
}

fn parse_level(raw: &str, fallback: LogLevel) -> LogLevel {
    match raw.trim().to_ascii_uppercase().as_str() {
        "TRACE" => LogLevel::Trace,
        "DEBUG" => LogLevel::Debug,
        "INFO" => LogLevel::Info,
        "WARN" | "WARNING" => LogLevel::Warn,
        "ERROR" => LogLevel::Error,
        "FATAL" => LogLevel::Fatal,
        _ => fallback,
    }
}

/// Classifies non-zero Minecraft exits into actionable human diagnostics.
pub fn diagnose_crash(
    exit_code: i32,
    recent_logs: &[LogRecord],
    game_dir: &Path,
) -> CrashDiagnosis {
    let joined: String = recent_logs
        .iter()
        .rev()
        .take(250)
        .map(|r| r.message.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let lower = joined.to_ascii_lowercase();
    let crash_report_path = find_latest_crash_report(game_dir);

    if lower.contains("outofmemoryerror") || lower.contains("java heap space") {
        return CrashDiagnosis {
            exit_code,
            category: "Out of Memory".to_owned(),
            summary: "Minecraft ran out of JVM heap memory.".to_owned(),
            suggestion: "Increase Max RAM in Instance Settings -> Java & Memory (6144 MB recommended for large NeoForge packs).".to_owned(),
            crash_report_path,
        };
    }
    if lower.contains("security manager is deprecated")
        || lower.contains("securitymanager")
            && (lower.contains("unsupportedoperationexception")
                || lower.contains("permanently disabled"))
    {
        return CrashDiagnosis {
            exit_code,
            category: "Java 24/25 SecurityManager Removal (JEP 486)".to_owned(),
            summary: "A legacy mod attempted to use Java's removed SecurityManager API on Java 24/25.".to_owned(),
            suggestion: "Switch this 1.21.1 instance back to Managed Eclipse Temurin Java 21 in Instance Settings -> Version, Loader & Java.".to_owned(),
            crash_report_path,
        };
    }
    if lower.contains("unsupportedclassversionerror") {
        return CrashDiagnosis {
            exit_code,
            category: "Java Version Mismatch".to_owned(),
            summary: "A mod or Minecraft requires a newer Java version than the one selected.".to_owned(),
            suggestion: "Switch Java Runtime back to Managed Eclipse Temurin (Java 21 for 1.21.1, Java 25 for 26.1.2+).".to_owned(),
            crash_report_path,
        };
    }
    if lower.contains("missing or unsupported mandatory dependencies")
        || lower.contains("modloadingexception")
        || lower.contains("modloadingissue")
    {
        return CrashDiagnosis {
            exit_code,
            category: "Mod Dependency / Load Error".to_owned(),
            summary: "NeoForge/Fabric failed to load one or more mods due to a missing dependency or version conflict.".to_owned(),
            suggestion: "Check the red ERROR lines in the Console tab or re-sync the pack to restore matching mod versions.".to_owned(),
            crash_report_path,
        };
    }
    if lower.contains("mixinapplyerror") || lower.contains("mixintransformererror") {
        return CrashDiagnosis {
            exit_code,
            category: "Mixin Compatibility Error".to_owned(),
            summary: "A mod's bytecode mixin failed to apply cleanly against this Minecraft/loader version.".to_owned(),
            suggestion: "Inspect the stack trace in Console to identify the offending mod and disable or update it.".to_owned(),
            crash_report_path,
        };
    }
    if lower.contains("glfw error")
        || lower.contains("wgl:")
        || lower.contains("failed to create window")
        || lower.contains("opengl")
    {
        return CrashDiagnosis {
            exit_code,
            category: "Graphics / OpenGL Driver Error".to_owned(),
            summary: "GLFW/OpenGL could not initialize a graphics context.".to_owned(),
            suggestion: "Update your GPU drivers; on Linux Wayland/NVIDIA try launching with XWayland or check Mesa drivers.".to_owned(),
            crash_report_path,
        };
    }

    CrashDiagnosis {
        exit_code,
        category: "Game Crashed".to_owned(),
        summary: format!("Minecraft exited unexpectedly with code {exit_code}."),
        suggestion: if crash_report_path.is_some() {
            "Open the crash report or check the ERROR entries in Console for details.".to_owned()
        } else {
            "Check the ERROR entries in Console for the cause of exit.".to_owned()
        },
        crash_report_path,
    }
}

fn find_latest_crash_report(game_dir: &Path) -> Option<PathBuf> {
    let dir = game_dir.join("crash-reports");
    if !dir.is_dir() {
        return None;
    }
    fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .max_by_key(|p| fs::metadata(p).and_then(|m| m.modified()).ok())
}

fn clean_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return stripped.to_owned();
        }
    }
    s.into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java_argfile_escapes_windows_paths_and_spaces() {
        assert_eq!(escape_java_argfile_token("-Xmx6144M"), "-Xmx6144M");
        assert_eq!(
            escape_java_argfile_token(r"C:\Users\Onno Test\libs\a.jar"),
            r#""C:\\Users\\Onno Test\\libs\\a.jar""#
        );
    }

    #[test]
    fn parses_plain_and_xml_log_records_and_diagnoses_oom() {
        let p = parse_plain_log_line(
            "[16:40:12] [Render thread/WARN]: Shader fallback active",
            1,
            LogLevel::Info,
        );
        assert_eq!(p.level, LogLevel::Warn);
        assert_eq!(p.thread, "Render thread");
        assert_eq!(p.message, "Shader fallback active");

        let x = parse_log4j_xml(
            r#"<log4j:Event logger="net.minecraft" level="ERROR" thread="Server thread"><log4j:Message><![CDATA[java.lang.OutOfMemoryError: Java heap space]]></log4j:Message></log4j:Event>"#,
            2,
            LogLevel::Info,
        );
        assert_eq!(x.level, LogLevel::Error);
        let tmp = tempfile::tempdir().unwrap();
        let diag = diagnose_crash(1, &[p, x], tmp.path());
        assert_eq!(diag.category, "Out of Memory");
    }
}
