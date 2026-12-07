# Homebrew Cask template for remiliacorporation/homebrew-tap
# Install without Gatekeeper quarantine prompts on both Apple Silicon and Intel Macs:
#   brew install --cask --no-quarantine remiliacorporation/tap/miladycraft-launcher
cask "miladycraft-launcher" do
  arch arm: "arm64", intel: "x86_64"

  version "0.1.0"
  sha256 arm:   "REPLACE_WITH_MACOS_ARM64_TAR_GZ_SHA256",
         intel: "REPLACE_WITH_MACOS_X86_64_TAR_GZ_SHA256"

  url "https://github.com/remiliacorporation/miladycraft-launcher/releases/download/v#{version}/miladycraft-launcher-macos-#{arch}.tar.gz"
  name "Miladycraft Launcher"
  desc "Standalone Rust Minecraft launcher and Smoothstone Pack client for Miladycraft"
  homepage "https://miladycraft.net"

  app "Miladycraft Launcher.app"
  binary "#{appdir}/Miladycraft Launcher.app/Contents/MacOS/miladycraft-cli"
  binary "#{appdir}/Miladycraft Launcher.app/Contents/MacOS/smoothstone-pack"

  postflight do
    system_command "/usr/bin/xattr",
                   args: ["-dr", "com.apple.quarantine", "#{appdir}/Miladycraft Launcher.app"],
                   sudo: false
  end

  zap trash: [
    "~/Library/Application Support/com.remiliacorporation.miladycraft-launcher",
  ]
end
