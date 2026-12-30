use super::{Invocation, parse};
#[test]
fn informational_flags_stand_alone() {
    for (flag, expected) in [
        ("--help", Invocation::Help),
        ("-h", Invocation::Help),
        ("-V", Invocation::Version),
        ("--version", Invocation::Version),
    ] {
        assert_eq!(parse([flag.into()].into_iter()).unwrap(), expected);
        assert!(parse([flag.into(), "--session".into()].into_iter()).is_err());
    }
}
#[test]
fn launcher_grammar_requires_canonical_ids() {
    for bad in [
        "00000000-0000-5000-8000-000000000001",
        "00000000-0000-7000-7000-000000000001",
        "00000000-0000-7000-8000-00000000000X",
        "00000000000070008000000000000001",
    ] {
        assert!(parse(["--session".into(), bad.into()].into_iter()).is_err());
        assert!(parse([format!("-s={bad}").into()].into_iter()).is_err());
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

#[test]
fn session_v4_is_normalized_and_workspace_remains_v7() {
    let id = "00000000-0000-4000-8000-00000000000A";
    for input in [
        vec!["--session".into(), id.into()],
        vec!["-s".into(), id.into()],
        vec![format!("-s={id}").into()],
        vec![format!("--session={id}").into()],
    ] {
        let Invocation::Launch(options) = parse(input.into_iter()).unwrap() else {
            panic!("expected launch")
        };
        assert_eq!(options.session.unwrap().to_string(), id.to_lowercase());
    }
    assert!(parse(["--workspace".into(), id.into()].into_iter()).is_err());
    assert!(
        parse(
            [
                format!("--session={id}").into(),
                "--session".into(),
                id.into()
            ]
            .into_iter()
        )
        .is_err()
    );
}

#[test]
fn session_names_are_not_flags_control_sequences_or_blank() {
    for bad in [
        "",
        "  ",
        "--machine",
        "lead\n",
        "\tlead",
        "lead\0",
        "\x1b[2J",
    ] {
        assert!(parse(["--session".into(), bad.into()].into_iter()).is_err());
    }
    assert!(
        matches!(parse(["--session=Daily Lead".into()].into_iter()), Ok(Invocation::Lookup(_,query)) if query=="Daily Lead")
    );
    assert!(parse(["--session=Lead".into(), "--session=Another".into()].into_iter()).is_err());
}

#[test]
fn short_session_names_share_the_long_session_slot() {
    assert_eq!(
        parse(["-s=会話=Team".into()].into_iter()),
        Ok(Invocation::Lookup(
            super::CliOptions::default(),
            "会話=Team".into()
        ))
    );
    for input in [vec!["-s", "Daily Lead"], vec!["-s=Daily Lead"]] {
        assert_eq!(
            parse(input.into_iter().map(Into::into)),
            Ok(Invocation::Lookup(
                super::CliOptions::default(),
                "Daily Lead".into()
            ))
        );
    }
    for input in [
        vec!["-s=Daily", "--session", "Another"],
        vec!["--session=Daily", "-s=Another"],
        vec!["-s", "-s"],
        vec!["-s="],
        vec!["-s"],
    ] {
        assert_eq!(
            parse(input.into_iter().map(Into::into)),
            Err(crate::StartupError::Arguments)
        );
    }
}
