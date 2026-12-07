use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Result, bail};

const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

pub fn normalize_relative(raw: &str) -> String {
    raw.replace('\\', "/").trim_start_matches("./").to_owned()
}

/// Validates that a relative path is portable across Windows, Linux, and macOS
/// and cannot escape its target root directory.
pub fn validate_relative_path(raw: &str) -> Result<String> {
    let normalized = normalize_relative(raw);
    if normalized.is_empty() {
        bail!("relative path must not be empty");
    }
    let path = Path::new(&normalized);
    if path.is_absolute() {
        bail!("absolute path is forbidden: '{raw}'");
    }
    for segment in normalized.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            bail!("unsafe path segment in '{raw}'");
        }
        if segment.contains(':')
            || segment
                .chars()
                .any(|c| c.is_control() || matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
        {
            bail!("forbidden character in path '{raw}'");
        }
        if segment.ends_with(' ') || segment.ends_with('.') {
            bail!("trailing dot or space in Windows-unsafe path '{raw}'");
        }
        let stem = segment.split('.').next().unwrap_or(segment);
        if WINDOWS_RESERVED_NAMES
            .iter()
            .any(|reserved| reserved.eq_ignore_ascii_case(stem))
        {
            bail!("Windows reserved device name in path '{raw}'");
        }
    }
    for component in path.components() {
        if !matches!(component, Component::Normal(_)) {
            bail!("non-normal component in path '{raw}'");
        }
    }
    Ok(normalized)
}

/// Joins a validated relative path onto `root`, rejecting any existing symlink
/// or Windows reparse point along the path.
pub fn safe_join(root: &Path, relative: &str) -> Result<PathBuf> {
    safe_join_allowing_top_symlinks(root, relative, &[])
}

/// Joins a validated relative path onto `root`, rejecting any symlink or
/// Windows reparse point along the path EXCEPT top-level directory names
/// explicitly allowlisted by the caller (such as a server instance's shared
/// `config` symlink). Deeper symlinks inside an allowlisted directory are still
/// rejected.
pub fn safe_join_allowing_top_symlinks(
    root: &Path,
    relative: &str,
    allowed_top_symlinks: &[String],
) -> Result<PathBuf> {
    let normalized = validate_relative_path(relative)?;
    let mut destination = root.to_path_buf();
    for (idx, segment) in normalized.split('/').enumerate() {
        destination.push(segment);
        match fs::symlink_metadata(&destination) {
            Ok(metadata) => {
                #[cfg(windows)]
                let is_reparse = {
                    use std::os::windows::fs::MetadataExt;
                    metadata.file_attributes() & 0x0400 != 0
                };
                #[cfg(not(windows))]
                let is_reparse = false;
                if metadata.file_type().is_symlink() || is_reparse {
                    let allowed_top =
                        idx == 0 && allowed_top_symlinks.iter().any(|name| name == segment);
                    if !allowed_top {
                        bail!(
                            "path crosses a symlink or reparse point: {}",
                            destination.display()
                        );
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(destination)
}

/// Detects case-insensitive path collisions (critical when Linux-authored packs run on Windows/macOS).
pub fn detect_case_collisions<'a>(
    paths: impl IntoIterator<Item = &'a str>,
) -> Vec<(String, String)> {
    let mut seen = BTreeMap::<String, String>::new();
    let mut collisions = Vec::new();
    for path in paths {
        let lower = path.to_ascii_lowercase();
        if let Some(prev) = seen.get(&lower) {
            if prev != path {
                collisions.push((prev.clone(), path.to_owned()));
            }
        } else {
            seen.insert(lower, path.to_owned());
        }
    }
    collisions
}

#[cfg(test)]
mod tests {
    use super::{detect_case_collisions, validate_relative_path};

    #[test]
    fn rejects_traversal_and_windows_reserved_names() {
        assert!(validate_relative_path("../escape").is_err());
        assert!(validate_relative_path("/etc/passwd").is_err());
        assert!(validate_relative_path("config/CON.toml").is_err());
        assert!(validate_relative_path("mods/bad:name.jar").is_err());
        assert_eq!(
            validate_relative_path(r"mods\foo.jar").unwrap(),
            "mods/foo.jar"
        );
    }

    #[test]
    fn catches_case_insensitive_collisions() {
        let collisions = detect_case_collisions(["config/Foo.toml", "config/foo.toml"]);
        assert_eq!(collisions.len(), 1);
    }
}
