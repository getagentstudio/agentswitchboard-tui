use super::*;
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::generators as gs;
use std::net::{IpAddr, Ipv6Addr};

fn parse(arguments: &[&str]) -> Result<DaemonLaunchSource, DaemonLaunchError> {
    parse_daemon_arguments(arguments.iter().map(OsString::from).collect())
}

#[track_caller]
fn auto_options(arguments: &[&str]) -> AutoLaunchOptions {
    match parse(arguments).unwrap() {
        DaemonLaunchSource::LocalEnrollment(options) => options,
        DaemonLaunchSource::ConfigFile(path) => panic!("{arguments:?} read a file: {path:?}"),
    }
}

#[test]
fn no_arguments_and_auto_both_ask_the_router_from_any_loopback_port() {
    for arguments in [&[][..], &["--auto"]] {
        let options = auto_options(arguments);

        assert_eq!(options.bind, "127.0.0.1:0".parse().unwrap());
    }
    for arguments in [
        &["--bind", "[::1]:4433"][..],
        &["--auto", "--bind", "[::1]:4433"],
        &["--bind", "[::1]:4433", "--auto"],
    ] {
        assert_eq!(
            auto_options(arguments).bind,
            "[::1]:4433".parse().unwrap(),
            "{arguments:?}"
        );
    }
}

#[test]
fn a_config_file_stands_alone() {
    let source = parse(&["--config", "/etc/daemon.json"]).unwrap();
    assert!(matches!(
        source,
        DaemonLaunchSource::ConfigFile(path) if path == *"/etc/daemon.json"
    ));

    for arguments in [
        &["--config"][..],
        &["--config", "/a.json", "--auto"],
        &["--auto", "--config", "/a.json"],
        &["--bind", "127.0.0.1:0", "--config", "/a.json"],
        &["--auto", "--auto"],
        &["--bind"],
        &["--bind", "localhost:0"],
        &["--bind", "127.0.0.1:0", "--bind", "127.0.0.1:0"],
        &["--listen"],
        &["/a.json"],
    ] {
        assert!(
            matches!(parse(arguments), Err(DaemonLaunchError::Usage)),
            "{arguments:?}"
        );
    }
}

#[cfg(debug_assertions)]
#[test]
fn a_debug_build_may_name_one_absolute_router_root() {
    let options = auto_options(&["--auto", "--router-root", "/private/tmp/router"]);
    assert_eq!(
        options.broker().router_root,
        Some(PathBuf::from("/private/tmp/router"))
    );
    assert!(matches!(
        parse(&["--router-root", "router"]),
        Err(DaemonLaunchError::Config(
            DaemonConfigError::PathNotAbsolute {
                field: "--router-root"
            }
        ))
    ));
    for arguments in [
        &["--router-root"][..],
        &["--router-root", "/a", "--router-root", "/b"],
    ] {
        assert!(
            matches!(parse(arguments), Err(DaemonLaunchError::Usage)),
            "{arguments:?}"
        );
    }
}

#[cfg(not(debug_assertions))]
#[test]
fn a_release_build_has_no_router_root() {
    assert!(matches!(
        parse(&["--auto", "--router-root", "/private/tmp/router"]),
        Err(DaemonLaunchError::Usage)
    ));
}

/// SEC-06, with loopback spelled out here rather than asked of the standard library.
#[test]
fn only_a_loopback_bind_is_ever_accepted() {
    let mut reach = ReachTracker::new(&[
        "IPv4 loopback",
        "IPv4 refused",
        "IPv6 loopback",
        "IPv6 refused",
    ]);
    for pinned in ["0.0.0.0:0", "[::]:0", "[::ffff:127.0.0.1]:0", "10.0.0.1:0"] {
        assert!(
            matches!(
                parse(&["--auto", "--bind", pinned]),
                Err(DaemonLaunchError::Config(
                    DaemonConfigError::NonLoopbackBindRefused
                ))
            ),
            "{pinned}"
        );
    }
    hegel::Hegel::new(|tc| {
        let port = tc.draw(gs::integers::<u16>());
        let near_loopback = tc.draw(gs::integers::<u8>().max_value(1)) == 0;
        let (ip, loopback, reached) = if tc.draw(gs::integers::<u8>().max_value(1)) == 0 {
            let mut octets = tc.draw(gs::integers::<u32>()).to_be_bytes();
            if near_loopback {
                octets[0] = 127;
            }
            let loopback = octets[0] == 127;
            let reached = if loopback {
                "IPv4 loopback"
            } else {
                "IPv4 refused"
            };
            (IpAddr::from(octets), loopback, reached)
        } else {
            // `::1` and its neighbours or any low half, with or without a high half.
            let low = if tc.draw(gs::integers::<u8>().max_value(1)) == 0 {
                tc.draw(gs::integers::<u64>().max_value(3))
            } else {
                tc.draw(gs::integers::<u64>())
            };
            let high = if near_loopback {
                0
            } else {
                u128::from(tc.draw(gs::integers::<u64>())) << 64
            };
            let bits = high | u128::from(low);
            let reached = if bits == 1 {
                "IPv6 loopback"
            } else {
                "IPv6 refused"
            };
            (Ipv6Addr::from(bits).into(), bits == 1, reached)
        };
        let bind = SocketAddr::new(ip, port);

        let outcome = parse(&["--bind", &bind.to_string()]);

        if loopback {
            let Ok(DaemonLaunchSource::LocalEnrollment(options)) = outcome else {
                panic!("{bind} was refused");
            };
            assert_eq!(options.bind, bind);
        } else {
            assert!(
                matches!(
                    outcome,
                    Err(DaemonLaunchError::Config(
                        DaemonConfigError::NonLoopbackBindRefused
                    ))
                ),
                "{bind}"
            );
        }
        reach.mark(reached);
    })
    .settings(campaign_settings("daemon bind addresses", 1000))
    .run();
    reach.assert_all_reached();
}

/// SIGHUP asks the Router again: the same enrollment is confirmed, another one never served.
#[test]
fn a_reload_confirms_the_enrollment_it_launched_with_and_refuses_any_other() {
    use crate::daemon_broker_reload::evaluate_broker_reload;
    let id = agentstudio_router_broker::fresh_id;
    let enrolled = LocalEnrollment {
        machine_id: id(1),
        organization_id: id(2),
        person_id: id(3),
        service_id: id(4),
        endpoint_ids: vec!["claude-local".into()],
        person_link_url: None,
    };
    let options = auto_options(&["--auto"]);
    let served = options.launch_for(&enrolled).unwrap();
    let reload = |next: LocalEnrollment| {
        evaluate_broker_reload(
            &served,
            options.broker(),
            &options.launch_for(&next).unwrap(),
        )
    };

    assert_eq!(reload(enrolled.clone()), Ok(()));
    for moved in [
        LocalEnrollment {
            machine_id: id(5),
            ..enrolled.clone()
        },
        LocalEnrollment {
            organization_id: id(5),
            ..enrolled
        },
    ] {
        assert_eq!(reload(moved), Err("the broker target changed"));
    }
}
