/// Packs `CARGO_PKG_VERSION` (`major.minor.patch[+build]`) into a 64-bit Windows PE version.
pub fn pe_version() -> u64 {
    let parse_part = |name: &str| -> u64 {
        std::env::var(name)
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .map_or(0, u64::from)
    };
    let build = std::env::var("CARGO_PKG_VERSION")
        .ok()
        .and_then(|v| {
            let meta = v.split_once('+')?.1;
            meta.split('.').next()?.parse::<u16>().ok().map(u64::from)
        })
        .unwrap_or(0);
    (parse_part("CARGO_PKG_VERSION_MAJOR") << 48)
        | (parse_part("CARGO_PKG_VERSION_MINOR") << 32)
        | (parse_part("CARGO_PKG_VERSION_PATCH") << 16)
        | build
}

/// Compiles the Windows application icon and version resource for QuietShift binaries.
pub fn compile_resource(description: &str) {
    println!("cargo:rerun-if-changed=../../assets/app.ico");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");
    let ver = pe_version();
    winresource::WindowsResource::new()
        .set_icon("../../assets/app.ico")
        .set("FileDescription", description)
        .set("ProductName", "QuietShift")
        .set_version_info(winresource::VersionInfo::FILEVERSION, ver)
        .set_version_info(winresource::VersionInfo::PRODUCTVERSION, ver)
        .compile()
        .unwrap();
}

#[allow(dead_code)]
fn main() {
    compile_resource("QuietShift");
}
