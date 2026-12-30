use super::{Invocation, parse};
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::{Hegel, generators as draw};

#[test]
fn short_session_preserves_lookup_and_rejection_for_arbitrary_text() {
    Hegel::new(|case| {
        let text = case.draw(draw::text());
        let expected = parse(["--session".into(), text.clone().into()].into_iter());
        assert_eq!(
            parse(["-s".into(), text.clone().into()].into_iter()),
            expected
        );
        assert_eq!(parse([format!("-s={text}").into()].into_iter()), expected);
        assert_eq!(
            parse([format!("--session={text}").into()].into_iter()),
            expected
        );
    })
    .settings(campaign_settings("native session alias", 1000))
    .run();
}

#[test]
fn session_spelling_preserves_the_target_in_every_scope_order() {
    let machine = "00000000-0000-7000-8000-000000000001";
    let workspace = "00000000-0000-7000-8000-000000000002";
    Hegel::new(|case| {
        let suffix = case.draw(draw::integers::<u32>());
        let version = if case.draw(draw::booleans()) { 4 } else { 7 };
        let id = format!("aaaaaaaa-0000-{version}000-a000-{suffix:012x}");
        let expected = Invocation::Launch(super::CliOptions {
            session: Some(id.parse().unwrap()),
            machine: Some(machine.parse().unwrap()),
            workspace: Some(workspace.parse().unwrap()),
        });
        let value = if case.draw(draw::booleans()) {
            id.to_uppercase()
        } else {
            id
        };
        let flag = if case.draw(draw::booleans()) {
            "-s"
        } else {
            "--session"
        };
        let inline = format!("{flag}={value}");
        let session = if case.draw(draw::booleans()) {
            vec![inline.as_str()]
        } else {
            vec![flag, &value]
        };
        let machine = &["--machine", machine][..];
        let workspace = &["--workspace", workspace][..];
        for order in [
            [&session[..], machine, workspace],
            [&session, workspace, machine],
            [machine, &session, workspace],
            [workspace, &session, machine],
            [machine, workspace, &session],
            [workspace, machine, &session],
        ] {
            assert_eq!(
                parse(order.concat().into_iter().map(Into::into)).unwrap(),
                expected
            );
        }
    })
    .settings(campaign_settings("native scoped session", 1000))
    .run();
}

#[test]
fn mixed_session_aliases_cannot_overwrite_a_lookup_or_id() {
    Hegel::new(|case| {
        let suffix = case.draw(draw::integers::<u32>());
        let id = format!("00000000-0000-7000-8000-{suffix:012x}");
        let name = format!("会話={suffix}");
        for (first, second) in [("-s", "--session"), ("--session", "-s")] {
            for (a, b) in [(&name, &id), (&id, &name), (&name, &name), (&id, &id)] {
                assert_eq!(
                    parse([format!("{first}={a}").into(), second.into(), b.into()].into_iter()),
                    Err(crate::StartupError::Arguments)
                );
            }
        }
    })
    .settings(campaign_settings("native duplicate session", 1000))
    .run();
}

#[test]
fn launcher_accepts_only_valid_flag_sequences() {
    let labels = [
        "session",
        "workspace",
        "both",
        "duplicate",
        "workspace v4 rejected",
        "unknown",
        "positional",
        "missing",
        "empty",
        "help",
        "version",
        "workspace duplicate",
        "reverse order",
        "noncanonical",
        "session v4",
        "inline session v4",
        "short help",
        "short version",
        "machine with session",
        "inline machine",
        "machine v4 rejected",
        "machine duplicate",
        "machine with help",
        "machine noncanonical",
        "short session",
        "inline short session",
        "duplicate short then long",
        "duplicate long then short",
    ];
    let mut reach = ReachTracker::new(&labels);
    Hegel::new(|case| {
        let suffix = case.draw(draw::integers::<u32>());
        let first = format!("00000000-0000-7000-8000-{suffix:012x}");
        let second = format!("00000000-0000-7000-a000-{suffix:012x}");
        let v4 = first.replace("-7000-", "-4000-");
        let inline = format!("--session={v4}");
        let short = format!("-s={v4}");
        let inline_machine = format!("--machine={second}");
        let index = case.draw(draw::integers::<usize>().max_value(labels.len() - 1));
        let compact = first.replace('-', "");
        let args: Vec<&str> = match index {
            0 => vec!["--session", &first],
            1 => vec!["--workspace", &second],
            2 => vec!["--workspace", &second, "--session", &first],
            3 => vec!["--session", &first, "--session", &second],
            4 => vec!["--workspace", &v4],
            5 => vec!["--extra-plugin", &first],
            6 => vec![&second],
            7 => vec!["--workspace"],
            9 => vec!["--help"],
            10 => vec!["--version"],
            11 => vec!["--workspace", &second, "--workspace", &first],
            12 => vec!["--session", &first, "--workspace", &second],
            13 => vec!["--session", &compact],
            14 => vec!["--session", &v4],
            15 => vec![&inline],
            16 => vec!["-h"],
            17 => vec!["-V"],
            18 => vec!["--machine", &first, "--session", &v4],
            19 => vec![&inline_machine],
            20 => vec!["--machine", &v4],
            21 => vec!["--machine", &first, "--machine", &second],
            22 => vec!["--machine", &first, "--help"],
            23 => vec!["--machine", &compact],
            24 => vec!["-s", &first],
            25 => vec![&short],
            26 => vec![&short, "--session", &first],
            27 => vec![&inline, "-s", &second],
            _ => vec![],
        };
        let parsed = parse(args.into_iter().map(Into::into));
        if matches!(index, 0..=2 | 8 | 12 | 14 | 15 | 18 | 19 | 24 | 25) {
            let Invocation::Launch(options) = parsed.unwrap() else {
                panic!("not a launch")
            };
            assert_eq!(
                options.session.map(|v| v.to_string()),
                match index {
                    0 | 2 | 12 | 24 => Some(first.clone()),
                    14 | 15 | 18 | 25 => Some(v4),
                    _ => None,
                }
            );
            assert_eq!(
                options.machine.map(|v| v.to_string()),
                match index {
                    18 => Some(first),
                    19 => Some(second.clone()),
                    _ => None,
                }
            );
            assert_eq!(
                options.workspace.map(|v| v.to_string()),
                matches!(index, 1 | 2 | 12).then_some(second)
            );
        } else if matches!(index, 9 | 16) {
            assert_eq!(parsed, Ok(Invocation::Help));
        } else if matches!(index, 10 | 17) {
            assert_eq!(parsed, Ok(Invocation::Version));
        } else {
            assert_eq!(parsed, Err(crate::StartupError::Arguments));
        }
        reach.mark(labels[index]);
    })
    .settings(campaign_settings("native launcher", 1000))
    .run();
    eprintln!("{reach:?}");
    reach.assert_all_reached();
}
