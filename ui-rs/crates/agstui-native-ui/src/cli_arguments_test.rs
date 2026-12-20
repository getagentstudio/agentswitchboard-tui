use super::{Invocation, parse};
#[test]
fn informational_flags_stand_alone() {
    for (flag, expected) in [
        ("--help", Invocation::Help),
        ("--version", Invocation::Version),
    ] {
        assert_eq!(parse([flag.into()].into_iter()).unwrap(), expected);
        assert!(parse([flag.into(), "--session".into()].into_iter()).is_err());
    }
}
#[test]
fn launcher_grammar_requires_canonical_ids() {
    for bad in [
        "00000000-0000-4000-8000-000000000001",
        "00000000-0000-7000-7000-000000000001",
        "00000000-0000-7000-8000-00000000000A",
        "00000000000070008000000000000001",
    ] {
        assert!(parse(["--session".into(), bad.into()].into_iter()).is_err());
    }
    for bad in [
        "--extra-plugin",
        "--approval-status",
        "--gateway-socket",
        "positional",
        "--workspace",
    ] {
        assert!(parse([bad.into()].into_iter()).is_err());
    }
}
