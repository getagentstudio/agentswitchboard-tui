use super::*;
use crate::central_authority_feed::tests::{person, v7_text};

pub(crate) fn settings() -> PersonAuthoritySettings {
    let org = v7_text(0x31, 0).parse().unwrap();
    PersonAuthoritySettings {
        url: PersonAuthorityUrl::parse(
            &format!("wss://central.example/v1/organizations/{org}/ws/cli"),
            org,
        )
        .unwrap(),
        person_id: person(),
        target_machine_id: v7_text(0x41, 0).parse().unwrap(),
        #[cfg(feature = "staged-bearer-file")]
        bearer_file: None,
    }
}

#[test]
fn only_the_exact_target_and_permitted_scheme_parse() {
    let org = v7_text(0x31, 0).parse().unwrap();
    let path = format!("/v1/organizations/{org}/ws/cli");
    let local = format!("ws://127.0.0.1:8888{path}");
    assert_eq!(
        PersonAuthorityUrl::parse(&local, org).is_ok(),
        cfg!(feature = "staged-authority")
    );
    for url in [
        format!("ws://central.example{path}"),
        format!("wss://user@host{path}"),
        format!("wss://host{path}?q"),
        format!("wss://host{path}#frag"),
        format!("wss://host{path}/"),
        format!("wss://host/v1/organizations/{org}/link"),
    ] {
        assert!(PersonAuthorityUrl::parse(&url, org).is_err());
    }
}

#[test]
fn only_bounded_compact_bytes_reach_a_sensitive_header() {
    let target = settings();
    let secret = "x".repeat(MAX_PERSON_BEARER_BYTES);
    for suffix in ["", "\n", "\r\n"] {
        let token = PersonUpgradeCredential::read(&target, format!("{secret}{suffix}").as_bytes())
            .unwrap()
            .bearer;
        assert_eq!(format!("{token:?}"), "<16384 bytes>");
        let header = token.protocol_header().unwrap();
        assert!(header.is_sensitive());
        assert!(header.as_bytes() == format!("switchboard.v1, bearer.{secret}").as_bytes());
    }
    for bad in [
        "",
        "\n",
        "a,b",
        "a b",
        "aa\r\nbb",
        &format!("{secret}a"),
        &format!("{secret}\r\nx"),
    ] {
        assert!(PersonUpgradeCredential::read(&target, bad.as_bytes()).is_err());
    }
}

#[test]
fn cancellation_and_intervening_dials_never_unspend_the_last_4096() {
    let target = settings();
    let mut ledger = SpentBearerLedger::default();
    let mut reserve = |id: u32| {
        ledger.reserve_for_dial(
            PersonUpgradeCredential::read(&target, id.to_string().as_bytes()).unwrap(),
        )
    };
    drop(reserve(0).unwrap());
    drop(reserve(1).unwrap());
    assert!(matches!(
        reserve(0),
        Err(CredentialAcquisitionError::AlreadySpent)
    ));
    for id in 2..4096 {
        drop(reserve(id).unwrap());
    }
    assert!(matches!(
        reserve(0),
        Err(CredentialAcquisitionError::AlreadySpent)
    ));
    drop(reserve(4096).unwrap());
    assert!(matches!(
        reserve(1),
        Err(CredentialAcquisitionError::AlreadySpent)
    ));
    drop(reserve(0).unwrap());
}

#[cfg(feature = "staged-bearer-file")]
#[test]
fn only_a_single_link_private_regular_file_is_consumed() {
    use RuntimeFileSingleUseBearerProvider as FileProvider;
    use std::fs::{self, Permissions};
    use std::os::unix::fs::{PermissionsExt, symlink};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    fs::set_permissions(&root, Permissions::from_mode(0o700)).unwrap();
    let path = root.join("credential");
    let other = root.join("other");
    fs::write(&other, b"abc.def.ghi").unwrap();
    fs::set_permissions(&other, Permissions::from_mode(0o600)).unwrap();
    let mut target = settings();
    target.bearer_file = Some(path.clone());
    let read = || FileProvider::read_once(&target);
    symlink(&other, &path).unwrap();
    assert!(read().is_err());
    fs::remove_file(&path).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    assert!(read().is_err());
    fs::remove_file(&path).unwrap();
    fs::hard_link(&other, &path).unwrap();
    assert!(read().is_err());
    fs::remove_file(&other).unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o640)).unwrap();
    assert!(read().is_err());
    fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(&root, Permissions::from_mode(0o750)).unwrap();
    assert!(read().is_err());
    fs::set_permissions(&root, Permissions::from_mode(0o700)).unwrap();
    assert!(!FileProvider::private_to_user(
        rustix::process::geteuid().as_raw() ^ 1,
        0o600
    ));
    let issued = read().unwrap();
    assert_eq!(fs::metadata(&path).unwrap().len(), 0);
    assert!(
        SpentBearerLedger::default()
            .reserve_for_dial(issued)
            .is_ok()
    );
    assert!(matches!(
        read(),
        Err(CredentialAcquisitionError::WaitingForFreshCredential)
    ));
}
