//! A build for players: `OPENREGIONS_SERVER=https://host` (never in git) builds the address in, with the text that
//! `tools/player-zip/build_zips.py` looks for. Without it nothing is built in.
//! Every Windows build also says in its Properties what it is and who made it, as an honest DLL should.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=OPENREGIONS_SERVER");
    println!("cargo:rerun-if-env-changed=OPENREGIONS_ONLY_THIS_PC");
    println!("cargo:rerun-if-env-changed=OPENREGIONS_SERVER_NAME");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        version_info().expect("the version information could not be built in: rc.exe of the Windows SDK, or windres, is needed");
    }
    let server = std::env::var("OPENREGIONS_SERVER").unwrap_or_default();
    if server.is_empty() {
        return;
    }
    let host = server.strip_prefix("https://").unwrap_or("");
    let label = |l: &str| {
        !l.is_empty() && !l.starts_with('-') && !l.ends_with('-')
            && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    let name = host.contains('.') && host.split('.').all(label) && host.bytes().any(|b| b.is_ascii_lowercase());
    // The value is not in the message: build logs get around.
    assert!(name, "OPENREGIONS_SERVER must be https:// and a host name in small letters, without port, path or final slash");
    assert!(std::env::var_os("OPENREGIONS_ONLY_THIS_PC").is_none(), "OPENREGIONS_SERVER and OPENREGIONS_ONLY_THIS_PC exclude each other");
    println!("cargo:rustc-env=OPENREGIONS_RELEASE=[openregions-release server={server} version={}]", env!("CARGO_PKG_VERSION"));
}

/// What Windows shows under Properties, Details. The version comes from `Cargo.toml`.
fn version_info() -> std::io::Result<()> {
    let mut info = winresource::WindowsResource::new();
    info.set_language(0x0409); // English
    info.set_version_info(winresource::VersionInfo::FILETYPE, 2); // a DLL
    for (name, text) in [
        ("CompanyName", "OpenRegions"),
        ("ProductName", "OpenRegions"),
        ("FileDescription", "OpenRegions plugin for SimCity (2013), an unofficial community mod"),
        ("InternalName", "openregions_plugin"),
        ("OriginalFilename", "openregions_plugin.dll"),
        ("LegalCopyright", "Copyright (c) 2026 the OpenSCP contributors, MIT License"),
        ("Comments", "Loaded by the mod loader Simoder. Not made by or affiliated with Electronic Arts or Maxis."),
    ] {
        info.set(name, text);
    }
    info.compile()
}
