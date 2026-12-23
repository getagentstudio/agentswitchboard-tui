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
    ];
    let mut reach = ReachTracker::new(&labels);
    Hegel::new(|case| {
        let suffix = case.draw(draw::integers::<u32>());
        let first = format!("00000000-0000-7000-8000-{suffix:012x}");
        let second = format!("00000000-0000-7000-a000-{suffix:012x}");
        let v4 = first.replace("-7000-", "-4000-");
        let inline = format!("--session={v4}");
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
            _ => vec![],
        };
        let parsed = parse(args.into_iter().map(Into::into));
        if matches!(index, 0..=2 | 8 | 12 | 14 | 15) {
            let Invocation::Launch(options) = parsed.unwrap() else {
                panic!("not a launch")
            };
            assert_eq!(
                options.session.map(|v| v.to_string()),
                match index {
                    0 | 2 | 12 => Some(first),
                    14 | 15 => Some(v4),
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

#[test]
fn environment_rejection_is_independent_of_other_keys() {
    use crate::{StartupError, process_hardening::check_environment_names};

    let labels = [
        "upper",
        "lower",
        "mixed",
        "opencode",
        "xdg",
        "mixed opencode",
        "mixed xdg",
        "NO_PROXY",
        "no_proxy",
        "No_Proxy",
        "unrelated",
    ];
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
        let index = case.draw(draw::integers::<usize>().max_value(labels.len() - 1));
        let forbidden = Err(StartupError::Environment);
        let (candidate, expected) = match index {
            0 => (bad.to_owned(), forbidden),
            1 => (bad.to_ascii_lowercase(), forbidden),
            2 => {
                let split = case.draw(
                    draw::integers::<usize>()
                        .min_value(1)
                        .max_value(bad.len() - 1),
                );
                let (upper, lower) = bad.split_at(split);
                (format!("{upper}{}", lower.to_ascii_lowercase()), forbidden)
            }
            3 => (format!("OPENCODE_{suffix}"), forbidden),
            4 => (format!("XDG_{suffix}"), forbidden),
            5 => (format!("OpEnCoDe_{suffix}"), forbidden),
            6 => (format!("XdG_{suffix}"), forbidden),
            7..=9 => (labels[index].to_owned(), Ok(())),
            _ => (format!("SAFE_{suffix}"), Ok(())),
        };
        let other = format!("UNRELATED_{suffix}");
        let names = ["TERM", &candidate, &other];
        assert_eq!(
            check_environment_names(names.into_iter().map(Into::into)),
            expected,
            "{candidate}"
        );
        reach.mark(labels[index]);
    })
    .settings(campaign_settings("native environment", 1000))
    .run();
    eprintln!("{reach:?}");
    reach.assert_all_reached();
}
