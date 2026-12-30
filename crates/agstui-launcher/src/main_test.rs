use super::{canonical_uuid, parse_args};
use std::ffi::OsString;

#[test]
fn usage_lists_session_aliases_and_scope_flags() {
    assert_eq!(
        parse_args(["-s".into()].into_iter()).unwrap_err(),
        format!("invalid argument\n{}", super::USAGE)
    );
    assert_eq!(
        super::USAGE,
        "agstui [-s|--session UUIDv4|UUIDv7] [--machine UUIDv7] [--workspace UUIDv7]"
    );
}

#[test]
fn launch_arguments_require_unique_flags_and_distinguish_sessions_from_workspaces() {
    let id = "01905563-9acd-7123-a923-456789abcdef";
    let v4 = "01905563-9acd-4123-a923-456789abcdef";
    let upper = id.to_uppercase();
    let valid = ["--session", id, "--workspace", id].map(OsString::from);
    assert_eq!(parse_args(valid.clone().into_iter()).unwrap(), valid);
    for input in [
        vec!["--session".into(), v4.into()],
        vec!["-s".into(), v4.into()],
        vec![format!("-s={}", v4.to_uppercase()).into()],
        vec![format!("--session={}", v4.to_uppercase()).into()],
    ] {
        assert_eq!(
            parse_args(input.into_iter()).unwrap(),
            ["--session", v4].map(OsString::from)
        );
    }
    for input in [
        vec!["--machine".into(), id.into(), "--session".into(), v4.into()],
        vec!["--machine".into(), id.into(), format!("-s={v4}").into()],
        vec![
            format!("--machine={id}").into(),
            "--session".into(),
            v4.into(),
        ],
    ] {
        assert_eq!(
            parse_args(input.into_iter()).unwrap(),
            ["--machine", id, "--session", v4].map(OsString::from)
        );
    }
    for (alias, flag) in [("-h", "--help"), ("-V", "--version")] {
        assert_eq!(
            parse_args([alias.into()].into_iter()).unwrap(),
            [OsString::from(flag)]
        );
    }
    for args in [
        vec!["--session", id, "--session", id],
        vec!["-s", id, "--session", v4],
        vec!["--session", id, "-s", v4],
        vec!["-s="],
        vec!["-s", "name"],
        vec!["-s", "01905563-9acd-7123-7923-456789abcdef"],
        vec!["-s=01905563-9acd-5123-a923-456789abcdef"],
        vec!["-s=01905563-9acd-7123-a923-456789abcde\n"],
        vec!["-s=01905563-9acd-7123-a923-456789abcdef", "-s", id],
        vec!["--workspace", id, "--workspace", id],
        vec!["--unknown", id],
        vec!["--workspace", v4],
        vec![
            "--session=01905563-9acd-4123-a923-456789abcdef",
            "--session",
            id,
        ],
        vec!["--session="],
        vec!["--machine", v4],
        vec!["--machine", "invalid"],
        vec!["--machine", upper.as_str()],
        vec!["--machine", id, "--machine", id],
        vec!["--machine=", id],
        vec!["--workspace=01905563-9acd-7123-a923-456789abcdef"],
        vec!["--help", "--machine", id],
        vec!["--machine", id, "--version"],
        vec!["-V", id],
        vec!["--workspace", "invalid"],
        vec!["--session"],
        vec!["--version", "--help"],
        vec!["positional"],
    ] {
        let error = parse_args(args.iter().map(OsString::from)).unwrap_err();
        assert_eq!(
            error.lines().skip(1).collect::<Vec<_>>(),
            [super::USAGE],
            "{args:?}"
        );
    }
}

#[test]
fn only_canonical_session_versions() {
    let valid = "01905563-9acd-7123-a923-456789abcdef";
    assert!(canonical_uuid(valid));
    for (position, original) in valid.bytes().enumerate() {
        for byte in 0..=127 {
            let mut candidate = valid.as_bytes().to_vec();
            candidate[position] = byte;
            let expected = match position {
                14 => matches!(byte, b'4' | b'7'),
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

#[test]
fn editor_preferences_cross_the_same_allowlist_as_terminal_settings() {
    let names = super::child_exec::FORWARDED_ENV
        .split_ascii_whitespace()
        .collect::<std::collections::BTreeSet<_>>();
    assert!(names.contains("VISUAL") && names.contains("EDITOR"));
    assert!(!names.contains("PATH") && !names.contains("DYLD_INSERT_LIBRARIES"));
}
