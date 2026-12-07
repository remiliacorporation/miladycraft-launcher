# Miladycraft Launcher

A lightweight native launcher (`miladycraft-launcher`), headless CLI (`miladycraft-cli`), and pack sync tool (`smoothstone-pack`) for Miladycraft, written in Rust across Windows, macOS, and Linux.

## Install

### Windows (`x86_64`)

Download `miladycraft-launcher-windows-x86_64.zip` from the [latest release](https://github.com/remiliacorporation/miladycraft-launcher/releases/latest), extract it, and run `miladycraft-launcher.exe`.

### macOS (Apple Silicon & Intel) and Linux (`x86_64` & `arm64`)

```sh
curl -fsSL https://raw.githubusercontent.com/remiliacorporation/miladycraft-launcher/master/scripts/install.sh | sh
```

- On macOS, installs `Miladycraft Launcher.app` into `/Applications` (or `~/Applications`) with SHA-256 verification and ad-hoc signing, choosing native `arm64` even under Rosetta.
- On Linux, installs binaries into `~/.local/bin` and creates a desktop entry with application icons.

### Prism Launcher, MultiMC, or ATLauncher

Download [`miladycraft.zip`](https://github.com/remiliacorporation/miladycraft-launcher/releases/latest/download/miladycraft.zip) (~21 KB) and import it into your launcher. It contains no bundled mods — on launch, `smoothstone-bootstrap.jar` downloads and SHA-256-verifies `smoothstone-pack` from Releases and syncs mods, configs, keybinds, and Minecraft/NeoForge updates directly from `https://update.miladycraft.net/channels/smp.json`.

## Features

- **Automatic pack & runtime setup:** Syncs the Miladycraft pack, manages isolated Eclipse Temurin Java runtimes, installs Vanilla and NeoForge (plus Fabric, Quilt, and Forge), and merges config/keybind updates without overwriting player edits.
- **Official Minecraft Launcher handoff (default):** Prepares the pack, Java runtime, and loader into `.minecraft`, updates the `Miladycraft` profile (including optional direct server join via `--quickPlayMultiplayer`), and opens the Official Minecraft Launcher (downloading Mojang's standalone launcher automatically if missing). Direct built-in Microsoft OAuth2 PKCE is also supported when an approved Entra Client ID is provided via `Options → Advanced`, `MILADYCRAFT_MSA_CLIENT_ID`, or `launcher.json`.
- **RemiNET account linking:** Supports signing in to RemiNET in the browser from the launcher before joining the server, writing a short-lived one-shot handoff consumed by `reminet-connect` on join.
- **CPU-rendered UI (`iced` + `tiny-skia`):** Opens in a compact Play view (`480 × 300`, resizable) with an optional Power Mode (`960 × 600`) for multi-instance management, mod toggles, Java runtimes, and live logs.
- **Standard & portable data paths:**
  - Windows: `%LOCALAPPDATA%\remiliacorporation\miladycraft-launcher\data`
  - macOS: `~/Library/Application Support/com.remiliacorporation.miladycraft-launcher`
  - Linux: `$XDG_DATA_HOME/miladycraft-launcher` (`~/.local/share/miladycraft-launcher`)
  - Portable: place an empty `portable.txt` next to the binary / `.app`, or pass `--portable` / `--data-dir <path>`.

## CLI

```sh
miladycraft-cli doctor
miladycraft-cli sync miladycraft-smp
miladycraft-cli repair miladycraft-smp
miladycraft-cli launch-official miladycraft-smp
```

```sh
# Sync a dedicated server or client directory from a Smoothstone Pack channel
smoothstone-pack sync \
  --pointer-url https://update.miladycraft.net/channels/smp.json \
  --dir /path/to/server \
  --side server
```

## Workspace layout

```text
flagship.toml                 # Default Miladycraft SMP/DEV channel configuration
bins/
  miladycraft-launcher/       # GUI (miladycraft-launcher) + CLI (miladycraft-cli)
  smoothstone-pack/           # Pack build, signing, export, and sync CLI
tools/
  smoothstone-bootstrap/      # Java 17 pre-launch bootstrapper for third-party launchers
crates/
  ss-types, ss-store, ss-net, ss-patch, ss-pack, ss-vault,
  ss-auth, ss-java, ss-meta, ss-loaders, ss-launch, ss-core
scripts/                      # install.sh, build-release.sh, package-macos-app.sh
```

## Building from source

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
cargo build --release
```

## License

Licensed under the GNU Affero General Public License, version 3 only (`AGPL-3.0-only`); see [LICENSE](LICENSE).
Distributions include [LICENSE](LICENSE), [LICENSE-SSL](LICENSE-SSL), and [LICENSE-VPL](LICENSE-VPL).
