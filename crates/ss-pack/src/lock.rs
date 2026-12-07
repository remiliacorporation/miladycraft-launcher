use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ss_net::{NetClient, curseforge_cdn_urls};
use ss_store::{ContentStore, atomic_write};
use ss_types::{
    DistributionStatus, HashAlgorithm, HashSpec, LockEntry, ModIntent, ModsFile, PackProject,
    PackSide, ProviderMeta,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModProviderKind {
    Modrinth,
    CurseForge,
    GitHub,
    Url,
}

#[derive(Debug, Clone)]
pub struct AddModRequest {
    pub id: Option<String>,
    pub provider: ModProviderKind,
    pub target: String,
    pub version_pin: Option<String>,
    pub side: PackSide,
    pub only: Vec<String>,
    pub except: Vec<String>,
    pub dest_dir: Option<String>,
    pub optional: bool,
}

pub fn load_project(root: &Path) -> Result<PackProject> {
    let path = root.join("smoothstone.toml");
    let text =
        fs::read_to_string(&path).with_context(|| format!("failed to read {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("failed to parse {}", path.display()))
}

pub fn load_mods(root: &Path) -> Result<ModsFile> {
    let path = root.join("mods.toml");
    if !path.is_file() {
        return Ok(ModsFile::default());
    }
    let text =
        fs::read_to_string(&path).with_context(|| format!("failed to read {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("failed to parse {}", path.display()))
}

pub fn save_mods(root: &Path, mods: &ModsFile) -> Result<()> {
    let path = root.join("mods.toml");
    let text = toml::to_string_pretty(mods)?;
    atomic_write(&path, text.as_bytes())
}

/// Reads `smoothstone.lock` (one sorted canonical JSON object per line).
pub fn load_lock(root: &Path) -> Result<BTreeMap<String, LockEntry>> {
    let path = root.join("smoothstone.lock");
    if !path.is_file() {
        return Ok(BTreeMap::new());
    }
    let text =
        fs::read_to_string(&path).with_context(|| format!("failed to read {}", path.display()))?;
    let mut entries = BTreeMap::new();
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let entry: LockEntry = serde_json::from_str(trimmed)
            .with_context(|| format!("invalid lock line {} in {}", idx + 1, path.display()))?;
        entries.insert(entry.id.clone(), entry);
    }
    Ok(entries)
}

/// Writes `smoothstone.lock` sorted by mod ID, one JSON line per entry so updates produce 1-line diffs.
pub fn save_lock(root: &Path, entries: &BTreeMap<String, LockEntry>) -> Result<()> {
    let path = root.join("smoothstone.lock");
    let mut out = String::new();
    for entry in entries.values() {
        out.push_str(&serde_json::to_string(entry)?);
        out.push('\n');
    }
    atomic_write(&path, out.as_bytes())
}

pub async fn add_mod_to_project(
    root: &Path,
    net: &NetClient,
    req: &AddModRequest,
) -> Result<(String, ModIntent, LockEntry)> {
    let project = load_project(root)?;
    let mut mods = load_mods(root)?;
    let mut lock = load_lock(root)?;

    let (slug, intent, entry) = match req.provider {
        ModProviderKind::Modrinth => resolve_modrinth_add(net, &project, req).await?,
        ModProviderKind::CurseForge => resolve_curseforge_add(net, &project, req).await?,
        ModProviderKind::GitHub => resolve_github_add(net, req).await?,
        ModProviderKind::Url => resolve_url_add(req),
    };

    let id = req.id.clone().unwrap_or(slug);
    let mut entry = entry;
    entry.id.clone_from(&id);
    mods.mods.insert(id.clone(), intent.clone());
    lock.insert(id.clone(), entry.clone());

    save_mods(root, &mods)?;
    save_lock(root, &lock)?;
    Ok((id, intent, entry))
}

/// Resolves and optionally downloads+hashes every entry in `mods.toml` to compute
/// authoritative SHA-256 digests in `smoothstone.lock`.
pub async fn lock_project(
    root: &Path,
    net: &NetClient,
    store: Option<&ContentStore>,
    compute_sha256: bool,
) -> Result<BTreeMap<String, LockEntry>> {
    let project = load_project(root)?;
    let mods = load_mods(root)?;
    let existing = load_lock(root)?;
    let mut locked = BTreeMap::new();

    for (id, intent) in &mods.mods {
        let mut entry = if let Some(prev) = existing.get(id)
            && intent.pin
            && (!compute_sha256 || prev.sha256.is_some())
        {
            prev.clone()
        } else {
            resolve_intent(net, &project, id, intent, existing.get(id)).await?
        };

        if compute_sha256
            && entry.sha256.is_none()
            && let Some(store) = store
        {
            let outcome = net
                .download_to_store(store, &entry.sources, entry.upstream_hash.as_ref(), |_| {})
                .await
                .with_context(|| format!("failed to verify artifact '{id}'"))?;
            entry.sha256 = Some(outcome.sha256);
            entry.size = Some(outcome.size);
        }
        locked.insert(id.clone(), entry);
    }

    save_lock(root, &locked)?;
    Ok(locked)
}

async fn resolve_intent(
    net: &NetClient,
    project: &PackProject,
    id: &str,
    intent: &ModIntent,
    existing: Option<&LockEntry>,
) -> Result<LockEntry> {
    let dest_dir = intent.dest_dir.as_deref().unwrap_or("mods");
    if let (Some(cf_proj), Some(cf_file)) = (intent.cf, intent.cf_file) {
        let filename = intent
            .filename
            .clone()
            .or_else(|| {
                existing.and_then(|e| {
                    Path::new(&e.dest)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                })
            })
            .ok_or_else(|| anyhow!("mod '{id}' pins cf_file {cf_file} without filename"))?;
        let mut sources = curseforge_cdn_urls(cf_file, &filename);
        if let Some(url) = &intent.url
            && !sources.contains(url)
        {
            sources.insert(0, url.clone());
        }
        return Ok(LockEntry {
            id: id.to_owned(),
            name: intent.name.clone().unwrap_or_else(|| id.to_owned()),
            dest: format!("{dest_dir}/{filename}"),
            side: intent.side,
            only: intent.only.clone(),
            except: intent.except.clone(),
            size: existing.and_then(|e| e.size),
            sha256: existing.and_then(|e| e.sha256.clone()),
            upstream_hash: intent
                .hash
                .clone()
                .or_else(|| existing.and_then(|e| e.upstream_hash.clone())),
            sources,
            distribution: DistributionStatus::Open,
            provider: Some(ProviderMeta {
                curseforge_project: Some(cf_proj),
                curseforge_file: Some(cf_file),
                ..ProviderMeta::default()
            }),
            optional: intent.optional,
            default_enabled: intent.default_enabled,
        });
    }

    if let Some(mr_id) = &intent.mr {
        let req = AddModRequest {
            id: Some(id.to_owned()),
            provider: ModProviderKind::Modrinth,
            target: mr_id.clone(),
            version_pin: intent.mr_version.clone(),
            side: intent.side,
            only: intent.only.clone(),
            except: intent.except.clone(),
            dest_dir: intent.dest_dir.clone(),
            optional: intent.optional,
        };
        let (_, _, mut entry) = resolve_modrinth_add(net, project, &req).await?;
        entry.id = id.to_owned();
        if let Some(name) = &intent.name {
            entry.name.clone_from(name);
        }
        entry.default_enabled = intent.default_enabled;
        return Ok(entry);
    }

    if let Some(gh_repo) = &intent.gh {
        let req = AddModRequest {
            id: Some(id.to_owned()),
            provider: ModProviderKind::GitHub,
            target: gh_repo.clone(),
            version_pin: intent.tag.clone(),
            side: intent.side,
            only: intent.only.clone(),
            except: intent.except.clone(),
            dest_dir: intent.dest_dir.clone(),
            optional: intent.optional,
        };
        let (_, _, mut entry) = resolve_github_add(net, &req).await?;
        entry.id = id.to_owned();
        entry.default_enabled = intent.default_enabled;
        return Ok(entry);
    }

    if let Some(url) = &intent.url {
        let filename = intent
            .filename
            .clone()
            .unwrap_or_else(|| filename_from_url(url));
        return Ok(LockEntry {
            id: id.to_owned(),
            name: intent.name.clone().unwrap_or_else(|| id.to_owned()),
            dest: format!("{dest_dir}/{filename}"),
            side: intent.side,
            only: intent.only.clone(),
            except: intent.except.clone(),
            size: existing.and_then(|e| e.size),
            sha256: existing.and_then(|e| e.sha256.clone()),
            upstream_hash: intent
                .hash
                .clone()
                .or_else(|| existing.and_then(|e| e.upstream_hash.clone())),
            sources: vec![url.clone()],
            distribution: DistributionStatus::Direct,
            provider: None,
            optional: intent.optional,
            default_enabled: intent.default_enabled,
        });
    }

    bail!("mod '{id}' has no supported source (cf, mr, gh, or url)")
}

async fn resolve_modrinth_add(
    net: &NetClient,
    project: &PackProject,
    req: &AddModRequest,
) -> Result<(String, ModIntent, LockEntry)> {
    let base = net.endpoints.modrinth_api.trim_end_matches('/');
    let proj_url = format!("{base}/v2/project/{}", req.target);
    let proj_json: Value = net.get_json(&proj_url).await?;
    let mr_id = proj_json["id"]
        .as_str()
        .ok_or_else(|| anyhow!("Modrinth project missing id"))?
        .to_owned();
    let slug = proj_json["slug"].as_str().unwrap_or(&mr_id).to_owned();
    let title = proj_json["title"].as_str().unwrap_or(&slug).to_owned();

    let version_json: Value = if let Some(ver_id) = &req.version_pin {
        net.get_json(&format!("{base}/v2/version/{ver_id}")).await?
    } else {
        let loader_filter = serde_json::to_string(&[project.loader.family.as_str()])?;
        let game_filter = serde_json::to_string(&[&project.minecraft])?;
        let versions_url = format!(
            "{base}/v2/project/{mr_id}/version?loaders={}&game_versions={}",
            urlencoding_query(&loader_filter),
            urlencoding_query(&game_filter)
        );
        let versions: Vec<Value> = net.get_json(&versions_url).await?;
        versions.into_iter().next().ok_or_else(|| {
            anyhow!(
                "no Modrinth version for '{}' matching {} {}",
                req.target,
                project.loader.family.as_str(),
                project.minecraft
            )
        })?
    };

    let version_id = version_json["id"]
        .as_str()
        .ok_or_else(|| anyhow!("Modrinth version missing id"))?
        .to_owned();
    let files = version_json["files"]
        .as_array()
        .ok_or_else(|| anyhow!("Modrinth version missing files"))?;
    let file = files
        .iter()
        .find(|f| f["primary"].as_bool() == Some(true))
        .or_else(|| files.first())
        .ok_or_else(|| anyhow!("Modrinth version has no files"))?;
    let filename = file["filename"]
        .as_str()
        .ok_or_else(|| anyhow!("Modrinth file missing filename"))?
        .to_owned();
    let url = file["url"]
        .as_str()
        .ok_or_else(|| anyhow!("Modrinth file missing url"))?
        .to_owned();
    let size = file["size"].as_u64();
    let upstream_hash = file["hashes"]["sha512"]
        .as_str()
        .and_then(|h| HashSpec::new(HashAlgorithm::Sha512, h).ok())
        .or_else(|| {
            file["hashes"]["sha1"]
                .as_str()
                .and_then(|h| HashSpec::sha1(h).ok())
        });
    let dest_dir = req.dest_dir.as_deref().unwrap_or("mods");

    let intent = ModIntent {
        name: Some(title.clone()),
        mr: Some(mr_id.clone()),
        mr_version: req.version_pin.clone(),
        filename: Some(filename.clone()),
        dest_dir: req.dest_dir.clone(),
        side: req.side,
        only: req.only.clone(),
        except: req.except.clone(),
        optional: req.optional,
        default_enabled: true,
        ..ModIntent::default()
    };
    let entry = LockEntry {
        id: slug.clone(),
        name: title,
        dest: format!("{dest_dir}/{filename}"),
        side: req.side,
        only: req.only.clone(),
        except: req.except.clone(),
        size,
        sha256: None,
        upstream_hash,
        sources: vec![url],
        distribution: DistributionStatus::Open,
        provider: Some(ProviderMeta {
            modrinth_project: Some(mr_id),
            modrinth_version: Some(version_id),
            ..ProviderMeta::default()
        }),
        optional: req.optional,
        default_enabled: true,
    };
    Ok((slug, intent, entry))
}

async fn resolve_curseforge_add(
    net: &NetClient,
    project: &PackProject,
    req: &AddModRequest,
) -> Result<(String, ModIntent, LockEntry)> {
    let project_id: u64 = req
        .target
        .parse()
        .context("CurseForge target must be a numeric project ID")?;
    let api_key = std::env::var("CURSEFORGE_API_KEY").context(
        "CURSEFORGE_API_KEY env var is required to query CurseForge API when adding a mod",
    )?;
    let base = net.endpoints.curseforge_api.trim_end_matches('/');

    let proj_resp = net
        .send_with_retry(|c| {
            c.get(format!("{base}/v1/mods/{project_id}"))
                .header("x-api-key", &api_key)
        })
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let data = &proj_resp["data"];
    let slug = data["slug"].as_str().unwrap_or(&req.target).to_owned();
    let title = data["name"].as_str().unwrap_or(&slug).to_owned();

    let file_obj: Value = if let Some(pin) = &req.version_pin {
        let fid: u64 = pin.parse().context("CurseForge file ID must be numeric")?;
        let r = net
            .send_with_retry(|c| {
                c.get(format!("{base}/v1/mods/{project_id}/files/{fid}"))
                    .header("x-api-key", &api_key)
            })
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        r["data"].clone()
    } else {
        let r = net
            .send_with_retry(|c| {
                c.get(format!("{base}/v1/mods/{project_id}/files"))
                    .header("x-api-key", &api_key)
                    .query(&[
                        ("gameVersion", project.minecraft.as_str()),
                        ("pageSize", "50"),
                    ])
            })
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        let loader_name = project.loader.family.as_str();
        r["data"]
            .as_array()
            .and_then(|arr| {
                arr.iter().find(|f| {
                    f["gameVersions"].as_array().is_some_and(|gvs| {
                        gvs.iter().any(|v| {
                            v.as_str()
                                .is_some_and(|s| s.eq_ignore_ascii_case(loader_name))
                        })
                    })
                })
            })
            .cloned()
            .ok_or_else(|| {
                anyhow!(
                    "no CurseForge file for project {project_id} matching {} {loader_name}",
                    project.minecraft
                )
            })?
    };

    let file_id = file_obj["id"]
        .as_u64()
        .ok_or_else(|| anyhow!("CurseForge file missing id"))?;
    let filename = file_obj["fileName"]
        .as_str()
        .ok_or_else(|| anyhow!("CurseForge file missing fileName"))?
        .to_owned();
    let size = file_obj["fileLength"].as_u64();
    let sha1 = file_obj["hashes"].as_array().and_then(|hashes| {
        hashes.iter().find_map(|h| {
            if h["algo"].as_u64() == Some(1) {
                h["value"].as_str().and_then(|v| HashSpec::sha1(v).ok())
            } else {
                None
            }
        })
    });
    let mut sources = Vec::new();
    let distribution = if let Some(dl) = file_obj["downloadUrl"].as_str().filter(|s| !s.is_empty())
    {
        sources.push(dl.to_owned());
        DistributionStatus::Open
    } else {
        DistributionStatus::Restricted
    };
    for cdn in curseforge_cdn_urls(file_id, &filename) {
        if !sources.contains(&cdn) {
            sources.push(cdn);
        }
    }

    let dest_dir = req.dest_dir.as_deref().unwrap_or("mods");
    let intent = ModIntent {
        name: Some(title.clone()),
        cf: Some(project_id),
        cf_file: Some(file_id),
        filename: Some(filename.clone()),
        dest_dir: req.dest_dir.clone(),
        side: req.side,
        only: req.only.clone(),
        except: req.except.clone(),
        optional: req.optional,
        default_enabled: true,
        hash: sha1.clone(),
        ..ModIntent::default()
    };
    let entry = LockEntry {
        id: slug.clone(),
        name: title,
        dest: format!("{dest_dir}/{filename}"),
        side: req.side,
        only: req.only.clone(),
        except: req.except.clone(),
        size,
        sha256: None,
        upstream_hash: sha1,
        sources,
        distribution,
        provider: Some(ProviderMeta {
            curseforge_project: Some(project_id),
            curseforge_file: Some(file_id),
            ..ProviderMeta::default()
        }),
        optional: req.optional,
        default_enabled: true,
    };
    Ok((slug, intent, entry))
}

async fn resolve_github_add(
    net: &NetClient,
    req: &AddModRequest,
) -> Result<(String, ModIntent, LockEntry)> {
    let base = net.endpoints.github_api.trim_end_matches('/');
    let release_url = match &req.version_pin {
        Some(tag) => format!("{base}/repos/{}/releases/tags/{tag}", req.target),
        None => format!("{base}/repos/{}/releases/latest", req.target),
    };
    let release: Value = net.get_json(&release_url).await?;
    let tag = release["tag_name"].as_str().unwrap_or("latest").to_owned();
    let assets = release["assets"]
        .as_array()
        .ok_or_else(|| anyhow!("GitHub release missing assets"))?;
    let asset = assets
        .iter()
        .find(|a| {
            a["name"].as_str().is_some_and(|n| {
                Path::new(n)
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("jar"))
                    && !n.to_ascii_lowercase().ends_with("-sources.jar")
            })
        })
        .or_else(|| assets.first())
        .ok_or_else(|| anyhow!("GitHub release has no downloadable assets"))?;
    let filename = asset["name"]
        .as_str()
        .ok_or_else(|| anyhow!("GitHub asset missing name"))?
        .to_owned();
    let url = asset["browser_download_url"]
        .as_str()
        .ok_or_else(|| anyhow!("GitHub asset missing download url"))?
        .to_owned();
    let size = asset["size"].as_u64();
    let slug = req
        .target
        .split('/')
        .next_back()
        .unwrap_or(&req.target)
        .to_ascii_lowercase();
    let dest_dir = req.dest_dir.as_deref().unwrap_or("mods");

    let intent = ModIntent {
        name: Some(slug.clone()),
        gh: Some(req.target.clone()),
        tag: Some(tag.clone()),
        asset: Some(filename.clone()),
        url: Some(url.clone()),
        filename: Some(filename.clone()),
        dest_dir: req.dest_dir.clone(),
        side: req.side,
        only: req.only.clone(),
        except: req.except.clone(),
        optional: req.optional,
        default_enabled: true,
        ..ModIntent::default()
    };
    let entry = LockEntry {
        id: slug.clone(),
        name: slug.clone(),
        dest: format!("{dest_dir}/{filename}"),
        side: req.side,
        only: req.only.clone(),
        except: req.except.clone(),
        size,
        sha256: None,
        upstream_hash: None,
        sources: vec![url],
        distribution: DistributionStatus::Direct,
        provider: Some(ProviderMeta {
            github_repo: Some(req.target.clone()),
            github_tag: Some(tag),
            ..ProviderMeta::default()
        }),
        optional: req.optional,
        default_enabled: true,
    };
    Ok((slug, intent, entry))
}

fn resolve_url_add(req: &AddModRequest) -> (String, ModIntent, LockEntry) {
    let filename = filename_from_url(&req.target);
    let slug = filename
        .trim_end_matches(".jar")
        .trim_end_matches(".zip")
        .to_ascii_lowercase()
        .replace(|c: char| !c.is_ascii_alphanumeric() && c != '-', "-");
    let dest_dir = req.dest_dir.as_deref().unwrap_or("mods");
    let intent = ModIntent {
        name: Some(slug.clone()),
        url: Some(req.target.clone()),
        filename: Some(filename.clone()),
        dest_dir: req.dest_dir.clone(),
        side: req.side,
        only: req.only.clone(),
        except: req.except.clone(),
        optional: req.optional,
        default_enabled: true,
        ..ModIntent::default()
    };
    let entry = LockEntry {
        id: slug.clone(),
        name: slug.clone(),
        dest: format!("{dest_dir}/{filename}"),
        side: req.side,
        only: req.only.clone(),
        except: req.except.clone(),
        size: None,
        sha256: None,
        upstream_hash: None,
        sources: vec![req.target.clone()],
        distribution: DistributionStatus::Direct,
        provider: None,
        optional: req.optional,
        default_enabled: true,
    };
    (slug, intent, entry)
}

fn filename_from_url(raw: &str) -> String {
    url::Url::parse(raw)
        .ok()
        .and_then(|u| {
            u.path_segments()
                .and_then(|mut s| s.next_back().map(ToOwned::to_owned))
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "artifact.jar".to_owned())
}

fn urlencoding_query(raw: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(raw.len() * 2);
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}
