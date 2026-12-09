use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=../../assets/miladycraft-icon.ico");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR not set"));
    let version = format!(
        "{}.{}.{}.0",
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH"),
    );

    if std::env::var_os("CARGO_FEATURE_GUI").is_some() {
        let gui_manifest = build_manifest(
            "RemiliaCorporation.MiladycraftLauncher",
            "Miladycraft Launcher",
            &version,
            true,
        );
        let gui_manifest_path = out_dir.join("miladycraft-launcher.manifest");
        fs::write(&gui_manifest_path, gui_manifest).expect("failed to write GUI manifest");

        let mut gui_res = winresource::WindowsResource::new();
        gui_res.set_icon("../../assets/miladycraft-icon.ico");
        gui_res.set("ProductName", "Miladycraft Launcher");
        gui_res.set("FileDescription", "Miladycraft Launcher");
        gui_res.set("CompanyName", "Remilia Corporation");
        gui_res.set("OriginalFilename", "miladycraft-launcher.exe");
        gui_res.set("InternalName", "miladycraft-launcher");
        gui_res.set_manifest_file(
            gui_manifest_path
                .to_str()
                .expect("non-UTF-8 GUI manifest path"),
        );
        gui_res
            .compile_for("miladycraft-launcher")
            .expect("failed to compile Windows resources for miladycraft-launcher");
    }

    let cli_manifest = build_manifest(
        "RemiliaCorporation.MiladycraftCli",
        "Miladycraft Launcher CLI",
        &version,
        false,
    );
    let cli_manifest_path = out_dir.join("miladycraft-cli.manifest");
    fs::write(&cli_manifest_path, cli_manifest).expect("failed to write CLI manifest");

    let mut cli_res = winresource::WindowsResource::new();
    cli_res.set_icon("../../assets/miladycraft-icon.ico");
    cli_res.set("ProductName", "Miladycraft Launcher");
    cli_res.set("FileDescription", "Miladycraft Launcher CLI");
    cli_res.set("CompanyName", "Remilia Corporation");
    cli_res.set("OriginalFilename", "miladycraft-cli.exe");
    cli_res.set("InternalName", "miladycraft-cli");
    cli_res.set_manifest_file(
        cli_manifest_path
            .to_str()
            .expect("non-UTF-8 CLI manifest path"),
    );
    cli_res
        .compile_for("miladycraft-cli")
        .expect("failed to compile Windows resources for miladycraft-cli");
}

fn build_manifest(
    assembly_name: &str,
    description: &str,
    version: &str,
    dpi_aware: bool,
) -> String {
    let dpi_block = if dpi_aware {
        r#"
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>"#
    } else {
        ""
    };

    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity
      version="{version}"
      processorArchitecture="*"
      name="{assembly_name}"
      type="win32"
  />
  <description>{description}</description>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>{dpi_block}
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
</assembly>
"#
    )
}
