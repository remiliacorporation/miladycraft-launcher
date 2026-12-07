use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Os {
    Windows,
    Linux,
    MacOs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Arch {
    X64,
    Arm64,
    X86,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TargetPlatform {
    pub os: Os,
    pub arch: Arch,
}

impl TargetPlatform {
    pub const fn current() -> Self {
        let os = if cfg!(target_os = "windows") {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::MacOs
        } else {
            Os::Linux
        };
        let arch = if cfg!(target_arch = "aarch64") {
            Arch::Arm64
        } else if cfg!(target_arch = "x86") {
            Arch::X86
        } else {
            Arch::X64
        };
        Self { os, arch }
    }

    pub const fn mojang_os_name(self) -> &'static str {
        match self.os {
            Os::Windows => "windows",
            Os::Linux => "linux",
            Os::MacOs => "osx",
        }
    }

    pub const fn mojang_arch(self) -> &'static str {
        match self.arch {
            Arch::X64 => "x64",
            Arch::Arm64 => "arm64",
            Arch::X86 => "x86",
        }
    }

    pub const fn adoptium_os(self) -> &'static str {
        match self.os {
            Os::Windows => "windows",
            Os::Linux => "linux",
            Os::MacOs => "mac",
        }
    }

    pub const fn adoptium_arch(self) -> &'static str {
        match self.arch {
            Arch::X64 => "x64",
            Arch::Arm64 => "aarch64",
            Arch::X86 => "x32",
        }
    }

    pub const fn classpath_separator(self) -> &'static str {
        match self.os {
            Os::Windows => ";",
            Os::Linux | Os::MacOs => ":",
        }
    }

    pub const fn java_executable_name(self) -> &'static str {
        match self.os {
            Os::Windows => "java.exe",
            Os::Linux | Os::MacOs => "java",
        }
    }

    pub const fn label(self) -> &'static str {
        match (self.os, self.arch) {
            (Os::Windows, Arch::X64) => "windows-x64",
            (Os::Windows, Arch::Arm64) => "windows-arm64",
            (Os::Windows, Arch::X86) => "windows-x86",
            (Os::Linux, Arch::X64) => "linux-x64",
            (Os::Linux, Arch::Arm64) => "linux-arm64",
            (Os::Linux, Arch::X86) => "linux-x86",
            (Os::MacOs, Arch::X64) => "macos-x64",
            (Os::MacOs, Arch::Arm64) => "macos-arm64",
            (Os::MacOs, Arch::X86) => "macos-x86",
        }
    }
}
