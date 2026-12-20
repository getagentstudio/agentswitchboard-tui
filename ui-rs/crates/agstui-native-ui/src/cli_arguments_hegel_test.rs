use super::{Invocation, parse};
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::{Hegel, generators as draw};

#[test]
fn launcher_accepts_only_valid_flag_sequences() {
    let labels = [
        "session",
        "workspace",
        "both",
        "duplicate",
        "v4",
        "unknown",
        "positional",
        "missing",
        "empty",
        "help",
        "version",
        "workspace duplicate",
        "reverse order",
        "noncanonical",
    ];
    let mut reach = ReachTracker::new(&labels);
    Hegel::new(|case| {
        let suffix = case.draw(draw::integers::<u32>());
        let first = format!("00000000-0000-7000-8000-{suffix:012x}");
        let second = format!("00000000-0000-7000-a000-{suffix:012x}");
        let v4 = first.replace("-7000-", "-4000-");
        let index = case.draw(draw::integers::<usize>().max_value(13));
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
            _ => vec![],
        };
        let parsed = parse(args.into_iter().map(Into::into));
        if matches!(index, 0..=2 | 8 | 12) {
            let Invocation::Launch(options) = parsed.unwrap() else {
                panic!("not a launch")
            };
            assert_eq!(
                options.session.map(|v| v.to_string()),
                matches!(index, 0 | 2 | 12).then_some(first)
            );
            assert_eq!(
                options.workspace.map(|v| v.to_string()),
                matches!(index, 1 | 2 | 12).then_some(second)
            );
        } else if index == 9 {
            assert_eq!(parsed, Ok(Invocation::Help));
        } else if index == 10 {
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

#[test]
fn environment_rejection_is_independent_of_other_keys() {
    let labels = ["upper", "lower", "opencode", "xdg", "no proxy", "unrelated"];
    let mut reach = ReachTracker::new(&labels);
    Hegel::new(|case| {
        let suffix = case.draw(draw::integers::<u64>());
        let choices = [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
            "SSLKEYLOGFILE",
            "ALL_PROXY",
        ];
        let bad = choices[case.draw(draw::integers::<usize>().max_value(choices.len() - 1))];
        let index = case.draw(draw::integers::<usize>().max_value(5));
        let candidate = match index {
            0 => bad.to_owned(),
            1 => bad.to_lowercase(),
            2 => format!("OPENCODE_{suffix}"),
            3 => format!("XDG_{suffix}"),
            4 => "NO_PROXY".to_owned(),
            _ => format!("SAFE_{suffix}"),
        };
        let actual = crate::check_forbidden_env(|key| {
            key.strip_suffix('*')
                .map_or(key == candidate, |prefix| candidate.starts_with(prefix))
                || key == "TERM"
        });
        assert_eq!(
            actual,
            if index < 4 {
                Err(crate::StartupError::Environment)
            } else {
                Ok(())
            }
        );
        reach.mark(labels[index]);
    })
    .settings(campaign_settings("native environment", 1000))
    .run();
    eprintln!("{reach:?}");
    reach.assert_all_reached();
}
