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
        "machine with session",
        "inline machine",
        "machine v4 rejected",
        "machine duplicate",
        "machine with help",
        "machine noncanonical",
    ];
    let mut reach = ReachTracker::new(&labels);
    Hegel::new(|case| {
        let suffix = case.draw(draw::integers::<u32>());
        let first = format!("00000000-0000-7000-8000-{suffix:012x}");
        let second = format!("00000000-0000-7000-a000-{suffix:012x}");
        let v4 = first.replace("-7000-", "-4000-");
        let inline = format!("--session={v4}");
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
            _ => vec![],
        };
        let parsed = parse(args.into_iter().map(Into::into));
        if matches!(index, 0..=2 | 8 | 12 | 14 | 15 | 18 | 19) {
            let Invocation::Launch(options) = parsed.unwrap() else {
                panic!("not a launch")
            };
            assert_eq!(
                options.session.map(|v| v.to_string()),
                match index {
                    0 | 2 | 12 => Some(first.clone()),
                    14 | 15 | 18 => Some(v4),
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
