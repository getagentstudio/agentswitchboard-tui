//! Seals a minimal Info.plist into the macOS `agentstudio-gateway` executable.
//! Its code signature then carries `CFBundleShortVersionString`, which the
//! Router broker checks against its minimum gateway version.
use std::{env, error::Error, fs, path::PathBuf};

const BINARY: &str = "agentstudio-gateway";

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");
    println!("cargo:rerun-if-env-changed=PROFILE");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return Ok(());
    }
    let suffix = if env::var("PROFILE")? == "release" {
        ""
    } else {
        ".debug"
    };
    let version = env::var("CARGO_PKG_VERSION")?;
    let plist = PathBuf::from(env::var("OUT_DIR")?).join("Info.plist");
    fs::write(
        &plist,
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>CFBundleIdentifier</key><string>dev.shravansunder.{BINARY}{suffix}</string><key>CFBundleShortVersionString</key><string>{version}</string></dict></plist>
"#
        ),
    )?;
    // Bin-only: test harnesses and examples must not carry the gateway's identity.
    println!(
        "cargo:rustc-link-arg-bin={BINARY}=-Wl,-sectcreate,__TEXT,__info_plist,{}",
        plist.display()
    );
    Ok(())
}
