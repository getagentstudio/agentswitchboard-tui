use super::*;
use crate::remote_broker_launch::evaluate_broker_reload;
use crate::remote_reload_loop::ServedIdentity;
use agentstudio_link_quiche::ManualLinkClock;
use agentstudio_router_broker::peer_transport::FixtureUidAuthenticator;
use std::collections::VecDeque;
use uuid::Uuid;

const START_MS: u64 = 1_796_691_000_000;

fn id(last: u8) -> Uuid {
    let mut bytes = *Uuid::parse_str("01900000-0000-7000-8000-000000000000")
        .unwrap()
        .as_bytes();
    bytes[15] = last;
    Uuid::from_bytes(bytes)
}

fn person_link(scheme: &str, organization: Uuid) -> String {
    format!("{scheme}://central.example/v1/organizations/{organization}/ws/cli")
}

fn enrollment() -> LocalEnrollment {
    LocalEnrollment {
        machine_id: id(1),
        organization_id: id(2),
        person_id: id(3),
        service_id: id(4),
        endpoint_ids: vec!["codex-local".into(), "claude-local".into()],
        person_link_url: Some(person_link("wss", id(2))),
    }
}

fn parse(arguments: &[&str]) -> Result<GatewayAutoLaunch, GatewayAutoLaunchError> {
    parse_auto_arguments(arguments.iter().map(OsString::from).collect())
}

fn launch_for(enrollment: &LocalEnrollment) -> Result<RemoteLinkLaunch, GatewayAutoLaunchError> {
    parse(&[])?.launch_for(enrollment, "/private/gw.sock".into())
}

#[test]
fn no_arguments_and_auto_choose_the_same_launcher_only_gateway() {
    let bare = parse(&[]).unwrap();
    assert_eq!(bare, parse(&["--auto"]).unwrap());
    assert_eq!(bare.socket, None);
    assert_eq!(bare.workspace_ids, None);
    assert_eq!(bare.peer_auth, GatewayPeerAuth::LauncherOnly);
}

#[test]
fn a_socket_and_repeated_workspaces_are_taken_in_the_order_given() {
    let (first, second) = (id(9).to_string(), id(8).to_string());
    let auto = parse(&[
        "--socket",
        "/private/gw.sock",
        "--workspace",
        &first,
        "--auto",
        "--workspace",
        &second,
    ])
    .unwrap();
    assert_eq!(auto.socket, Some("/private/gw.sock".into()));
    assert_eq!(
        auto.workspace_ids,
        Some(vec![first.parse().unwrap(), second.parse().unwrap()])
    );
}

#[test]
fn a_command_line_that_is_not_one_automatic_launch_is_refused() {
    let v4 = "7d444840-9dc0-41d1-b245-5ffdce74fad2";
    for (arguments, reason) in [
        (vec!["--auto", "--auto"], "Usage:"),
        (vec!["--socket"], "Usage:"),
        (vec!["--socket", "/a", "--socket", "/b"], "Usage:"),
        (vec!["--workspace"], "Usage:"),
        (vec!["--remote-link"], "Usage:"),
        (vec!["--auto", "--remote-link", "/config.json"], "Usage:"),
        (vec!["--bind", "127.0.0.1:0"], "Usage:"),
        (vec!["gateway.sock"], "Usage:"),
        (vec!["--socket", "gw.sock"], "--socket must be absolute"),
        (vec!["--workspace", v4], "--workspace must be a UUIDv7"),
        (vec!["--workspace", "all"], "--workspace must be a UUIDv7"),
        #[cfg(debug_assertions)]
        (
            vec!["--router-root", "router"],
            "--router-root must be absolute",
        ),
        #[cfg(not(debug_assertions))]
        (vec!["--router-root", "/private/router"], "Usage:"),
        #[cfg(not(feature = "staged-authority"))]
        (vec!["--staged-uid-only"], "Usage:"),
    ] {
        let refusal = parse(&arguments).unwrap_err().to_string();
        assert!(refusal.starts_with(reason), "{arguments:?}: {refusal}");
    }
}

#[cfg(feature = "staged-authority")]
#[test]
fn a_staged_build_can_ask_to_trust_any_peer_of_this_user() {
    let auto = parse(&["--staged-uid-only"]).unwrap();
    assert_eq!(auto.peer_auth, GatewayPeerAuth::FixtureUidOnly);
}

#[test]
fn an_enrollment_serves_every_endpoint_of_its_machine_through_the_broker() {
    let launch = launch_for(&enrollment()).unwrap();
    let endpoint = |endpoint_id: &str| EndpointRef {
        service_id: id(4).to_string(),
        endpoint_id: endpoint_id.into(),
    };
    assert!(
        launch
            .routes
            .scope
            .allows_endpoint(&endpoint("codex-local"))
    );
    assert!(
        launch
            .routes
            .scope
            .allows_endpoint(&endpoint("claude-local"))
    );
    assert!(
        !launch
            .routes
            .scope
            .allows_endpoint(&endpoint("other-local"))
    );
    assert_eq!(launch.machine_id.as_bytes(), id(1).as_bytes());
    assert_eq!(launch.peer_auth, GatewayPeerAuth::LauncherOnly);
    let GatewayLinkMode::RouterBroker { broker, url, .. } = launch.mode else {
        panic!("not a broker launch");
    };
    assert_eq!(broker.person_id, id(3));
    assert_eq!(url.as_str(), person_link("wss", id(2)));
}

#[test]
fn a_missing_foreign_or_insecure_person_link_is_refused() {
    for (url, reason) in [
        (
            None,
            "the Router named no Person-Link URL for this Mac's enrollment",
        ),
        (
            Some(person_link("wss", id(7))),
            "the Router's Person-Link URL is another organization's",
        ),
        (
            Some("wss://central.example/elsewhere".into()),
            "the Router's Person-Link URL was refused",
        ),
        // A staged build takes ws:// too, but only to loopback, which this host is not.
        (
            Some(person_link("ws", id(2))),
            "the Router's Person-Link URL was refused",
        ),
        #[cfg(not(feature = "staged-authority"))]
        (
            Some(person_link("ws", id(2)).replace("central.example", "127.0.0.1:1")),
            "the Router's Person-Link URL was refused",
        ),
    ] {
        let described = LocalEnrollment {
            person_link_url: url.clone(),
            ..enrollment()
        };
        let refusal = launch_for(&described)
            .err()
            .unwrap_or_else(|| panic!("served with {url:?}"));
        assert!(
            refusal.to_string().starts_with(reason),
            "{url:?}: {refusal}"
        );
    }
}

/// How a reload to `next` ends for a gateway that `enrollment()` launched.
fn reload_refusal(next: &LocalEnrollment) -> Option<String> {
    let launched = launch_for(&enrollment()).unwrap();
    let next = launch_for(next).unwrap();
    if let Err(reason) = ServedIdentity::of(&launched).check_unchanged(&next) {
        return Some(reason.to_owned());
    }
    let GatewayLinkMode::RouterBroker {
        broker,
        url,
        workspace_ids,
    } = &launched.mode
    else {
        panic!("not a broker launch");
    };
    evaluate_broker_reload(broker, url, workspace_ids, &next.mode)
        .err()
        .map(|refusal| refusal.to_string())
}

#[test]
fn a_reload_keeps_only_the_enrollment_the_gateway_launched_with() {
    assert_eq!(reload_refusal(&enrollment()), None);
    let reordered = LocalEnrollment {
        endpoint_ids: enrollment().endpoint_ids.into_iter().rev().collect(),
        ..enrollment()
    };
    assert_eq!(reload_refusal(&reordered), None);
    let changed = |change: fn(&mut LocalEnrollment)| {
        let mut next = enrollment();
        change(&mut next);
        reload_refusal(&next).expect("a changed enrollment is refused")
    };
    for (change, reason) in [
        (
            (|next| next.machine_id = id(11)) as fn(&mut LocalEnrollment),
            "the machine id changed",
        ),
        (|next| next.service_id = id(14), "the endpoint changed"),
        (
            |next| next.endpoint_ids.push("extra-local".into()),
            "the endpoint changed",
        ),
        (|next| next.person_id = id(13), "the broker target changed"),
        (
            |next| {
                next.organization_id = id(12);
                next.person_link_url = Some(person_link("wss", id(12)));
            },
            "the central link target changed",
        ),
    ] {
        let refusal = changed(change);
        assert!(refusal.ends_with(reason), "{reason}: {refusal}");
    }
}

/// Signals a case wrote down, then silence. The case keeps the ones never taken.
struct ScriptedSignals<'a>(&'a mut VecDeque<LifecycleEvent>);
impl LifecycleSignal for ScriptedSignals<'_> {
    async fn next(&mut self) -> LifecycleEvent {
        match self.0.pop_front() {
            Some(event) => event,
            None => std::future::pending().await,
        }
    }
}

/// The clock never moves, so nothing but the stop can end the wait for the Router.
#[cfg(debug_assertions)]
#[tokio::test]
async fn a_stop_ends_the_wait_for_a_router_and_a_reload_does_not() {
    use agentstudio_gateway_core::ports::diagnostic_sink::NoopDiagnosticSink;
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("broker")).unwrap();
    for path in [&root, &root.join("broker")] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let socket = root.join("gw.sock");
    let auto = parse(&[
        "--router-root",
        root.to_str().unwrap(),
        "--socket",
        socket.to_str().unwrap(),
    ])
    .unwrap();
    let mut signals = VecDeque::from([LifecycleEvent::Reload, LifecycleEvent::Stop]);
    run_auto_launch(
        auto,
        Arc::new(ManualLinkClock::at_unix_ms(START_MS)),
        Arc::new(FixtureUidAuthenticator),
        ScriptedSignals(&mut signals),
        Arc::new(NoopDiagnosticSink),
    )
    .await
    .unwrap();
    assert_eq!(signals.len(), 0, "the reload ended the wait");
    assert!(!socket.exists());
}
