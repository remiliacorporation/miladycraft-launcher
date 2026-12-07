use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use ss_net::NetClient;
use ss_pack::{
    AddModRequest, BuildOptions, ModProviderKind, StandalonePackZipOptions, SyncOptions,
    add_mod_to_project, apply_sync, audit_owned_files_allowing_symlinks, build_variant,
    export_mrpack, export_packwiz, export_standalone_pack_zip, fetch_remote_pack, generate_keypair,
    import_mrpack, import_packwiz, lock_project, public_key_from_secret, update_mmc_pack_versions,
    verify_pointer,
};
use ss_store::{ContentStore, atomic_write};
use ss_types::{
    ChannelPointerV1, JavaRequirement, LoaderFamily, LoaderSpec, MemoryRecommendation, PackProject,
    PackSide,
};

#[derive(Debug, Parser)]
#[command(
    name = "smoothstone-pack",
    version,
    about = "Native Rust modpack authoring, signing, patching, and syncing engine (Packwiz replacement)"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum SideArg {
    Both,
    Client,
    Server,
}

impl From<SideArg> for PackSide {
    fn from(v: SideArg) -> Self {
        match v {
            SideArg::Both => Self::Both,
            SideArg::Client => Self::Client,
            SideArg::Server => Self::Server,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ProviderArg {
    Modrinth,
    Curseforge,
    Github,
    Url,
}

impl From<ProviderArg> for ModProviderKind {
    fn from(v: ProviderArg) -> Self {
        match v {
            ProviderArg::Modrinth => Self::Modrinth,
            ProviderArg::Curseforge => Self::CurseForge,
            ProviderArg::Github => Self::GitHub,
            ProviderArg::Url => Self::Url,
        }
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Initialize a new smoothstone-pack authoring directory.
    Init {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        id: String,
        #[arg(long)]
        name: String,
        #[arg(long, default_value = "0.1.0")]
        version: String,
        #[arg(long)]
        minecraft: String,
        #[arg(long, default_value = "neoforge")]
        loader: String,
        #[arg(long)]
        loader_version: Option<String>,
    },
    /// Add a mod from Modrinth, CurseForge, GitHub Releases, or a direct URL.
    Add {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long, value_enum)]
        provider: ProviderArg,
        #[arg(long)]
        target: String,
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        pin: Option<String>,
        #[arg(long, value_enum, default_value = "both")]
        side: SideArg,
        #[arg(long = "only")]
        only: Vec<String>,
        #[arg(long = "except")]
        except: Vec<String>,
        #[arg(long)]
        dest_dir: Option<String>,
        #[arg(long)]
        optional: bool,
    },
    /// Resolve mods.toml and write canonical sorted smoothstone.lock (optionally downloading to compute SHA-256).
    Lock {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        hash_artifacts: bool,
        #[arg(long)]
        store_dir: Option<PathBuf>,
    },
    /// Deterministically build a variant into manifests/<sha256>.json, bundles/<sha256>.zip, and channels/<variant>.json.
    Build {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long, default_value = "dist")]
        output: PathBuf,
        #[arg(long, default_value = "smp")]
        variant: String,
        #[arg(long)]
        base_url: String,
        #[arg(long, default_value_t = 1)]
        seq: u64,
        #[arg(long)]
        min_launcher: Option<String>,
        #[arg(long)]
        changelog: Option<String>,
        /// Optional Ed25519 64-hex secret key (or SMOOTHSTONE_PACK_SIGNING_KEY env).
        #[arg(long)]
        signing_key: Option<String>,
    },
    /// Generate a fresh Ed25519 signing keypair for channel pointers.
    Keygen,
    /// Verify a signed channel pointer JSON against an Ed25519 public key.
    Verify {
        #[arg(long)]
        pointer: PathBuf,
        #[arg(long)]
        public_key: String,
    },
    /// Import an existing Packwiz repository (including variants & keybind-baseline.properties).
    ImportPackwiz {
        #[arg(long)]
        packwiz_dir: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    /// Export a smoothstone-pack project back to legacy Packwiz format.
    ExportPackwiz {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long, default_value = "smp")]
        variant: String,
        #[arg(long)]
        output: PathBuf,
    },
    /// Import a Modrinth .mrpack archive into a smoothstone-pack project.
    ImportMrpack {
        #[arg(long)]
        mrpack: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    /// Export a built manifest JSON to Modrinth .mrpack format.
    ExportMrpack {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        overrides: Option<PathBuf>,
        #[arg(long)]
        output: PathBuf,
    },
    /// Export a universal standalone pack ZIP (e.g. miladycraft-<version>.zip) powered by smoothstone-pack.
    ExportPackZip {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long, default_value = "smp")]
        channel: String,
        #[arg(long)]
        pointer_url: String,
        #[arg(long)]
        legacy_packwiz_url: Option<String>,
        #[arg(long)]
        public_key: Option<String>,
        #[arg(long)]
        bootstrap_jar: PathBuf,
        #[arg(long)]
        icon: Option<PathBuf>,
        #[arg(long)]
        release_base_url: Option<String>,
        #[arg(long)]
        output: PathBuf,
    },
    /// Export an empty, version-independent MultiMC/Prism/ATLauncher bootstrap ZIP
    /// (e.g. miladycraft.zip) from flagship.toml — contains zero mods and
    /// auto-updates everything from the channel pointer via smoothstone-bootstrap.jar.
    ExportBootstrapZip {
        #[arg(long)]
        flagship: PathBuf,
        #[arg(long)]
        channel: Option<String>,
        #[arg(long)]
        bootstrap_jar: PathBuf,
        #[arg(long)]
        icon: Option<PathBuf>,
        #[arg(long)]
        release_base_url: Option<String>,
        #[arg(long)]
        output: PathBuf,
    },
    /// One-command publisher from a Packwiz checkout into channels/<variant>.json,
    /// manifests/<sha256>.json, bundles/<sha256>.zip, and optional community downloads/.
    PublishFromPackwiz {
        #[arg(long)]
        packwiz_dir: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(long, default_value = "smp")]
        variant: String,
        #[arg(long)]
        base_url: String,
        /// Monotonic channel sequence number (defaults to existing seq + 1, or 1).
        #[arg(long)]
        seq: Option<u64>,
        #[arg(long)]
        min_launcher: Option<String>,
        #[arg(long)]
        changelog: Option<String>,
        /// Optional Ed25519 64-hex secret key (or SMOOTHSTONE_PACK_SIGNING_KEY env).
        #[arg(long)]
        signing_key: Option<String>,
        /// Optional Ed25519 public key hex to embed in exported standalone zips (auto-derived from --signing-key if omitted).
        #[arg(long)]
        public_key: Option<String>,
        /// Optional fallback Packwiz URL embedded in exported standalone zips (defaults to <base_url>/pack.toml when present).
        #[arg(long)]
        legacy_packwiz_url: Option<String>,
        /// Emit community downloads/<pack>-<version>.zip, downloads/<pack>-latest.zip, and downloads/<pack>-<version>.mrpack.
        #[arg(long)]
        with_downloads: bool,
        /// Explicit override required only if generating downloads for a non-SMP variant (never overwrites *-latest.zip).
        #[arg(long, alias = "allow-dev-downloads")]
        allow_non_smp_downloads: bool,
        /// Path to smoothstone-bootstrap.jar (required when --with-downloads is set).
        #[arg(long)]
        bootstrap_jar: Option<PathBuf>,
        /// Optional PNG icon embedded into downloads/<pack>-<version>.zip.
        #[arg(long)]
        icon: Option<PathBuf>,
        /// Optional release base URL override embedded into smoothstone-bootstrap.jar pre-launch command.
        #[arg(long)]
        release_base_url: Option<String>,
    },
    /// Transactionally sync a client or dedicated server directory from a published channel pointer or legacy Packwiz URL.
    Sync {
        #[arg(long)]
        pointer_url: String,
        #[arg(long)]
        legacy_packwiz_url: Option<String>,
        #[arg(long)]
        channel: Option<String>,
        #[arg(long)]
        public_key: Option<String>,
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        store_dir: Option<PathBuf>,
        #[arg(long, value_enum, default_value = "server")]
        side: SideArg,
        #[arg(long, default_value_t = 12)]
        concurrency: usize,
        #[arg(long)]
        allow_downgrade: bool,
        /// Optional MultiMC/Prism mmc-pack.json path to update in lockstep with the synced manifest's Minecraft/loader version.
        #[arg(long)]
        update_mmc_pack: Option<PathBuf>,
        /// Do not exit with code 2 when --update-mmc-pack updates Minecraft or loader versions.
        #[arg(long)]
        allow_stale_loader_launch: bool,
        /// Verify SHA-256 of every managed file, evict any corrupted CAS objects, and re-sync cleanly.
        #[arg(long)]
        repair: bool,
        /// Permit specific top-level symlinked directories under --dir (e.g. --allow-symlink-dir config).
        #[arg(long = "allow-symlink-dir")]
        allow_symlink_dirs: Vec<String>,
        /// On first run when pack-state.json is absent, import legacy packwiz.json ownership so removed files are pruned.
        #[arg(long)]
        migrate_packwiz: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Init {
            dir,
            id,
            name,
            version,
            minecraft,
            loader,
            loader_version,
        } => {
            let family = LoaderFamily::parse(&loader)
                .with_context(|| format!("unknown loader '{loader}'"))?;
            let java_major = ss_pack::interop::default_java_major_for_mc(&minecraft);
            let project = PackProject {
                schema: 1,
                id,
                name,
                version,
                description: None,
                homepage: None,
                minecraft,
                loader: LoaderSpec {
                    family,
                    version: loader_version,
                    installer_sha256: None,
                },
                java: Some(JavaRequirement {
                    major: java_major,
                    min_version: None,
                }),
                memory: Some(MemoryRecommendation {
                    recommended_mb: 6144,
                    min_mb: 2048,
                }),
                quick_play: None,
                file_policies: BTreeMap::new(),
                variants: BTreeMap::new(),
            };
            fs::create_dir_all(dir.join("overrides"))?;
            fs::create_dir_all(dir.join("patches"))?;
            atomic_write(
                &dir.join("smoothstone.toml"),
                toml::to_string_pretty(&project)?.as_bytes(),
            )?;
            atomic_write(&dir.join("mods.toml"), b"[mods]\n")?;
            println!("Initialized smoothstone-pack project in {}", dir.display());
        }
        Command::Add {
            dir,
            provider,
            target,
            id,
            pin,
            side,
            only,
            except,
            dest_dir,
            optional,
        } => {
            let net = NetClient::production()?;
            let (mod_id, _, entry) = add_mod_to_project(
                &dir,
                &net,
                &AddModRequest {
                    id,
                    provider: provider.into(),
                    target,
                    version_pin: pin,
                    side: side.into(),
                    only,
                    except,
                    dest_dir,
                    optional,
                },
            )
            .await?;
            println!("Added '{}' -> {} ({})", mod_id, entry.dest, entry.name);
        }
        Command::Lock {
            dir,
            hash_artifacts,
            store_dir,
        } => {
            let net = NetClient::production()?;
            let store = if hash_artifacts {
                let sdir = store_dir.unwrap_or_else(|| dir.join(".smoothstone-cache"));
                Some(ContentStore::open(sdir)?)
            } else {
                None
            };
            let locked = lock_project(&dir, &net, store.as_ref(), hash_artifacts).await?;
            println!("Locked {} artifact(s) into smoothstone.lock", locked.len());
        }
        Command::Build {
            dir,
            output,
            variant,
            base_url,
            seq,
            min_launcher,
            changelog,
            signing_key,
        } => {
            let secret = signing_key.or_else(|| std::env::var("SMOOTHSTONE_PACK_SIGNING_KEY").ok());
            let built = build_variant(&BuildOptions {
                project_dir: dir,
                output_dir: output,
                variant,
                base_url,
                seq,
                min_launcher,
                changelog_summary: changelog,
                signing_key_hex: secret,
            })?;
            println!("{}", serde_json::to_string_pretty(&built.pointer)?);
        }
        Command::Keygen => {
            let kp = generate_keypair();
            println!("{}", serde_json::to_string_pretty(&kp)?);
        }
        Command::Verify {
            pointer,
            public_key,
        } => {
            let ptr: ChannelPointerV1 = serde_json::from_slice(&fs::read(&pointer)?)?;
            verify_pointer(&ptr, &public_key)?;
            println!(
                "OK: channel '{}' seq={} manifest={}",
                ptr.channel, ptr.seq, ptr.manifest_sha256
            );
        }
        Command::ImportPackwiz {
            packwiz_dir,
            output,
        } => {
            let report = import_packwiz(&packwiz_dir, &output)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Command::ExportPackwiz {
            dir,
            variant,
            output,
        } => {
            let count = export_packwiz(&dir, &variant, &output)?;
            println!(
                "Exported {count} Packwiz index entries to {}",
                output.display()
            );
        }
        Command::ImportMrpack { mrpack, output } => {
            let report = import_mrpack(&mrpack, &output)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Command::ExportMrpack {
            manifest,
            overrides,
            output,
        } => {
            let m: ss_types::ManifestV1 = serde_json::from_slice(&fs::read(&manifest)?)?;
            export_mrpack(&m, overrides.as_deref(), &output)?;
            println!("Exported .mrpack to {}", output.display());
        }
        Command::ExportPackZip {
            manifest,
            channel,
            pointer_url,
            legacy_packwiz_url,
            public_key,
            bootstrap_jar,
            icon,
            release_base_url,
            output,
        } => {
            let m: ss_types::ManifestV1 = serde_json::from_slice(&fs::read(&manifest)?)?;
            let jar_bytes = fs::read(&bootstrap_jar).with_context(|| {
                format!(
                    "failed to read smoothstone-bootstrap.jar at {}",
                    bootstrap_jar.display()
                )
            })?;
            let icon_bytes = match &icon {
                Some(p) => Some(
                    fs::read(p)
                        .with_context(|| format!("failed to read icon at {}", p.display()))?,
                ),
                None => None,
            };
            export_standalone_pack_zip(&StandalonePackZipOptions {
                manifest: &m,
                channel: &channel,
                pointer_url: &pointer_url,
                legacy_packwiz_url: legacy_packwiz_url.as_deref(),
                public_key_hex: public_key.as_deref(),
                bootstrap_jar_bytes: &jar_bytes,
                icon_png_bytes: icon_bytes.as_deref(),
                release_base_url: release_base_url.as_deref(),
                output_zip: &output,
            })?;
            println!("Exported standalone pack ZIP to {}", output.display());
        }
        Command::ExportBootstrapZip {
            flagship,
            channel,
            bootstrap_jar,
            icon,
            release_base_url,
            output,
        } => {
            let flagship_text = fs::read_to_string(&flagship).with_context(|| {
                format!("failed to read flagship profile {}", flagship.display())
            })?;
            let profile = ss_types::FlagshipProfile::parse_toml(&flagship_text)?;
            let ch_id = channel.as_deref().unwrap_or(&profile.default_channel);
            let ch = profile.channel(ch_id).with_context(|| {
                format!("channel '{ch_id}' not found in {}", flagship.display())
            })?;
            let jar_bytes = fs::read(&bootstrap_jar).with_context(|| {
                format!(
                    "failed to read smoothstone-bootstrap.jar at {}",
                    bootstrap_jar.display()
                )
            })?;
            let icon_bytes = match &icon {
                Some(p) => Some(
                    fs::read(p)
                        .with_context(|| format!("failed to read icon at {}", p.display()))?,
                ),
                None => None,
            };
            let pub_key = (!profile.channel_public_key_hex.trim().is_empty())
                .then(|| profile.channel_public_key_hex.trim().to_owned());
            let legacy_url = if pub_key.is_some() {
                None
            } else {
                ch.legacy_packwiz_url.as_deref()
            };
            let manifest = ss_types::ManifestV1 {
                schema: ss_types::pack::PACK_MANIFEST_SCHEMA.to_owned(),
                pack_id: sanitize_filename_part(&profile.brand_title.to_ascii_lowercase()),
                name: profile.brand_title.clone(),
                version: "auto".to_owned(),
                variant: ch.id.clone(),
                minecraft: ch.minecraft_version.clone(),
                loader: LoaderSpec {
                    family: ch.loader_family,
                    version: ch.loader_version.clone(),
                    installer_sha256: None,
                },
                java: Some(JavaRequirement {
                    major: ch.java_major,
                    min_version: None,
                }),
                memory: Some(MemoryRecommendation {
                    recommended_mb: ch.recommended_memory_mb,
                    min_mb: 2048_u32.min(ch.recommended_memory_mb),
                }),
                quick_play: ch.quick_play_server.clone(),
                requires: Vec::new(),
                artifacts: Vec::new(),
                overrides_bundle: None,
                override_files: Vec::new(),
                patches: Vec::new(),
            };
            export_standalone_pack_zip(&StandalonePackZipOptions {
                manifest: &manifest,
                channel: &ch.id,
                pointer_url: &ch.pointer_url,
                legacy_packwiz_url: legacy_url,
                public_key_hex: pub_key.as_deref(),
                bootstrap_jar_bytes: &jar_bytes,
                icon_png_bytes: icon_bytes.as_deref(),
                release_base_url: release_base_url.as_deref(),
                output_zip: &output,
            })?;
            println!("Exported bootstrap ZIP to {}", output.display());
        }
        Command::PublishFromPackwiz {
            packwiz_dir,
            output,
            variant,
            base_url,
            seq,
            min_launcher,
            changelog,
            signing_key,
            public_key,
            legacy_packwiz_url,
            with_downloads,
            allow_non_smp_downloads,
            bootstrap_jar,
            icon,
            release_base_url,
        } => {
            let is_smp = variant.eq_ignore_ascii_case("smp");
            if with_downloads && !is_smp && !allow_non_smp_downloads {
                bail!(
                    "refusing to generate community downloads for non-SMP variant '{variant}' (omit --with-downloads, or pass --allow-non-smp-downloads explicitly)"
                );
            }

            // Read & validate all inputs BEFORE mutating output so bad paths never leave a partial publish.
            let (jar_bytes, icon_bytes) = if with_downloads {
                let jar_path = bootstrap_jar.as_deref().ok_or_else(|| {
                    anyhow::anyhow!(
                        "--bootstrap-jar <path> is required when --with-downloads is enabled"
                    )
                })?;
                let jb = fs::read(jar_path).with_context(|| {
                    format!(
                        "failed to read smoothstone-bootstrap.jar at {}",
                        jar_path.display()
                    )
                })?;
                let ib = match &icon {
                    Some(p) => Some(
                        fs::read(p)
                            .with_context(|| format!("failed to read icon at {}", p.display()))?,
                    ),
                    None => None,
                };
                (Some(jb), ib)
            } else {
                (None, None)
            };

            let effective_seq = if let Some(explicit) = seq {
                explicit
            } else {
                let existing_ptr = output.join("channels").join(format!("{variant}.json"));
                if existing_ptr.is_file() {
                    let existing: ChannelPointerV1 =
                        serde_json::from_slice(&fs::read(&existing_ptr).with_context(|| {
                            format!("failed to read existing {}", existing_ptr.display())
                        })?)
                        .with_context(|| {
                            format!(
                                "existing channel pointer {} is invalid JSON; refusing to reset seq to 1 (repair it or pass --seq explicitly)",
                                existing_ptr.display()
                            )
                        })?;
                    existing.seq.saturating_add(1)
                } else {
                    1
                }
            };

            let secret = signing_key.or_else(|| std::env::var("SMOOTHSTONE_PACK_SIGNING_KEY").ok());
            let derived_pubkey = secret
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(public_key_from_secret)
                .transpose()?;
            let explicit_pubkey = public_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            if let (Some(exp), Some(der)) = (&explicit_pubkey, &derived_pubkey)
                && !exp.eq_ignore_ascii_case(der)
            {
                bail!("--public-key ({exp}) does not match the provided --signing-key ({der})");
            }
            let effective_pubkey = explicit_pubkey.or(derived_pubkey);

            // Warn if publishing directly into a Packwiz checkout whose .packwizignore omits our output dirs.
            if let (Ok(pw_canon), Ok(out_canon)) =
                (fs::canonicalize(&packwiz_dir), fs::canonicalize(&output))
                && pw_canon == out_canon
                && let Ok(ignore_txt) = fs::read_to_string(packwiz_dir.join(".packwizignore"))
            {
                let missing_ignores: Vec<&str> =
                    ["channels/", "manifests/", "bundles/", "downloads/"]
                        .into_iter()
                        .filter(|d| !ignore_txt.contains(d))
                        .collect();
                if !missing_ignores.is_empty() {
                    eprintln!(
                        "[smoothstone-pack] warning: publishing into packwiz_dir but .packwizignore does not list: {}",
                        missing_ignores.join(", ")
                    );
                }
            }

            let staging = tempfile::tempdir()?;
            let imported = import_packwiz(&packwiz_dir, staging.path())?;
            let built = build_variant(&BuildOptions {
                project_dir: staging.path().to_path_buf(),
                output_dir: output.clone(),
                variant: variant.clone(),
                base_url: base_url.clone(),
                seq: effective_seq,
                min_launcher,
                changelog_summary: changelog,
                signing_key_hex: secret,
            })?;

            let mut pack_zip_out: Option<PathBuf> = None;
            let mut latest_zip_out: Option<PathBuf> = None;
            let mut mrpack_out: Option<PathBuf> = None;

            if with_downloads {
                let jb = jar_bytes.as_deref().expect("validated above");
                let base_trimmed = base_url.trim_end_matches('/');
                let pointer_url = format!("{base_trimmed}/channels/{variant}.json");
                // Do not embed unsigned legacy Packwiz fallback when Ed25519 key pinning is active.
                let effective_legacy = if effective_pubkey.is_some() {
                    None
                } else {
                    legacy_packwiz_url.or_else(|| {
                        packwiz_dir
                            .join("pack.toml")
                            .is_file()
                            .then(|| format!("{base_trimmed}/pack.toml"))
                    })
                };
                let safe_ver = sanitize_filename_part(&built.manifest.version);
                let pack_id = sanitize_filename_part(&built.manifest.pack_id);
                let downloads_dir = output.join("downloads");
                fs::create_dir_all(&downloads_dir)?;

                let stem = if is_smp {
                    format!("{pack_id}-{safe_ver}")
                } else {
                    let safe_var = sanitize_filename_part(&variant);
                    format!("{pack_id}-{safe_var}-{safe_ver}")
                };
                let versioned_zip = downloads_dir.join(format!("{stem}.zip"));
                let mrpack_path = downloads_dir.join(format!("{stem}.mrpack"));

                export_standalone_pack_zip(&StandalonePackZipOptions {
                    manifest: &built.manifest,
                    channel: &variant,
                    pointer_url: &pointer_url,
                    legacy_packwiz_url: effective_legacy.as_deref(),
                    public_key_hex: effective_pubkey.as_deref(),
                    bootstrap_jar_bytes: jb,
                    icon_png_bytes: icon_bytes.as_deref(),
                    release_base_url: release_base_url.as_deref(),
                    output_zip: &versioned_zip,
                })?;
                if is_smp {
                    let latest_zip = downloads_dir.join(format!("{pack_id}-latest.zip"));
                    atomic_write(&latest_zip, &fs::read(&versioned_zip)?)?;
                    latest_zip_out = Some(latest_zip);
                }
                export_mrpack(
                    &built.manifest,
                    Some(&staging.path().join("overrides")),
                    &mrpack_path,
                )?;

                pack_zip_out = Some(versioned_zip);
                mrpack_out = Some(mrpack_path);
            }

            let receipt = serde_json::json!({
                "pack_name": imported.pack_name,
                "version": built.manifest.version,
                "minecraft": built.manifest.minecraft,
                "loader": built.manifest.loader,
                "mods": built.manifest.artifacts.len(),
                "overrides": built.manifest.override_files.len(),
                "patches": built.manifest.patches.len(),
                "pointer_path": built.pointer_path,
                "manifest_path": built.manifest_path,
                "bundle_path": built.bundle_path,
                "pointer": built.pointer,
                "pack_zip": pack_zip_out,
                "latest_zip": latest_zip_out,
                "mrpack": mrpack_out,
            });
            println!("{}", serde_json::to_string_pretty(&receipt)?);
        }
        Command::Sync {
            pointer_url,
            legacy_packwiz_url,
            channel,
            public_key,
            dir,
            store_dir,
            side,
            concurrency,
            allow_downgrade,
            update_mmc_pack,
            allow_stale_loader_launch,
            repair,
            allow_symlink_dirs,
            migrate_packwiz,
        } => {
            let net = NetClient::production()?;
            let store =
                ContentStore::open(store_dir.unwrap_or_else(|| dir.join(".smoothstone-store")))?;
            let state = ss_pack::sync::load_sync_state(&dir).unwrap_or_default();
            let audit =
                audit_owned_files_allowing_symlinks(&dir, &state, repair, &allow_symlink_dirs);
            let needs_heal = repair || !audit.is_healthy() || state.applied_pack_version.is_none();
            if !audit.missing.is_empty() || !audit.corrupted.is_empty() {
                eprintln!(
                    "[smoothstone-pack] detected {} missing, {} corrupted managed file(s); repairing cleanly",
                    audit.missing.len(),
                    audit.corrupted.len()
                );
            }
            let etag = if needs_heal || allow_downgrade {
                None
            } else {
                state.pointer_etag.as_deref()
            };
            let fetch_res = fetch_remote_pack(
                &net,
                &pointer_url,
                legacy_packwiz_url.as_deref(),
                channel.as_deref(),
                public_key.as_deref(),
                etag,
                state.applied_seq,
                allow_downgrade,
            )
            .await;

            let resolved = match fetch_res {
                Ok(res) => res,
                Err(err)
                    if matches!(side, SideArg::Client)
                        && !repair
                        && state.applied_pack_version.is_some()
                        && audit.is_healthy()
                        && !is_security_fetch_error(&err) =>
                {
                    eprintln!(
                        "[smoothstone-pack] Update check failed ({err:#}); launching intact local pack {} offline.",
                        state.applied_pack_version.as_deref().unwrap_or("installed")
                    );
                    if let (Some(mmc_path), Some(mc), Some(loader)) = (
                        &update_mmc_pack,
                        state.applied_minecraft.as_deref(),
                        state.applied_loader.as_ref(),
                    ) {
                        reconcile_mmc_pack_or_exit(
                            mmc_path,
                            mc,
                            loader,
                            allow_stale_loader_launch,
                        )?;
                    }
                    return Ok(());
                }
                Err(err) => return Err(err),
            };

            if resolved.not_modified {
                if let (Some(mmc_path), Some(mc), Some(loader)) = (
                    &update_mmc_pack,
                    state.applied_minecraft.as_deref(),
                    state.applied_loader.as_ref(),
                ) {
                    reconcile_mmc_pack_or_exit(mmc_path, mc, loader, allow_stale_loader_launch)?;
                }
                println!("Pack is already up to date (HTTP 304).");
                return Ok(());
            }

            // On --repair, evict verified-corrupt CAS objects AFTER manifest fetch succeeds
            // (never delete game files early; apply_sync overwrites mismatches atomically).
            if repair {
                for rel in audit.corrupted.iter().chain(audit.missing.iter()) {
                    if let Some(rec) = state.owned_files.get(rel)
                        && !rec.sha256.is_empty()
                        && store.has(&rec.sha256)
                        && !store.verify(&rec.sha256).unwrap_or(false)
                    {
                        let _ = store.evict(&rec.sha256);
                    }
                }
            }

            let manifest = resolved
                .manifest
                .context("remote pack resolution produced no manifest")?;
            let sha = resolved.manifest_sha256.unwrap_or_default();
            let seq = resolved
                .pointer
                .as_ref()
                .map_or(state.applied_seq, |p| p.seq);
            let report = apply_sync(
                &net,
                &store,
                &manifest,
                &sha,
                seq,
                resolved.etag,
                &SyncOptions {
                    instance_dir: dir.clone(),
                    game_dir: dir,
                    side: side.into(),
                    concurrency,
                    world_data_version: Some(ss_pack::default_data_version_for_mc(
                        &manifest.minecraft,
                    )),
                    allow_downgrade,
                    allow_symlink_dirs,
                    migrate_packwiz,
                },
                |p| {
                    eprintln!(
                        "[{}/{}] {}: {}",
                        p.completed_files, p.total_files, p.stage, p.current_item
                    );
                },
            )
            .await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            if let Some(mmc_path) = &update_mmc_pack {
                reconcile_mmc_pack_or_exit(
                    mmc_path,
                    &manifest.minecraft,
                    &manifest.loader,
                    allow_stale_loader_launch,
                )?;
            }
        }
    }
    Ok(())
}

fn reconcile_mmc_pack_or_exit(
    mmc_path: &std::path::Path,
    minecraft: &str,
    loader: &LoaderSpec,
    allow_stale_loader_launch: bool,
) -> Result<()> {
    if update_mmc_pack_versions(mmc_path, minecraft, loader)? {
        eprintln!(
            "[smoothstone-pack] Updated {} -> Minecraft {} / {} {}.",
            mmc_path.display(),
            minecraft,
            loader.family.as_str(),
            loader.version.as_deref().unwrap_or("-")
        );
        if !allow_stale_loader_launch {
            eprintln!(
                "[smoothstone-pack] Minecraft/loader version changed; please press Launch again so your launcher loads the updated version."
            );
            std::process::exit(2);
        }
    }
    Ok(())
}

fn is_security_fetch_error(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}").to_ascii_lowercase();
    msg.contains("signature")
        || msg.contains("unsigned")
        || msg.contains("rollback")
        || msg.contains("channel pointer mismatch")
        || msg.contains("sha-256 mismatch")
}

fn sanitize_filename_part(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(|c| c == '.' || c == '-');
    if trimmed.is_empty() {
        "pack".to_owned()
    } else {
        trimmed.to_owned()
    }
}
