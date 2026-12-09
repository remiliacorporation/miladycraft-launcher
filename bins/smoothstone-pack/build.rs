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

    let manifest = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity
      version="{version}"
      processorArchitecture="*"
      name="RemiliaCorporation.SmoothstonePack"
      type="win32"
  />
  <description>Smoothstone Pack CLI</description>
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
    <windowsSettings>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
</assembly>
"#
    );

    let manifest_path = out_dir.join("smoothstone-pack.manifest");
    fs::write(&manifest_path, manifest).expect("failed to write smoothstone-pack manifest");

    let mut res = winresource::WindowsResource::new();
    res.set_icon("../../assets/miladycraft-icon.ico");
    res.set("ProductName", "Smoothstone Pack");
    res.set("FileDescription", "Smoothstone Pack CLI");
    res.set("CompanyName", "Remilia Corporation");
    res.set("OriginalFilename", "smoothstone-pack.exe");
    res.set("InternalName", "smoothstone-pack");
    res.set_manifest_file(
        manifest_path
            .to_str()
            .expect("non-UTF-8 smoothstone-pack manifest path"),
    );
    res.compile_for("smoothstone-pack")
        .expect("failed to compile Windows resources for smoothstone-pack");
}
