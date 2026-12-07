fn main() {
    println!("cargo:rerun-if-changed=../../assets/miladycraft-icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/miladycraft-icon.ico");
        res.set("ProductName", "Miladycraft Launcher");
        res.set("FileDescription", "Miladycraft Launcher");
        res.set("CompanyName", "Remilia Corporation");
        res.set("OriginalFilename", "miladycraft-launcher.exe");
        res.compile()
            .expect("failed to compile Windows icon and version resources");
    }
}
