# Miladycraft Launcher & Smoothstone Pack Contract

`remiliacorporation/miladycraft-launcher` is a standalone, self-contained Rust
workspace implementing:

1. **`miladycraft-launcher`** (plus companion console binary **`miladycraft-cli`**) —
   a native cross-platform Minecraft launcher built on a headless Rust core with
   a pure-CPU `iced 0.14` GUI (`tiny-skia` + `softbuffer`, no GPU acceleration
   or `wgpu` dependency). Defaults to a compact, resizable `480 × 300` frameless
   Play window for Miladycraft, with Options-gated access to internal channels
   (`DEV`) and an optional Power Mode (`960 × 600` multi-instance library,
   mod/loader/Java/JVM management, live filtered console, and crash
   diagnostics).
2. **`smoothstone-pack`** — pack authoring, signing, export, and sync CLI
   providing compact authoring manifests, deterministic single-manifest
   publishing with Ed25519 signing, native variant overlays, format-preserving
   3-way key-level config/keybind patching, transactional content-addressed
   syncing, Packwiz / Modrinth `.mrpack` interoperability, and dedicated-server
   sync parity.

## Engineering Invariants

- **Public-ready standalone boundary:** Never import internal lab crates,
  private host inventories, or secrets. Keep `CLAUDE.md` equal to `@AGENTS.md`.
- **Headless core first:** All launcher, auth, pack, Java, and Minecraft logic
  lives in pure-Rust library crates under `crates/`. GUI binaries (`bins/`)
  communicate only through typed surfaces in `ss-core`.
- **Strict `unsafe` discipline:** `#![forbid(unsafe_code)]` on every crate
  except `ss-vault` (which isolates platform DPAPI interop behind safe APIs with
  explicit `// SAFETY:` comments).
- **Zero C GUI/TLS traps on Linux:** Use `rustls` (`ring`), pure-Rust
  windowing/XDG portal (`winit` dlopen + `rfd` `xdg-portal`), and zero links to
  OpenSSL, GTK, Qt, WebKitGTK, FreeType, Fontconfig, or `libdbus`.
- **Data-driven Minecraft & loader engine:** Never hardcode Minecraft version
  branches. All runtime rules, Java majors (`javaVersion.majorVersion`, e.g.
  Java 21 for 1.21.1 and Java 25 for 26.1.2+), arguments, libraries, and
  NeoForge/Forge `install_profile.json` processors are interpreted from
  authoritative upstream JSON manifests.
- **Self-healing Java & sacred user customizations:** Managed Eclipse Temurin
  installations and custom Java overrides are health-checked via `java -version`
  before launch and automatically repaired if missing or corrupted. Config and
  keybind patches use key-level 3-way merge (`ss-patch`) and never silently
  clobber user edits.
- **LF text & POSIX `sh`:** Build and verification scripts use POSIX/Bash `.sh`
  scripts only.
