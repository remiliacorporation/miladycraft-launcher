# Miladycraft Launcher

A lightweight native launcher (`miladycraft-launcher`), headless CLI (`miladycraft-cli`), and pack sync tool (`smoothstone-pack`) for Miladycraft, written in Rust across Windows, macOS, and Linux.

## Install

### Windows (`x86_64`)

Download [`miladycraft-launcher-windows-x86_64.zip`](https://github.com/remiliacorporation/miladycraft-launcher/releases/latest/download/miladycraft-launcher-windows-x86_64.zip), right-click → **Extract All**, and open **`miladycraft-launcher.exe`**. (Power-user CLI tools `miladycraft-cli.exe` and `smoothstone-pack.exe` are shipped separately in `miladycraft-cli-windows-x86_64.zip`.)

Because Windows releases are not yet signed with a paid Authenticode certificate, Windows SmartScreen may prompt on first run — click **More info → Run anyway**. If Windows Defender blocks a freshly published release with a cloud ML heuristic (such as `Trojan:Script/Wacatac` / error `0x800700E1`), verify the ZIP's SHA-256 against `SHA256SUMS.txt` on the release page, open **Windows Security → Virus & threat protection → Protection history**, and select **Actions → Allow on device** (or use `miladycraft.zip` with Prism Launcher / MultiMC / ATLauncher).

### macOS (Apple Silicon & Intel)

Download [`Miladycraft-Launcher-macOS.dmg`](https://github.com/remiliacorporation/miladycraft-launcher/releases/latest/download/Miladycraft-Launcher-macOS.dmg), open it, and drag **Miladycraft Launcher** into **Applications** (works natively on both Apple Silicon and Intel Macs running macOS 12+).

Because releases are not signed with a paid Apple Developer ID, macOS Gatekeeper will block the first launch: click **Done**, then open **System Settings → Privacy & Security → Open Anyway** (or right-click → **Open** on macOS 14 and earlier). No Terminal is required.

### Linux (`x86_64` & `arm64`)

Download the distro-universal AppImage ([`Miladycraft-Launcher-Linux-x86_64.AppImage`](https://github.com/remiliacorporation/miladycraft-launcher/releases/latest/download/Miladycraft-Launcher-Linux-x86_64.AppImage) for standard PCs & Steam Deck, or [`Miladycraft-Launcher-Linux-arm64.AppImage`](https://github.com/remiliacorporation/miladycraft-launcher/releases/latest/download/Miladycraft-Launcher-Linux-arm64.AppImage) for ARM64), allow executing it as a program in your file manager (or `chmod +x`), and launch it directly — works across Ubuntu, Debian, Fedora, Arch, Mint, SteamOS, and other glibc 2.28+ distros with zero Qt/GTK/OpenSSL dependencies and automatic no-FUSE fallback (`uruntime`).

> **Note for legacy `AppImageLauncher 2.x` users:** Legacy AppImageLauncher 2.x intercepts AppImages via `binfmt_misc` and breaks modern static AppImage runtimes with `squashfuse` / `Can't open squashfs image: Bad address` / `Cannot mount AppImage`. Use the zero-FUSE installer below (or extract `miladycraft-launcher-linux-x86_64.tar.gz`), or upgrade/uninstall AppImageLauncher 2.x (v3.0+ fixes this upstream).

For a native desktop-menu install into `~/.local/bin` with zero FUSE / AppImage requirements (also works on macOS for a CLI install with no Gatekeeper prompt):

```sh
curl -fsSL https://raw.githubusercontent.com/remiliacorporation/miladycraft-launcher/master/scripts/install.sh | sh
```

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
scripts/                      # install.sh, build-release.sh, package-macos-{app,dmg}.sh, package-linux-appimage.sh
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
