//! Encrypted credential vault using XChaCha20-Poly1305 keyed by a 32-byte
//! master key protected by the host OS keystore (Windows DPAPI, macOS Keychain,
//! Linux Secret Service) with an honest `0600` local keyfile fallback.
//!
//! Keeping only the 32-byte key in the OS keystore sidesteps Windows Credential
//! Manager's 2560-byte blob limit, which Microsoft OAuth + Minecraft tokens exceed.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, anyhow, bail};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use ss_store::{FileLock, atomic_write};

const VAULT_MAGIC: &[u8; 8] = b"SSVLT001";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultKeyBackend {
    WindowsDpapi,
    MacOsKeychain,
    LinuxSecretTool,
    LocalKeyFile0600,
    InMemory,
}

impl VaultKeyBackend {
    pub const fn description(self) -> &'static str {
        match self {
            Self::WindowsDpapi => "Encrypted vault (Windows DPAPI master key)",
            Self::MacOsKeychain => "Encrypted vault (macOS Keychain master key)",
            Self::LinuxSecretTool => "Encrypted vault (Linux Secret Service master key)",
            Self::LocalKeyFile0600 => {
                "Encrypted vault (local 0600 keyfile — no OS keystore active)"
            }
            Self::InMemory => "In-memory test vault",
        }
    }
}

pub trait TokenVault: Send + Sync {
    fn backend(&self) -> VaultKeyBackend;
    fn get_secret(&self, key: &str) -> Result<Option<String>>;
    fn set_secret(&self, key: &str, value: &str) -> Result<()>;
    fn delete_secret(&self, key: &str) -> Result<()>;
}

/// File-backed XChaCha20-Poly1305 encrypted token vault.
pub struct EncryptedFileVault {
    dir: PathBuf,
    backend: VaultKeyBackend,
    master_key: [u8; 32],
}

impl EncryptedFileVault {
    pub fn open(dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(&dir)
            .with_context(|| format!("failed to create vault directory {}", dir.display()))?;
        let (master_key, backend) = load_or_create_master_key(&dir)?;
        Ok(Self {
            dir,
            backend,
            master_key,
        })
    }

    fn vault_path(&self) -> PathBuf {
        self.dir.join("vault.enc")
    }

    fn lock_path(&self) -> PathBuf {
        self.dir.join(".vault.lock")
    }

    fn read_map(&self) -> Result<BTreeMap<String, String>> {
        let path = self.vault_path();
        if !path.is_file() {
            return Ok(BTreeMap::new());
        }
        let raw = fs::read(&path)?;
        if raw.len() < VAULT_MAGIC.len() + 24 {
            bail!("encrypted vault file is truncated or corrupt");
        }
        if &raw[..VAULT_MAGIC.len()] != VAULT_MAGIC {
            bail!("encrypted vault file has invalid magic header");
        }
        let nonce_bytes = &raw[VAULT_MAGIC.len()..VAULT_MAGIC.len() + 24];
        let ciphertext = &raw[VAULT_MAGIC.len() + 24..];
        let cipher = XChaCha20Poly1305::new((&self.master_key).into());
        let plaintext = cipher
            .decrypt(XNonce::from_slice(nonce_bytes), ciphertext)
            .map_err(|_| {
                anyhow!("failed to decrypt token vault (master key mismatch or corrupted file)")
            })?;
        serde_json::from_slice(&plaintext).context("corrupt token vault JSON payload")
    }

    fn write_map(&self, map: &BTreeMap<String, String>) -> Result<()> {
        let plaintext = serde_json::to_vec(map)?;
        let mut nonce = [0_u8; 24];
        OsRng.fill_bytes(&mut nonce);
        let cipher = XChaCha20Poly1305::new((&self.master_key).into());
        let ciphertext = cipher
            .encrypt(XNonce::from_slice(&nonce), plaintext.as_slice())
            .map_err(|_| anyhow!("failed to encrypt token vault"))?;
        let mut out = Vec::with_capacity(VAULT_MAGIC.len() + nonce.len() + ciphertext.len());
        out.extend_from_slice(VAULT_MAGIC);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ciphertext);
        let path = self.vault_path();
        atomic_write(&path, &out)?;
        restrict_file_permissions(&path);
        Ok(())
    }
}

impl TokenVault for EncryptedFileVault {
    fn backend(&self) -> VaultKeyBackend {
        self.backend
    }

    fn get_secret(&self, key: &str) -> Result<Option<String>> {
        let _lock = FileLock::acquire(&self.lock_path())?;
        let map = self.read_map()?;
        Ok(map.get(key).cloned())
    }

    fn set_secret(&self, key: &str, value: &str) -> Result<()> {
        let _lock = FileLock::acquire(&self.lock_path())?;
        let mut map = self.read_map().unwrap_or_default();
        map.insert(key.to_owned(), value.to_owned());
        self.write_map(&map)
    }

    fn delete_secret(&self, key: &str) -> Result<()> {
        let _lock = FileLock::acquire(&self.lock_path())?;
        let mut map = self.read_map().unwrap_or_default();
        if map.remove(key).is_some() {
            self.write_map(&map)?;
        }
        Ok(())
    }
}

/// Deterministic in-memory vault for unit tests.
#[derive(Default)]
pub struct MemoryVault {
    entries: Mutex<BTreeMap<String, String>>,
}

impl TokenVault for MemoryVault {
    fn backend(&self) -> VaultKeyBackend {
        VaultKeyBackend::InMemory
    }

    fn get_secret(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(key)
            .cloned())
    }

    fn set_secret(&self, key: &str, value: &str) -> Result<()> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key.to_owned(), value.to_owned());
        Ok(())
    }

    fn delete_secret(&self, key: &str) -> Result<()> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(key);
        Ok(())
    }
}

fn load_or_create_master_key(dir: &Path) -> Result<([u8; 32], VaultKeyBackend)> {
    #[cfg(windows)]
    {
        let dpapi_path = dir.join("vault.key.dpapi");
        if dpapi_path.is_file() {
            let protected = fs::read(&dpapi_path)?;
            if let Ok(raw) = windows_dpapi::unprotect(&protected)
                && let Ok(key) = <[u8; 32]>::try_from(raw.as_slice())
            {
                return Ok((key, VaultKeyBackend::WindowsDpapi));
            }
        }
        let mut key = [0_u8; 32];
        OsRng.fill_bytes(&mut key);
        if let Ok(protected) = windows_dpapi::protect(&key) {
            atomic_write(&dpapi_path, &protected)?;
            return Ok((key, VaultKeyBackend::WindowsDpapi));
        }
        load_or_create_local_keyfile(dir)
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(key) = macos_keychain::load_key() {
            return Ok((key, VaultKeyBackend::MacOsKeychain));
        }
        let local_path = dir.join("vault.key");
        if local_path.is_file() {
            return load_or_create_local_keyfile(dir);
        }
        let mut key = [0_u8; 32];
        OsRng.fill_bytes(&mut key);
        if macos_keychain::store_key(&key) {
            return Ok((key, VaultKeyBackend::MacOsKeychain));
        }
        return save_local_keyfile(&local_path, key);
    }

    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        if let Some(key) = linux_secret_tool::load_key() {
            return Ok((key, VaultKeyBackend::LinuxSecretTool));
        }
        let local_path = dir.join("vault.key");
        if local_path.is_file() {
            return load_or_create_local_keyfile(dir);
        }
        let mut key = [0_u8; 32];
        OsRng.fill_bytes(&mut key);
        if linux_secret_tool::store_key(&key) {
            return Ok((key, VaultKeyBackend::LinuxSecretTool));
        }
        save_local_keyfile(&local_path, key)
    }
}

fn load_or_create_local_keyfile(dir: &Path) -> Result<([u8; 32], VaultKeyBackend)> {
    let path = dir.join("vault.key");
    if path.is_file() {
        let hex_text = fs::read_to_string(&path)?;
        let bytes = hex::decode(hex_text.trim()).context("corrupt local vault.key")?;
        let key: [u8; 32] = bytes
            .try_into()
            .map_err(|_| anyhow!("local vault.key must be 32 bytes"))?;
        return Ok((key, VaultKeyBackend::LocalKeyFile0600));
    }
    let mut key = [0_u8; 32];
    OsRng.fill_bytes(&mut key);
    save_local_keyfile(&path, key)
}

fn save_local_keyfile(path: &Path, key: [u8; 32]) -> Result<([u8; 32], VaultKeyBackend)> {
    atomic_write(path, hex::encode(key).as_bytes())?;
    restrict_file_permissions(path);
    Ok((key, VaultKeyBackend::LocalKeyFile0600))
}

fn restrict_file_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

#[cfg(windows)]
mod windows_dpapi {
    use std::ptr;

    use anyhow::{Result, bail};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };

    pub fn protect(plaintext: &[u8]) -> Result<Vec<u8>> {
        let mut input = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(plaintext.len())?,
            pbData: plaintext.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        };
        // SAFETY: `input` points to valid immutable plaintext bytes for the duration
        // of the call, `output` is a valid out-parameter, and optional pointers are null.
        let ok = unsafe {
            CryptProtectData(
                &raw mut input,
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &raw mut output,
            )
        };
        if ok == 0 || output.pbData.is_null() {
            bail!("Windows DPAPI CryptProtectData failed");
        }
        // SAFETY: `output.pbData` was allocated by CryptProtectData with length `output.cbData`.
        let protected =
            unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
        // SAFETY: `output.pbData` must be freed via `LocalFree` per MSDN contract.
        unsafe {
            LocalFree(output.pbData.cast());
        }
        Ok(protected)
    }

    pub fn unprotect(ciphertext: &[u8]) -> Result<Vec<u8>> {
        let mut input = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(ciphertext.len())?,
            pbData: ciphertext.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        };
        // SAFETY: `input` points to valid ciphertext bytes and `output` is writable.
        let ok = unsafe {
            CryptUnprotectData(
                &raw mut input,
                ptr::null_mut(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &raw mut output,
            )
        };
        if ok == 0 || output.pbData.is_null() {
            bail!("Windows DPAPI CryptUnprotectData failed");
        }
        // SAFETY: `output.pbData` was allocated by CryptUnprotectData with length `output.cbData`.
        let plaintext =
            unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
        // SAFETY: `output.pbData` must be freed via `LocalFree` per MSDN contract.
        unsafe {
            LocalFree(output.pbData.cast());
        }
        Ok(plaintext)
    }
}

#[cfg(target_os = "macos")]
mod macos_keychain {
    use std::process::Command;

    const SERVICE: &str = "com.remiliacorporation.miladycraft-launcher";
    const ACCOUNT: &str = "vault-master-key";

    pub fn load_key() -> Option<[u8; 32]> {
        let output = Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", SERVICE, "-a", ACCOUNT, "-w"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let hex_str = String::from_utf8(output.stdout).ok()?;
        let bytes = hex::decode(hex_str.trim()).ok()?;
        bytes.try_into().ok()
    }

    pub fn store_key(key: &[u8; 32]) -> bool {
        let encoded = hex::encode(key);
        Command::new("/usr/bin/security")
            .args([
                "add-generic-password",
                "-U",
                "-s",
                SERVICE,
                "-a",
                ACCOUNT,
                "-w",
                &encoded,
            ])
            .status()
            .is_ok_and(|s| s.success())
    }
}

#[cfg(all(not(windows), not(target_os = "macos")))]
mod linux_secret_tool {
    use std::io::Write;
    use std::process::{Command, Stdio};

    pub fn load_key() -> Option<[u8; 32]> {
        let output = Command::new("secret-tool")
            .args([
                "lookup",
                "application",
                "miladycraft-launcher",
                "key",
                "vault-master-key",
            ])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let hex_str = String::from_utf8(output.stdout).ok()?;
        let bytes = hex::decode(hex_str.trim()).ok()?;
        bytes.try_into().ok()
    }

    pub fn store_key(key: &[u8; 32]) -> bool {
        let Ok(mut child) = Command::new("secret-tool")
            .args([
                "store",
                "--label=Miladycraft Launcher Vault Key",
                "application",
                "miladycraft-launcher",
                "key",
                "vault-master-key",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return false;
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(hex::encode(key).as_bytes());
        }
        child.wait().is_ok_and(|s| s.success())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_file_vault_roundtrips_large_tokens_across_reopen() {
        let tmp = tempfile::tempdir().unwrap();
        let big_token = "eyJhbGciOiJSUzI1NiJ9.".to_owned() + &"a".repeat(4096);
        {
            let vault = EncryptedFileVault::open(tmp.path().join("vault")).unwrap();
            vault.set_secret("msa_refresh_1", &big_token).unwrap();
            assert_eq!(
                vault.get_secret("msa_refresh_1").unwrap().as_deref(),
                Some(big_token.as_str())
            );
        }
        {
            let vault = EncryptedFileVault::open(tmp.path().join("vault")).unwrap();
            assert_eq!(
                vault.get_secret("msa_refresh_1").unwrap().as_deref(),
                Some(big_token.as_str())
            );
            vault.delete_secret("msa_refresh_1").unwrap();
            assert!(vault.get_secret("msa_refresh_1").unwrap().is_none());
        }
    }
}
