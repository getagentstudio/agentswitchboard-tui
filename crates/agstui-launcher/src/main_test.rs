use super::{canonical_uuid, forbidden_env, parse_args};
use std::ffi::OsString;

#[test]
fn forbidden_environment_names_are_refused_individually() {
    for name in [
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "SSLKEYLOGFILE",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "ssl_cert_file",
        "ssl_cert_dir",
        "sslkeylogfile",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        assert_eq!(forbidden_env(|key| key == name), Err(name));
    }
    assert_eq!(forbidden_env(|key| key == "NO_PROXY"), Ok(()));
    assert_eq!(forbidden_env(|key| key == "no_proxy"), Ok(()));
    assert_eq!(forbidden_env(|_| false), Ok(()));
}

#[test]
fn launch_arguments_require_unique_known_flags_and_uuidv7_values() {
    let id = "01905563-9acd-7123-a923-456789abcdef";
    let v4 = "01905563-9acd-4123-a923-456789abcdef";
    let valid = ["--session", id, "--workspace", id].map(OsString::from);
    assert_eq!(parse_args(valid.clone().into_iter()).unwrap(), valid);
    for args in [
        vec!["--session", id, "--session", id],
        vec!["--workspace", id, "--workspace", id],
        vec!["--unknown", id],
        vec!["--session", v4],
        vec!["--workspace", "invalid"],
        vec!["--session"],
        vec!["--version", "--help"],
        vec!["positional"],
    ] {
        assert!(
            parse_args(args.iter().map(OsString::from)).is_err(),
            "{args:?}"
        );
    }
}

#[test]
fn only_canonical_uuidv7() {
    let valid = "01905563-9acd-7123-a923-456789abcdef";
    assert!(canonical_uuid(valid));
    for (position, original) in valid.bytes().enumerate() {
        for byte in 0..=127 {
            let mut candidate = valid.as_bytes().to_vec();
            candidate[position] = byte;
            let expected = match position {
                14 => byte == b'7',
                19 => b"89ab".contains(&byte),
                _ if original == b'-' => byte == b'-',
                _ => b"0123456789abcdef".contains(&byte),
            };
            assert_eq!(
                canonical_uuid(std::str::from_utf8(&candidate).unwrap()),
                expected
            );
        }
    }
    assert!(!canonical_uuid(valid.get(1..).unwrap()));
    assert!(!canonical_uuid(&format!("{valid}0")));
}
