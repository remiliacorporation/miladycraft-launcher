use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use ss_net::NetClient;
use ss_patch::{PatchAction, apply_patch_bytes};
use ss_store::{ContentStore, FileLock, SyncJournal, atomic_write, atomic_write_json};
use ss_types::{
    ChannelPointerV1, FilePolicy, HashAlgorithm, HashSpec, ManifestArtifact, ManifestV1,
    OverrideFileEntry, OwnedFileRecord, PackSide, PackSyncState, PatchLedger, hash_file, safe_join,
    safe_join_allowing_top_symlinks, sha256_bytes, validate_relative_path,
};
use zip::ZipArchive;

use crate::interop::fetch_legacy_packwiz_as_manifest;
use crate::signing::{check_anti_rollback, verify_pointer};

#[derive(Debug, Clone)]
pub struct SyncOptions {
    pub instance_dir: PathBuf,
    pub game_dir: PathBuf,
    pub side: PackSide,
    pub concurrency: usize,
    pub world_data_version: Option<u32>,
    pub allow_downgrade: bool,
    /// Top-level directory names under `game_dir` permitted to be symlinks (e.g. `["config"]`
    /// on dedicated servers whose `config` links into a shared directory). Deeper symlinks
    /// remain forbidden.
    pub allow_symlink_dirs: Vec<String>,
    /// When `pack-state.json` is absent and `packwiz.json` is present in `game_dir`, import
    /// Packwiz's `cachedFiles` ownership list so removed mods/scripts are pruned atomically
    /// during cutover to `smoothstone-pack`.
    pub migrate_packwiz: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncProgress {
    pub stage: String,
    pub completed_files: usize,
    pub total_files: usize,
    pub bytes_downloaded: u64,
    pub current_item: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncPlan {
    pub manifest_sha256: String,
    pub pack_version: String,
    pub to_install: Vec<String>,
    pub to_remove: Vec<String>,
    pub overrides_to_apply: usize,
    pub patches_to_apply: usize,
    pub skipped_disabled_mods: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncReport {
    pub manifest_sha256: String,
    pub pack_version: String,
    pub downloaded_artifacts: usize,
    pub cached_artifacts: usize,
    pub bytes_downloaded: u64,
    pub overrides_written: usize,
    pub backups_created: Vec<String>,
    pub removed_files: Vec<String>,
    pub patch_actions: Vec<PatchAction>,
}

#[derive(Debug, Clone)]
pub struct RemotePackResolution {
    pub not_modified: bool,
    pub etag: Option<String>,
    pub pointer: Option<ChannelPointerV1>,
    pub manifest: Option<ManifestV1>,
    pub manifest_sha256: Option<String>,
    pub from_legacy_packwiz: bool,
}

/// Fetches either a native `smoothstone-pack` channel pointer (`channels/<ch>.json`)
/// or falls back cleanly to a legacy Packwiz `pack.toml` URL (ONLY when no Ed25519
/// public key is pinned and no cryptographic/anti-rollback check failed).
#[allow(clippy::too_many_arguments)]
pub async fn fetch_remote_pack(
    net: &NetClient,
    pointer_url: &str,
    legacy_packwiz_url: Option<&str>,
    expected_channel: Option<&str>,
    public_key_hex: Option<&str>,
    current_etag: Option<&str>,
    current_seq: u64,
    allow_downgrade: bool,
) -> Result<RemotePackResolution> {
    enum PrimaryErr {
        Security(anyhow::Error),
        Transport(anyhow::Error),
    }

    let pinned_pubkey = public_key_hex.map(str::trim).filter(|k| !k.is_empty());

    let primary_res: std::result::Result<RemotePackResolution, PrimaryErr> = async {
        let cond = net
            .get_conditional(pointer_url, current_etag)
            .await
            .map_err(PrimaryErr::Transport)?;
        if cond.not_modified {
            return Ok(RemotePackResolution {
                not_modified: true,
                etag: cond.etag,
                pointer: None,
                manifest: None,
                manifest_sha256: None,
                from_legacy_packwiz: false,
            });
        }
        let body = cond
            .body
            .ok_or_else(|| PrimaryErr::Transport(anyhow!("empty pointer response")))?;
        let pointer: ChannelPointerV1 = serde_json::from_slice(&body)
            .with_context(|| format!("invalid channel pointer JSON at {pointer_url}"))
            .map_err(PrimaryErr::Transport)?;
        if let Some(pubkey) = pinned_pubkey {
            verify_pointer(&pointer, pubkey).map_err(PrimaryErr::Security)?;
        }
        if let Some(exp_ch) = expected_channel.map(str::trim).filter(|c| !c.is_empty())
            && !pointer.channel.eq_ignore_ascii_case(exp_ch)
        {
            return Err(PrimaryErr::Security(anyhow!(
                "channel pointer mismatch: expected channel '{exp_ch}', got '{}'",
                pointer.channel
            )));
        }
        check_anti_rollback(&pointer, current_seq, allow_downgrade)
            .map_err(PrimaryErr::Security)?;
        let manifest_bytes = net
            .get_bytes(&pointer.manifest_url)
            .await
            .map_err(PrimaryErr::Transport)?;
        let observed_sha = sha256_bytes(&manifest_bytes);
        if !observed_sha.eq_ignore_ascii_case(&pointer.manifest_sha256) {
            return Err(PrimaryErr::Security(anyhow!(
                "manifest SHA-256 mismatch: pointer declared {}, fetched {observed_sha}",
                pointer.manifest_sha256
            )));
        }
        let manifest: ManifestV1 = serde_json::from_slice(&manifest_bytes)
            .map_err(|e| PrimaryErr::Transport(anyhow::Error::from(e)))?;
        Ok(RemotePackResolution {
            not_modified: false,
            etag: cond.etag,
            pointer: Some(pointer),
            manifest: Some(manifest),
            manifest_sha256: Some(observed_sha),
            from_legacy_packwiz: false,
        })
    }
    .await;

    match primary_res {
        Ok(res) => Ok(res),
        Err(PrimaryErr::Security(sec_err)) => Err(sec_err),
        Err(PrimaryErr::Transport(primary_err)) => {
            // Never bypass a pinned Ed25519 key by falling back to unsigned legacy pack.toml!
            if pinned_pubkey.is_none()
                && let Some(legacy_url) = legacy_packwiz_url.filter(|u| !u.trim().is_empty())
            {
                let (manifest, sha) = fetch_legacy_packwiz_as_manifest(net, legacy_url)
                    .await
                    .with_context(|| {
                        format!(
                            "native pointer ({pointer_url}) failed ({primary_err:#}) and legacy Packwiz ({legacy_url}) also failed"
                        )
                    })?;
                return Ok(RemotePackResolution {
                    not_modified: false,
                    etag: None,
                    pointer: None,
                    manifest: Some(manifest),
                    manifest_sha256: Some(sha),
                    from_legacy_packwiz: true,
                });
            }
            Err(primary_err)
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PackAuditReport {
    pub missing: Vec<String>,
    pub corrupted: Vec<String>,
}

impl PackAuditReport {
    pub fn is_healthy(&self) -> bool {
        self.missing.is_empty() && self.corrupted.is_empty()
    }
}

/// Inspects `game_dir` against `state.owned_files` to detect missing or misplaced
/// `Replace`-policy pack files (such as mod JARs and managed scripts), and optionally
/// verifies SHA-256 hashes of all `Replace`-policy managed files.
///
/// Respects user-disabled mods (`<dest>.disabled`) and ignores missing/edited `Seed`/`Track`
/// configs (which mods may legitimately migrate or remove at runtime).
pub fn audit_owned_files(
    game_dir: &Path,
    state: &PackSyncState,
    verify_hashes: bool,
) -> PackAuditReport {
    audit_owned_files_allowing_symlinks(game_dir, state, verify_hashes, &[])
}

/// Same as [`audit_owned_files`], permitting explicitly trusted top-level symlinked
/// directories (such as a server instance's shared `config` symlink).
pub fn audit_owned_files_allowing_symlinks(
    game_dir: &Path,
    state: &PackSyncState,
    verify_hashes: bool,
    allow_symlink_dirs: &[String],
) -> PackAuditReport {
    let mut report = PackAuditReport::default();

    for (rel, rec) in &state.owned_files {
        if rec.policy != FilePolicy::Replace {
            continue;
        }
        let Ok(full) = safe_join_allowing_top_symlinks(game_dir, rel, allow_symlink_dirs) else {
            report.missing.push(rel.clone());
            continue;
        };
        if !full.is_file() {
            // Respect user-disabled pack mods (`mods/foo.jar.disabled`) without re-enabling them.
            if let Ok(disabled) = safe_join_allowing_top_symlinks(
                game_dir,
                &format!("{rel}.disabled"),
                allow_symlink_dirs,
            ) && disabled.is_file()
            {
                continue;
            }
            report.missing.push(rel.clone());
            continue;
        }
        if verify_hashes
            && !rec.sha256.is_empty()
            && hash_file(HashAlgorithm::Sha256, &full)
                .map_or(true, |obs| !obs.eq_ignore_ascii_case(&rec.sha256))
        {
            report.corrupted.push(rel.clone());
        }
    }
    report
}

#[derive(Debug, Deserialize)]
struct LegacyPackwizState {
    #[serde(default, rename = "cachedFiles")]
    cached_files: BTreeMap<String, LegacyPackwizCachedFile>,
}

#[derive(Debug, Deserialize)]
struct LegacyPackwizCachedFile {
    #[serde(default, rename = "cachedLocation")]
    cached_location: Option<String>,
    #[serde(default, rename = "onlyOtherSide")]
    only_other_side: bool,
    #[serde(default)]
    hash: Option<LegacyPackwizHash>,
}

#[derive(Debug, Deserialize)]
struct LegacyPackwizHash {
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    value: String,
}

fn seed_owned_from_packwiz(game_dir: &Path) -> Result<BTreeMap<String, OwnedFileRecord>> {
    let pw_path = game_dir.join("packwiz.json");
    if !pw_path.is_file() {
        return Ok(BTreeMap::new());
    }
    let parsed: LegacyPackwizState = serde_json::from_slice(
        &fs::read(&pw_path).with_context(|| format!("failed to read {}", pw_path.display()))?,
    )
    .with_context(|| format!("failed to parse legacy {}", pw_path.display()))?;
    let mut owned = BTreeMap::new();
    for (index_key, entry) in parsed.cached_files {
        if entry.only_other_side {
            continue;
        }
        let Some(raw_loc) = entry.cached_location else {
            continue;
        };
        let Ok(rel) = validate_relative_path(&raw_loc) else {
            continue;
        };
        // Never treat packwiz-installer.jar as a pack-owned file to keep; let removal clean it up or keep separate.
        if rel == "packwiz-installer.jar" {
            continue;
        }
        // For non-metafile overrides (key == cachedLocation), carry the recorded SHA-256 so
        // unmodified Packwiz configs update cleanly under FilePolicy::Track while operator-edited
        // configs stay preserved.
        let is_direct_override = validate_relative_path(&index_key).is_ok_and(|k| k == rel);
        let sha256 = if is_direct_override {
            entry
                .hash
                .filter(|h| h.kind.eq_ignore_ascii_case("sha256"))
                .map(|h| h.value)
                .unwrap_or_default()
        } else {
            String::new()
        };
        owned.insert(
            rel,
            OwnedFileRecord {
                sha256,
                mod_id: None,
                policy: FilePolicy::Replace,
            },
        );
    }
    Ok(owned)
}

pub fn load_sync_state(instance_dir: &Path) -> Result<PackSyncState> {
    let path = instance_dir.join("pack-state.json");
    if !path.is_file() {
        return Ok(PackSyncState::default());
    }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

pub fn load_patch_ledger(instance_dir: &Path) -> Result<PatchLedger> {
    let path = instance_dir.join("patch-ledger.json");
    if !path.is_file() {
        return Ok(PatchLedger::default());
    }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

/// Computes what will be added, removed, overridden, or patched without mutating disk.
pub fn plan_sync(
    manifest: &ManifestV1,
    manifest_sha256: &str,
    state: &PackSyncState,
    side: PackSide,
) -> SyncPlan {
    let mut desired_paths = BTreeSet::new();
    let mut to_install = Vec::new();
    let mut skipped_disabled = Vec::new();

    for artifact in &manifest.artifacts {
        if !artifact.side.matches_target(side) {
            continue;
        }
        if state.disabled_mod_ids.contains(&artifact.id) {
            skipped_disabled.push(artifact.id.clone());
            continue;
        }
        desired_paths.insert(artifact.dest.clone());
        let unchanged = state
            .owned_files
            .get(&artifact.dest)
            .is_some_and(|rec| artifact.sha256.as_deref() == Some(rec.sha256.as_str()));
        if !unchanged {
            to_install.push(artifact.dest.clone());
        }
    }
    for ov in &manifest.override_files {
        if ov.side.matches_target(side) {
            desired_paths.insert(ov.path.clone());
        }
    }

    let to_remove: Vec<String> = state
        .owned_files
        .keys()
        .filter(|path| !desired_paths.contains(*path))
        .cloned()
        .collect();

    SyncPlan {
        manifest_sha256: manifest_sha256.to_owned(),
        pack_version: manifest.version.clone(),
        to_install,
        to_remove,
        overrides_to_apply: manifest
            .override_files
            .iter()
            .filter(|o| o.side.matches_target(side))
            .count(),
        patches_to_apply: manifest.patches.len(),
        skipped_disabled_mods: skipped_disabled,
    }
}

/// Executes a crash-safe, transactional sync of `manifest` into `opts.game_dir`.
///
/// 1. Acquires per-instance exclusive file lock.
/// 2. Downloads all missing artifacts & overrides bundle into `ContentStore` (zero instance mutation).
/// 3. Writes `SyncJournal`.
/// 4. Materializes artifacts (hardlink for jars/packs, copy for mutable files), applies override
///    policies (`replace` with backup, `track`, `seed`), deletes only removed pack-owned files.
/// 5. Applies structured `ss-patch` rules against `patch-ledger.json`.
/// 6. Atomically commits `pack-state.json` & `patch-ledger.json`, then clears journal.
pub async fn apply_sync<F>(
    net: &NetClient,
    store: &ContentStore,
    manifest: &ManifestV1,
    manifest_sha256: &str,
    pointer_seq: u64,
    pointer_etag: Option<String>,
    opts: &SyncOptions,
    on_progress: F,
) -> Result<SyncReport>
where
    F: Fn(SyncProgress) + Send + Sync + 'static,
{
    fs::create_dir_all(&opts.instance_dir)?;
    fs::create_dir_all(&opts.game_dir)?;
    let _lock = FileLock::acquire(&opts.instance_dir.join(".sync.lock"))?;

    let mut state = load_sync_state(&opts.instance_dir)?;
    let migrated_from_packwiz = if opts.migrate_packwiz
        && state.applied_pack_version.is_none()
        && state.owned_files.is_empty()
        && opts.game_dir.join("packwiz.json").is_file()
    {
        state.owned_files = seed_owned_from_packwiz(&opts.game_dir)?;
        true
    } else {
        false
    };
    let mut ledger = load_patch_ledger(&opts.instance_dir)?;
    let progress = Arc::new(on_progress);

    // Filter active artifacts for this side, respecting user-disabled pack mod IDs.
    let active_artifacts: Vec<ManifestArtifact> = manifest
        .artifacts
        .iter()
        .filter(|a| a.side.matches_target(opts.side))
        .filter(|a| !state.disabled_mod_ids.contains(&a.id))
        .cloned()
        .collect();

    let total_files = active_artifacts.len() + usize::from(manifest.overrides_bundle.is_some());
    let completed = Arc::new(AtomicUsize::new(0));
    let bytes_downloaded = Arc::new(AtomicU64::new(0));
    let downloaded_count = Arc::new(AtomicUsize::new(0));
    let cached_count = Arc::new(AtomicUsize::new(0));

    // Phase 1: fetch all artifacts into CAS concurrently. Zero mutation to game_dir.
    let concurrency = opts.concurrency.clamp(1, 32);
    let mut resolved_shas = BTreeMap::<String, String>::new();

    {
        let mut stream = futures_util::stream::iter(active_artifacts.iter().cloned())
            .map(|artifact| {
                let net = net.clone();
                let store = store.clone();
                let completed = Arc::clone(&completed);
                let bytes_downloaded = Arc::clone(&bytes_downloaded);
                let downloaded_count = Arc::clone(&downloaded_count);
                let cached_count = Arc::clone(&cached_count);
                let progress = Arc::clone(&progress);
                let prev_sha = state
                    .owned_files
                    .get(&artifact.dest)
                    .map(|r| r.sha256.clone());
                async move {
                    // When a manifest only carries an upstream hash (e.g. Modrinth sha512 or
                    // CurseForge sha1/murmur2 from Packwiz imports), verify our previously recorded
                    // CAS object locally against that upstream hash so updates and self-heals avoid
                    // re-downloading intact mods over the network.
                    let cached_via_upstream = if artifact.sha256.is_none()
                        && let Some(prev) = prev_sha.clone()
                        && let Some(up) = artifact.upstream_hash.clone()
                    {
                        let store_check = store.clone();
                        tokio::task::spawn_blocking(move || {
                            let Ok(obj_path) = store_check.object_path(&prev) else {
                                return None;
                            };
                            if !obj_path.is_file() {
                                return None;
                            }
                            let up_ok = hash_file(up.algorithm, &obj_path)
                                .is_ok_and(|obs| obs.eq_ignore_ascii_case(&up.value));
                            if up_ok && store_check.verify(&prev).unwrap_or(false) {
                                Some(prev)
                            } else {
                                None
                            }
                        })
                        .await
                        .ok()
                        .flatten()
                    } else {
                        None
                    };

                    let (sha256, from_cache) = if let Some(hit) = cached_via_upstream {
                        (hit, true)
                    } else {
                        let hash_spec = artifact.preferred_hash();
                        let bytes_ref = Arc::clone(&bytes_downloaded);
                        let outcome = net
                            .download_to_store(
                                &store,
                                &artifact.sources,
                                hash_spec.as_ref(),
                                move |n| {
                                    bytes_ref.fetch_add(n, Ordering::Relaxed);
                                },
                            )
                            .await
                            .with_context(|| {
                                format!(
                                    "failed to download pack artifact '{}' ({})",
                                    artifact.name, artifact.dest
                                )
                            })?;
                        (outcome.sha256, outcome.from_cache)
                    };
                    if from_cache {
                        cached_count.fetch_add(1, Ordering::Relaxed);
                    } else {
                        downloaded_count.fetch_add(1, Ordering::Relaxed);
                    }
                    let done = completed.fetch_add(1, Ordering::Relaxed) + 1;
                    progress(SyncProgress {
                        stage: "Downloading pack files".to_owned(),
                        completed_files: done,
                        total_files,
                        bytes_downloaded: bytes_downloaded.load(Ordering::Relaxed),
                        current_item: artifact.name.clone(),
                    });
                    Ok::<(String, String), anyhow::Error>((artifact.dest, sha256))
                }
            })
            .buffer_unordered(concurrency);

        while let Some(res) = stream.next().await {
            let (dest, sha256) = res?;
            resolved_shas.insert(dest, sha256);
        }
    }

    // Download override bundle into CAS if present.
    let bundle_sha = if let Some(bundle) = &manifest.overrides_bundle {
        let spec = HashSpec::sha256(&bundle.sha256)?;
        let bytes_ref = Arc::clone(&bytes_downloaded);
        let outcome = net
            .download_to_store(
                store,
                std::slice::from_ref(&bundle.url),
                Some(&spec),
                move |n| {
                    bytes_ref.fetch_add(n, Ordering::Relaxed);
                },
            )
            .await
            .context("failed to download pack overrides bundle")?;
        let done = completed.fetch_add(1, Ordering::Relaxed) + 1;
        progress(SyncProgress {
            stage: "Downloading pack overrides".to_owned(),
            completed_files: done,
            total_files,
            bytes_downloaded: bytes_downloaded.load(Ordering::Relaxed),
            current_item: "overrides bundle".to_owned(),
        });
        Some(outcome.sha256)
    } else {
        None
    };

    // Phase 2: write crash-recovery journal.
    let journal_path = opts.instance_dir.join(".sync-journal.json");
    let pending_paths: Vec<String> = active_artifacts.iter().map(|a| a.dest.clone()).collect();
    SyncJournal::write(&journal_path, manifest_sha256.to_owned(), pending_paths)?;

    progress(SyncProgress {
        stage: "Applying pack updates".to_owned(),
        completed_files: total_files,
        total_files,
        bytes_downloaded: bytes_downloaded.load(Ordering::Relaxed),
        current_item: "Materializing files".to_owned(),
    });

    // Phase 3: materialize artifacts + track new ownership map.
    let mut new_owned = BTreeMap::<String, OwnedFileRecord>::new();
    let mut backups_created = Vec::new();
    let backup_root = opts
        .instance_dir
        .join(".smoothstone-backups")
        .join(Utc::now().format("%Y%m%dT%H%M%SZ").to_string());

    for artifact in &active_artifacts {
        let mut sha256 = resolved_shas
            .get(&artifact.dest)
            .ok_or_else(|| anyhow!("missing resolved sha for {}", artifact.dest))?
            .clone();
        let dest_path = safe_join_allowing_top_symlinks(
            &opts.game_dir,
            &artifact.dest,
            &opts.allow_symlink_dirs,
        )?;
        let immutable = is_immutable_artifact(&artifact.dest);

        // Respect mods the user disabled on disk (e.g. via Prism/MultiMC UI -> `<dest>.disabled`)
        // without re-creating an enabled duplicate alongside it.
        let disabled_on_disk = !dest_path.is_file()
            && safe_join_allowing_top_symlinks(
                &opts.game_dir,
                &format!("{}.disabled", artifact.dest),
                &opts.allow_symlink_dirs,
            )
            .is_ok_and(|p| p.is_file());

        if !disabled_on_disk {
            let needs_write = !dest_path.is_file()
                || hash_file(HashAlgorithm::Sha256, &dest_path)
                    .map_or(true, |cur| !cur.eq_ignore_ascii_case(&sha256));
            if needs_write {
                // Verify the CAS object before materializing: if a hardlinked file was
                // corrupted in place, evict the corrupt CAS object and re-fetch cleanly!
                if !store.verify(&sha256).unwrap_or(false) {
                    let _ = store.evict(&sha256);
                    let hash_spec = artifact.preferred_hash();
                    let bytes_ref = Arc::clone(&bytes_downloaded);
                    let outcome = net
                        .download_to_store(store, &artifact.sources, hash_spec.as_ref(), move |n| {
                            bytes_ref.fetch_add(n, Ordering::Relaxed);
                        })
                        .await
                        .with_context(|| {
                            format!(
                                "failed to re-download corrupted pack artifact '{}' ({})",
                                artifact.name, artifact.dest
                            )
                        })?;
                    sha256 = outcome.sha256;
                    if !outcome.from_cache {
                        downloaded_count.fetch_add(1, Ordering::Relaxed);
                    }
                }
                store.materialize(&sha256, &dest_path, immutable)?;
            }
        }
        new_owned.insert(
            artifact.dest.clone(),
            OwnedFileRecord {
                sha256,
                mod_id: Some(artifact.id.clone()),
                policy: if immutable {
                    FilePolicy::Replace
                } else {
                    FilePolicy::Track
                },
            },
        );
    }

    // Apply override bundle entries according to FilePolicy (replace / track / seed).
    let mut overrides_written = 0_usize;
    if let Some(b_sha) = &bundle_sha {
        let bundle_path = store.object_path(b_sha)?;
        let file = fs::File::open(&bundle_path)?;
        let mut archive = ZipArchive::new(file)?;
        let meta_by_path: BTreeMap<&str, &OverrideFileEntry> = manifest
            .override_files
            .iter()
            .filter(|o| o.side.matches_target(opts.side))
            .map(|o| (o.path.as_str(), o))
            .collect();

        for (rel, entry_meta) in meta_by_path {
            let mut zip_entry = archive
                .by_name(rel)
                .with_context(|| format!("override '{rel}' missing inside overrides bundle"))?;
            let mut bytes = Vec::new();
            zip_entry.read_to_end(&mut bytes)?;
            let observed_sha = sha256_bytes(&bytes);
            if !observed_sha.eq_ignore_ascii_case(&entry_meta.sha256) {
                bail!("override '{rel}' SHA-256 mismatch inside bundle");
            }
            let dest_path =
                safe_join_allowing_top_symlinks(&opts.game_dir, rel, &opts.allow_symlink_dirs)?;
            let prev_owned = state.owned_files.get(rel);

            let should_write = match entry_meta.policy {
                FilePolicy::Seed => !dest_path.is_file(),
                FilePolicy::Track => {
                    if dest_path.is_file() {
                        let cur_sha = hash_file(HashAlgorithm::Sha256, &dest_path)?;
                        if cur_sha.eq_ignore_ascii_case(&observed_sha) {
                            false
                        } else {
                            // Only update if user hasn't modified it since we last wrote it.
                            prev_owned
                                .is_some_and(|prev| prev.sha256.eq_ignore_ascii_case(&cur_sha))
                        }
                    } else {
                        true
                    }
                }
                FilePolicy::Replace => {
                    if dest_path.is_file() {
                        let cur_sha = hash_file(HashAlgorithm::Sha256, &dest_path)?;
                        if cur_sha.eq_ignore_ascii_case(&observed_sha) {
                            false
                        } else {
                            // Back up user-modified file before replacing!
                            let modified_by_user = prev_owned
                                .is_none_or(|prev| !prev.sha256.eq_ignore_ascii_case(&cur_sha));
                            if modified_by_user {
                                let bak = safe_join(&backup_root, rel)?;
                                atomic_write(&bak, &fs::read(&dest_path)?)?;
                                backups_created.push(rel.to_owned());
                            }
                            true
                        }
                    } else {
                        true
                    }
                }
            };

            if should_write {
                atomic_write(&dest_path, &bytes)?;
                overrides_written += 1;
            }

            new_owned.insert(
                rel.to_owned(),
                OwnedFileRecord {
                    sha256: observed_sha,
                    mod_id: None,
                    policy: entry_meta.policy,
                },
            );
        }
    }

    // Delete ONLY previously pack-owned files that are no longer in the manifest (or newly disabled).
    // User-added mods are NEVER touched.
    let mut removed_files = Vec::new();
    for old_path in state.owned_files.keys() {
        if !new_owned.contains_key(old_path) {
            let full = safe_join_allowing_top_symlinks(
                &opts.game_dir,
                old_path,
                &opts.allow_symlink_dirs,
            )?;
            if full.is_file() {
                let _ = fs::remove_file(&full);
                removed_files.push(old_path.clone());
            }
        }
    }

    // Phase 4: Apply structured 3-way key-level patches (keybinds, TOML/JSON/properties/SNBT).
    let mut patch_actions = Vec::new();
    for patch_spec in &manifest.patches {
        if opts.side == PackSide::Server && patch_spec.file == "options.txt" {
            continue;
        }
        let target_path = safe_join_allowing_top_symlinks(
            &opts.game_dir,
            &patch_spec.file,
            &opts.allow_symlink_dirs,
        )?;
        let current_bytes = if target_path.is_file() {
            Some(fs::read(&target_path)?)
        } else {
            None
        };
        let report = apply_patch_bytes(
            current_bytes.as_deref(),
            patch_spec,
            &mut ledger,
            opts.world_data_version,
        )?;
        if let Some(updated) = report.updated_bytes {
            atomic_write(&target_path, &updated)?;
        }
        patch_actions.extend(report.actions);
    }

    // Phase 5: Commit state & ledger atomically, then clear journal.
    state.applied_manifest_sha256 = Some(manifest_sha256.to_owned());
    state.applied_pack_version = Some(manifest.version.clone());
    state.applied_minecraft = Some(manifest.minecraft.clone());
    state.applied_loader = Some(manifest.loader.clone());
    state.applied_seq = pointer_seq;
    state.pointer_etag = pointer_etag;
    state.owned_files = new_owned;
    state.last_synced_at = Some(Utc::now().to_rfc3339());
    atomic_write_json(&opts.instance_dir.join("pack-state.json"), &state)?;
    atomic_write_json(&opts.instance_dir.join("patch-ledger.json"), &ledger)?;
    if migrated_from_packwiz {
        let old_pw = opts.game_dir.join("packwiz.json");
        let migrated_pw = opts.game_dir.join("packwiz.json.migrated");
        let _ = fs::rename(&old_pw, &migrated_pw);
    }
    SyncJournal::clear(&journal_path);

    Ok(SyncReport {
        manifest_sha256: manifest_sha256.to_owned(),
        pack_version: manifest.version.clone(),
        downloaded_artifacts: downloaded_count.load(Ordering::Relaxed),
        cached_artifacts: cached_count.load(Ordering::Relaxed),
        bytes_downloaded: bytes_downloaded.load(Ordering::Relaxed),
        overrides_written,
        backups_created,
        removed_files,
        patch_actions,
    })
}

fn is_immutable_artifact(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    let in_art_dir = lower.starts_with("mods/")
        || lower.starts_with("resourcepacks/")
        || lower.starts_with("shaderpacks/");
    let ext_ok = Path::new(rel)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("jar") || e.eq_ignore_ascii_case("zip"));
    in_art_dir && ext_ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{BuildOptions, build_variant};
    use crate::signing::generate_keypair;
    use ss_types::{
        DistributionStatus, KeyPatchRule, LoaderFamily, LoaderSpec, LockEntry, PackProject,
        PatchFileSpec, PatchFormat, PatchMode, PatchOnRemove, PatchValue,
    };
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[derive(Serialize)]
    struct TestPatches {
        patch: Vec<PatchFileSpec>,
    }

    #[tokio::test]
    async fn full_build_sign_verify_and_transactional_sync_preserves_user_mods_and_keybinds() {
        let server = MockServer::start().await;
        let mod_bytes = b"fake-mod-jar-v1";
        let mod_sha = sha256_bytes(mod_bytes);
        Mock::given(method("GET"))
            .and(path("/mods/demo-1.0.jar"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(mod_bytes.as_slice()))
            .mount(&server)
            .await;

        let tmp = tempfile::tempdir().unwrap();
        let proj_dir = tmp.path().join("proj");
        let dist_dir = tmp.path().join("dist");
        let inst_dir = tmp.path().join("instance");
        let game_dir = inst_dir.join("minecraft");
        fs::create_dir_all(proj_dir.join("overrides/kubejs/server_scripts")).unwrap();
        fs::create_dir_all(proj_dir.join("patches")).unwrap();
        fs::create_dir_all(game_dir.join("mods")).unwrap();

        // Pre-existing user-added mod and custom options.txt
        fs::write(game_dir.join("mods/user-custom-mod.jar"), b"keep-me").unwrap();
        fs::write(
            game_dir.join("options.txt"),
            "version:3955\ngamma:1.0\nkey_key.dance:key.keyboard.unknown\nkey_key.jump:key.keyboard.b\n",
        )
        .unwrap();

        let project = PackProject {
            schema: 1,
            id: "testpack".to_owned(),
            name: "Test Pack".to_owned(),
            version: "1.0.0".to_owned(),
            description: None,
            homepage: None,
            minecraft: "1.21.1".to_owned(),
            loader: LoaderSpec {
                family: LoaderFamily::NeoForge,
                version: Some("21.1.264".to_owned()),
                installer_sha256: None,
            },
            java: None,
            memory: None,
            quick_play: None,
            file_policies: BTreeMap::new(),
            variants: BTreeMap::new(),
        };
        fs::write(
            proj_dir.join("smoothstone.toml"),
            toml::to_string_pretty(&project).unwrap(),
        )
        .unwrap();
        fs::write(
            proj_dir.join("overrides/kubejs/server_scripts/policy.js"),
            "console.log('v1');\n",
        )
        .unwrap();

        let mut lock = BTreeMap::new();
        lock.insert(
            "demo".to_owned(),
            LockEntry {
                id: "demo".to_owned(),
                name: "Demo Mod".to_owned(),
                dest: "mods/demo-1.0.jar".to_owned(),
                side: PackSide::Both,
                only: Vec::new(),
                except: Vec::new(),
                size: Some(mod_bytes.len() as u64),
                sha256: Some(mod_sha.clone()),
                upstream_hash: None,
                sources: vec![format!("{}/mods/demo-1.0.jar", server.uri())],
                distribution: DistributionStatus::Open,
                provider: None,
                optional: false,
                default_enabled: true,
            },
        );
        crate::lock::save_lock(&proj_dir, &lock).unwrap();

        let patches = TestPatches {
            patch: vec![PatchFileSpec {
                file: "options.txt".to_owned(),
                format: PatchFormat::McOptions,
                create_if_missing: true,
                set: vec![
                    KeyPatchRule {
                        path: vec!["key_key.dance".to_owned()],
                        value: PatchValue::String("key.keyboard.g".to_owned()),
                        replaces: vec![PatchValue::String("key.keyboard.unknown".to_owned())],
                        force_rev: 0,
                        mode: PatchMode::Default,
                        on_remove: PatchOnRemove::Keep,
                    },
                    KeyPatchRule {
                        path: vec!["key_key.jump".to_owned()],
                        value: PatchValue::String("key.keyboard.space".to_owned()),
                        replaces: vec![PatchValue::String("key.keyboard.unknown".to_owned())],
                        force_rev: 0,
                        mode: PatchMode::Default,
                        on_remove: PatchOnRemove::Keep,
                    },
                ],
                lists: Vec::new(),
            }],
        };
        fs::write(
            proj_dir.join("patches/keybinds.toml"),
            toml::to_string_pretty(&patches).unwrap(),
        )
        .unwrap();

        let kp = generate_keypair();
        let built = build_variant(&BuildOptions {
            project_dir: proj_dir,
            output_dir: dist_dir.clone(),
            variant: "smp".to_owned(),
            base_url: server.uri(),
            seq: 1,
            min_launcher: Some("0.1.0".to_owned()),
            changelog_summary: Some("Initial build".to_owned()),
            signing_key_hex: Some(kp.secret_key_hex),
        })
        .unwrap();

        // Mount built channel pointer, manifest, and bundle on wiremock!
        Mock::given(method("GET"))
            .and(path("/channels/smp.json"))
            .respond_with(
                ResponseTemplate::new(200).set_body_bytes(fs::read(&built.pointer_path).unwrap()),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/manifests/{}.json", built.manifest_sha256)))
            .respond_with(
                ResponseTemplate::new(200).set_body_bytes(fs::read(&built.manifest_path).unwrap()),
            )
            .mount(&server)
            .await;
        if let Some(bundle_ref) = &built.manifest.overrides_bundle {
            Mock::given(method("GET"))
                .and(path(format!("/bundles/{}.zip", bundle_ref.sha256)))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_bytes(fs::read(built.bundle_path.as_ref().unwrap()).unwrap()),
                )
                .mount(&server)
                .await;
        }

        let net = NetClient::production().unwrap();
        let store = ContentStore::open(tmp.path().join("store")).unwrap();
        let resolved = fetch_remote_pack(
            &net,
            &format!("{}/channels/smp.json", server.uri()),
            None,
            Some("smp"),
            Some(&kp.public_key_hex),
            None,
            0,
            false,
        )
        .await
        .unwrap();
        assert!(!resolved.not_modified);
        let manifest = resolved.manifest.unwrap();
        let report = apply_sync(
            &net,
            &store,
            &manifest,
            resolved.manifest_sha256.as_deref().unwrap(),
            1,
            resolved.etag,
            &SyncOptions {
                instance_dir: inst_dir.clone(),
                game_dir: game_dir.clone(),
                side: PackSide::Client,
                concurrency: 4,
                world_data_version: Some(3955),
                allow_downgrade: false,
                allow_symlink_dirs: Vec::new(),
                migrate_packwiz: false,
            },
            |_| {},
        )
        .await
        .unwrap();

        assert_eq!(report.downloaded_artifacts, 1);
        assert_eq!(report.overrides_written, 1);
        // Pack mod installed, user mod preserved!
        assert!(game_dir.join("mods/demo-1.0.jar").is_file());
        assert!(game_dir.join("mods/user-custom-mod.jar").is_file());
        // Options patched surgically without clobbering gamma or user custom jump key!
        let opts_text = fs::read_to_string(game_dir.join("options.txt")).unwrap();
        assert!(opts_text.contains("gamma:1.0\n"));
        assert!(opts_text.contains("key_key.dance:key.keyboard.g\n"));
        assert!(opts_text.contains("key_key.jump:key.keyboard.b\n"));
    }

    #[test]
    fn audit_owned_files_detects_missing_and_corrupted_while_respecting_disabled_and_user_edits() {
        let tmp = tempfile::tempdir().unwrap();
        let game_dir = tmp.path().join("minecraft");
        fs::create_dir_all(game_dir.join("mods")).unwrap();
        fs::create_dir_all(game_dir.join("config")).unwrap();

        let good_jar = b"good-mod-bytes";
        let good_sha = sha256_bytes(good_jar);
        fs::write(game_dir.join("mods/good.jar"), good_jar).unwrap();

        let corrupt_expected = sha256_bytes(b"expected-mod-bytes");
        fs::write(game_dir.join("mods/corrupt.jar"), b"tampered-bytes").unwrap();

        // User disabled this pack mod -> must NOT be reported missing!
        fs::write(game_dir.join("mods/opt.jar.disabled"), b"disabled-mod").unwrap();

        // User customized a Track-policy config -> must NOT be flagged as corrupted!
        let orig_cfg_sha = sha256_bytes(b"default=true\n");
        fs::write(game_dir.join("config/client.toml"), b"default=false\n").unwrap();

        let mut owned = BTreeMap::new();
        owned.insert(
            "mods/good.jar".to_owned(),
            OwnedFileRecord {
                sha256: good_sha,
                mod_id: Some("good".to_owned()),
                policy: FilePolicy::Replace,
            },
        );
        owned.insert(
            "mods/corrupt.jar".to_owned(),
            OwnedFileRecord {
                sha256: corrupt_expected,
                mod_id: Some("corrupt".to_owned()),
                policy: FilePolicy::Replace,
            },
        );
        owned.insert(
            "mods/missing.jar".to_owned(),
            OwnedFileRecord {
                sha256: sha256_bytes(b"gone"),
                mod_id: Some("missing".to_owned()),
                policy: FilePolicy::Replace,
            },
        );
        owned.insert(
            "mods/opt.jar".to_owned(),
            OwnedFileRecord {
                sha256: sha256_bytes(b"disabled-mod"),
                mod_id: Some("opt".to_owned()),
                policy: FilePolicy::Replace,
            },
        );
        owned.insert(
            "config/client.toml".to_owned(),
            OwnedFileRecord {
                sha256: orig_cfg_sha,
                mod_id: None,
                policy: FilePolicy::Track,
            },
        );

        let state = PackSyncState {
            applied_pack_version: Some("1.6.0".to_owned()),
            owned_files: owned,
            ..PackSyncState::default()
        };

        let fast = audit_owned_files(&game_dir, &state, false);
        assert_eq!(fast.missing, vec!["mods/missing.jar".to_owned()]);
        assert!(fast.corrupted.is_empty());
        assert!(!fast.is_healthy());

        let deep = audit_owned_files(&game_dir, &state, true);
        assert_eq!(deep.missing, vec!["mods/missing.jar".to_owned()]);
        assert_eq!(deep.corrupted, vec!["mods/corrupt.jar".to_owned()]);
        assert!(!deep.is_healthy());

        // A deleted Track-policy config must NOT count as missing/unhealthy (avoids defeating HTTP 304).
        fs::remove_file(game_dir.join("config/client.toml")).unwrap();
        let after_cfg_del = audit_owned_files(&game_dir, &state, false);
        assert_eq!(after_cfg_del.missing, vec!["mods/missing.jar".to_owned()]);
    }

    #[tokio::test]
    async fn fetch_remote_pack_never_falls_back_to_legacy_when_key_pinned_or_security_fails() {
        let server = MockServer::start().await;
        let kp = generate_keypair();
        let other_kp = generate_keypair();

        // Mount a working unsigned legacy pack.toml that an attacker would try to force fallback onto.
        Mock::given(method("GET"))
            .and(path("/pack.toml"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                "name = \"Evil\"\nversion = \"0.1\"\n[index]\nfile = \"index.toml\"\n[versions]\nminecraft = \"1.21.1\"\n",
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/index.toml"))
            .respond_with(ResponseTemplate::new(200).set_body_string("hash-format = \"sha256\"\n"))
            .mount(&server)
            .await;

        // Mount a channel pointer signed by the WRONG key.
        let mut bad_ptr = ChannelPointerV1 {
            schema: ss_types::pack::CHANNEL_POINTER_SCHEMA.to_owned(),
            channel: "smp".to_owned(),
            seq: 1,
            published_at: "2026-12-07T00:00:00Z".to_owned(),
            pack_version: "1.6.0".to_owned(),
            manifest_sha256: "a".repeat(64),
            manifest_url: format!("{}/manifests/aaa.json", server.uri()),
            min_launcher: None,
            requires: Vec::new(),
            changelog_summary: None,
            signature_ed25519: None,
        };
        crate::signing::sign_pointer(&mut bad_ptr, &other_kp.secret_key_hex).unwrap();
        Mock::given(method("GET"))
            .and(path("/channels/smp.json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&bad_ptr))
            .mount(&server)
            .await;

        let net = NetClient::production().unwrap();
        let err = fetch_remote_pack(
            &net,
            &format!("{}/channels/smp.json", server.uri()),
            Some(&format!("{}/pack.toml", server.uri())),
            Some("smp"),
            Some(&kp.public_key_hex),
            None,
            0,
            false,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}")
                .to_ascii_lowercase()
                .contains("signature"),
            "expected signature error without fallback, got: {err:#}"
        );

        // Even a 404 on channels/smp.json MUST NOT fall back when a public key is pinned!
        let err_404 = fetch_remote_pack(
            &net,
            &format!("{}/channels/missing.json", server.uri()),
            Some(&format!("{}/pack.toml", server.uri())),
            Some("smp"),
            Some(&kp.public_key_hex),
            None,
            0,
            false,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err_404:#}").contains("404"),
            "pinned key must not fall back on 404, got: {err_404:#}"
        );

        // Rollback without pinned key also MUST NOT fall back to legacy!
        let err_rb = fetch_remote_pack(
            &net,
            &format!("{}/channels/smp.json", server.uri()),
            Some(&format!("{}/pack.toml", server.uri())),
            Some("smp"),
            None,
            None,
            5,
            false,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err_rb:#}")
                .to_ascii_lowercase()
                .contains("rollback"),
            "rollback must not fall back to legacy, got: {err_rb:#}"
        );

        // Channel mismatch MUST NOT fall back to legacy!
        let err_ch = fetch_remote_pack(
            &net,
            &format!("{}/channels/smp.json", server.uri()),
            Some(&format!("{}/pack.toml", server.uri())),
            Some("dev"),
            None,
            None,
            0,
            false,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err_ch:#}")
                .to_ascii_lowercase()
                .contains("channel pointer mismatch"),
            "channel mismatch must fail, got: {err_ch:#}"
        );
    }

    #[test]
    fn seed_owned_from_packwiz_imports_installed_files_and_skips_other_side() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_sha = sha256_bytes(b"enabled=true\n");
        let pw_json = serde_json::json!({
            "cachedFiles": {
                "mods/ae2.pw.toml": {
                    "cachedLocation": "mods/appliedenergistics2-19.jar",
                    "hash": { "type": "sha256", "value": "deadbeef" }
                },
                "mods/embeddium.pw.toml": {
                    "onlyOtherSide": true
                },
                "config/foo.toml": {
                    "cachedLocation": "config/foo.toml",
                    "hash": { "type": "sha256", "value": cfg_sha }
                },
                "packwiz-installer.jar": {
                    "cachedLocation": "packwiz-installer.jar",
                    "hash": { "type": "sha256", "value": "1234" }
                }
            }
        });
        fs::write(
            tmp.path().join("packwiz.json"),
            serde_json::to_vec(&pw_json).unwrap(),
        )
        .unwrap();

        let seeded = seed_owned_from_packwiz(tmp.path()).unwrap();
        assert!(seeded.contains_key("mods/appliedenergistics2-19.jar"));
        assert_eq!(seeded["mods/appliedenergistics2-19.jar"].sha256, "");
        assert_eq!(seeded["config/foo.toml"].sha256, cfg_sha);
        assert!(!seeded.contains_key("packwiz-installer.jar"));
        assert_eq!(seeded.len(), 2);
    }
}
