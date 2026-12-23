//! The gateway executable carries an Info.plist that `codesign` seals into its
//! signature, so the Router broker can read its minimum-version field.
use std::process::Command;

#[test]
fn executable_info_plist_is_sealed_by_its_signature() {
    let suffix = if cfg!(debug_assertions) { ".debug" } else { "" };
    let identifier = format!("dev.shravansunder.agentstudio-gateway{suffix}");
    let expected = format!(
        "<key>CFBundleIdentifier</key><string>{identifier}</string>\
         <key>CFBundleShortVersionString</key><string>{}</string>",
        env!("CARGO_PKG_VERSION")
    );
    let built = env!("CARGO_BIN_EXE_agentstudio-gateway");
    let bytes = std::fs::read(built).unwrap();
    assert!(
        bytes
            .windows(expected.len())
            .any(|window| window == expected.as_bytes()),
        "embedded Info.plist missing"
    );
    // An ad-hoc signature needs no identity; codesign binds the section it finds.
    // The copy is inspected only, never executed.
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("agentstudio-gateway");
    std::fs::copy(built, &copy).unwrap();
    let signed = Command::new("codesign")
        .args(["--force", "--sign", "-"])
        .arg(&copy)
        .status()
        .unwrap();
    assert!(signed.success());
    let shown = Command::new("codesign")
        .arg("-dvvv")
        .arg(&copy)
        .output()
        .unwrap();
    let details = String::from_utf8_lossy(&shown.stderr);
    assert!(details.contains("Info.plist entries=2"), "{details}");
    assert!(
        details.contains(&format!("Identifier={identifier}\n")),
        "{details}"
    );
}
