use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use ss_types::{HashAlgorithm, HashSpec, hash_file, sha256_bytes};
use tempfile::NamedTempFile;

/// Renames `from` to `to`, retrying briefly on Windows sharing violations
/// (typically transient antivirus scans of freshly written JAR/EXE files).
pub fn rename_with_retry(from: &Path, to: &Path) -> Result<()> {
    let mut last_err = None;
    for attempt in 0..8_u32 {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(err) => {
                #[cfg(windows)]
                let transient = matches!(err.raw_os_error(), Some(5 | 32 | 33));
                #[cfg(not(windows))]
                let transient = false;
                if !transient {
                    // On Windows, fs::rename onto an existing file can fail with AlreadyExists;
                    // handle replacement cleanly if destination exists.
                    #[cfg(windows)]
                    if to.exists() {
                        let _ = fs::remove_file(to);
                        if fs::rename(from, to).is_ok() {
                            return Ok(());
                        }
                    }
                    return Err(err).with_context(|| {
                        format!("failed to rename {} -> {}", from.display(), to.display())
                    });
                }
                last_err = Some(err);
                thread::sleep(Duration::from_millis(40 * u64::from(attempt + 1)));
            }
        }
    }
    Err(last_err.unwrap()).with_context(|| {
        format!(
            "failed to rename {} -> {} after retries",
            from.display(),
            to.display()
        )
    })
}

/// Atomically writes `bytes` to `path` via temp file + `sync_all` + rename.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .with_context(|| format!("failed to create directory {}", parent.display()))?;
    let mut tmp = NamedTempFile::new_in(parent)
        .with_context(|| format!("failed to create temp file in {}", parent.display()))?;
    tmp.write_all(bytes)
        .with_context(|| format!("failed to write temp file for {}", path.display()))?;
    tmp.as_file()
        .sync_all()
        .with_context(|| format!("failed to sync temp file for {}", path.display()))?;
    let tmp_path = tmp.into_temp_path();
    rename_with_retry(&tmp_path, path)?;
    Ok(())
}

/// Atomically writes pretty JSON with a trailing newline.
pub fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let mut encoded = serde_json::to_vec_pretty(value)?;
    encoded.push(b'\n');
    atomic_write(path, &encoded)
}

/// Cross-process exclusive advisory file lock.
pub struct FileLock {
    file: File,
    path: PathBuf,
}

impl FileLock {
    pub fn acquire(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)
            .with_context(|| format!("failed to open lock file {}", path.display()))?;
        file.lock_exclusive()
            .with_context(|| format!("failed to acquire lock {}", path.display()))?;
        Ok(Self {
            file,
            path: path.to_path_buf(),
        })
    }

    pub fn try_acquire(path: &Path) -> Result<Option<Self>> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)
            .with_context(|| format!("failed to open lock file {}", path.display()))?;
        match file.try_lock_exclusive() {
            Ok(()) => Ok(Some(Self {
                file,
                path: path.to_path_buf(),
            })),
            Err(err)
                if err.kind() == std::io::ErrorKind::WouldBlock
                    || (cfg!(windows) && matches!(err.raw_os_error(), Some(32 | 33))) =>
            {
                Ok(None)
            }
            Err(err) => Err(err).with_context(|| format!("failed to try-lock {}", path.display())),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Immutable SHA-256 content-addressed store (`objects/sha256/<hh>/<sha256>`).
#[derive(Debug, Clone)]
pub struct ContentStore {
    root: PathBuf,
}

impl ContentStore {
    pub fn open(root: PathBuf) -> Result<Self> {
        fs::create_dir_all(root.join("objects").join("sha256"))
            .with_context(|| format!("failed to initialize content store at {}", root.display()))?;
        fs::create_dir_all(root.join("tmp")).with_context(|| {
            format!("failed to initialize store temp dir at {}", root.display())
        })?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn tmp_dir(&self) -> PathBuf {
        self.root.join("tmp")
    }

    pub fn object_path(&self, sha256: &str) -> Result<PathBuf> {
        let spec = HashSpec::sha256(sha256)?;
        let prefix = &spec.value[..2];
        Ok(self
            .root
            .join("objects")
            .join("sha256")
            .join(prefix)
            .join(&spec.value))
    }

    pub fn has(&self, sha256: &str) -> bool {
        self.object_path(sha256).is_ok_and(|path| path.is_file())
    }

    pub fn verify(&self, sha256: &str) -> Result<bool> {
        let path = self.object_path(sha256)?;
        if !path.is_file() {
            return Ok(false);
        }
        let observed = hash_file(HashAlgorithm::Sha256, &path)?;
        Ok(observed.eq_ignore_ascii_case(sha256))
    }

    /// Removes a stored object (e.g. when a cryptographic repair detects CAS corruption).
    pub fn evict(&self, sha256: &str) -> Result<bool> {
        let path = self.object_path(sha256)?;
        if path.is_file() {
            fs::remove_file(&path)
                .with_context(|| format!("failed to evict object {}", path.display()))?;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn put_bytes(&self, bytes: &[u8]) -> Result<String> {
        let digest = sha256_bytes(bytes);
        let target = self.object_path(&digest)?;
        if target.is_file() {
            return Ok(digest);
        }
        atomic_write(&target, bytes)?;
        Ok(digest)
    }

    /// Commits a temp file whose SHA-256 has already been computed into the store.
    pub fn commit_temp_file(&self, temp_path: &Path, sha256: &str) -> Result<PathBuf> {
        let target = self.object_path(sha256)?;
        if target.is_file() {
            let _ = fs::remove_file(temp_path);
            return Ok(target);
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        rename_with_retry(temp_path, &target)?;
        Ok(target)
    }

    /// Places a stored object at `dest`. Uses hardlinking when `allow_hardlink`
    /// is true (e.g. immutable mod JARs, resource packs, shader packs), falling
    /// back cleanly to copy on cross-volume links. Mutable files always copy.
    pub fn materialize(&self, sha256: &str, dest: &Path, allow_hardlink: bool) -> Result<()> {
        let src = self.object_path(sha256)?;
        if !src.is_file() {
            bail!("object {sha256} missing from content store");
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        if dest.exists() {
            let _ = fs::remove_file(dest);
        }
        if allow_hardlink && fs::hard_link(&src, dest).is_ok() {
            return Ok(());
        }
        let parent = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let tmp = NamedTempFile::new_in(parent)?;
        let tmp_path = tmp.into_temp_path();
        fs::copy(&src, &tmp_path)
            .with_context(|| format!("failed to copy {} -> {}", src.display(), dest.display()))?;
        rename_with_retry(&tmp_path, dest)?;
        Ok(())
    }

    pub fn read_bytes(&self, sha256: &str) -> Result<Vec<u8>> {
        let src = self.object_path(sha256)?;
        fs::read(&src).with_context(|| format!("failed to read object {sha256}"))
    }
}

/// Crash-safe roll-forward journal recorded before mutating an instance directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncJournal {
    pub schema: u32,
    pub target_manifest_sha256: String,
    pub started_at: String,
    pub pending_paths: Vec<String>,
}

impl SyncJournal {
    pub fn write(
        path: &Path,
        target_manifest_sha256: String,
        pending_paths: Vec<String>,
    ) -> Result<Self> {
        let journal = Self {
            schema: 1,
            target_manifest_sha256,
            started_at: chrono::Utc::now().to_rfc3339(),
            pending_paths,
        };
        atomic_write_json(path, &journal)?;
        Ok(journal)
    }

    pub fn read_if_present(path: &Path) -> Result<Option<Self>> {
        if !path.is_file() {
            return Ok(None);
        }
        let bytes = fs::read(path)?;
        Ok(Some(serde_json::from_slice(&bytes)?))
    }

    pub fn clear(path: &Path) {
        let _ = fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_store_puts_verifies_and_materializes() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ContentStore::open(tmp.path().join("store")).unwrap();
        let digest = store.put_bytes(b"hello smoothstone").unwrap();
        assert!(store.has(&digest));
        assert!(store.verify(&digest).unwrap());

        let dest_link = tmp.path().join("out/mod.jar");
        store.materialize(&digest, &dest_link, true).unwrap();
        assert_eq!(fs::read(&dest_link).unwrap(), b"hello smoothstone");

        let dest_copy = tmp.path().join("out/config.toml");
        store.materialize(&digest, &dest_copy, false).unwrap();
        assert_eq!(fs::read(&dest_copy).unwrap(), b"hello smoothstone");
    }

    #[test]
    fn file_lock_blocks_concurrent_try_acquire() {
        let tmp = tempfile::tempdir().unwrap();
        let lock_path = tmp.path().join("instance.lock");
        let _guard = FileLock::acquire(&lock_path).unwrap();
        assert!(FileLock::try_acquire(&lock_path).unwrap().is_none());
    }
}
