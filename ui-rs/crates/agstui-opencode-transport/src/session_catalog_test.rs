use crate::{
    SwitchboardTransport,
    opencode_transport::tests::{get, setup_with_backend},
    route_backend::Backend,
};
use agentstudio_gateway_contract::session_list_wire::ListedSession;
use serde_json::json;

const HOME_MAC: &str = "m";
const OTHER_MAC: &str = "01a2a0dd-0000-7000-8000-0000000000b2";

fn elsewhere(session: &str) -> ListedSession {
    serde_json::from_value(json!({
        "sessionId":session, "machineId":OTHER_MAC, "title":"Elsewhere",
        "endpoint":{"serviceId":"00000000-0000-0000-0000-000000000002","endpointId":"claude-local"}
    }))
    .unwrap()
}

/// `ses_demo` is listed on two Macs; `ses_far` only on the other one.
async fn listed(launch: Option<(&str, &str)>) -> SwitchboardTransport {
    let (t, _) = setup_with_backend(Backend {
        listed_elsewhere: vec![elsewhere("ses_demo"), elsewhere("ses_far")],
        ..Default::default()
    });
    let (session, machine) = launch.unzip();
    let t = t.with_launch_machine(session.map(str::to_owned), machine.map(str::to_owned));
    get(&t, "session").await;
    t
}

fn machine_of(t: &SwitchboardTransport, id: &str) -> Result<String, u16> {
    t.listed(id)
        .map(|(_, s)| s.machine_id)
        .map_err(|r| r.status)
}

#[tokio::test]
async fn a_duplicated_session_id_resolves_only_with_the_named_mac() {
    let t = listed(None).await;
    assert_eq!(machine_of(&t, "ses_demo"), Err(409));
    assert_eq!(t.session_machine("ses_demo"), None);
    assert_eq!(machine_of(&t, "ses_far").as_deref(), Ok(OTHER_MAC));

    let t = listed(Some(("ses_demo", OTHER_MAC))).await;
    assert_eq!(machine_of(&t, "ses_demo").as_deref(), Ok(OTHER_MAC));
    assert!(t.open_session("ses_demo").await);
    assert_eq!(t.session_machine("ses_demo").as_deref(), Some(OTHER_MAC));
    // The named Mac scopes only the launch session.
    assert_eq!(machine_of(&t, "ses_far").as_deref(), Ok(OTHER_MAC));
}

#[tokio::test]
async fn a_session_named_on_a_mac_that_does_not_hold_it_is_unknown() {
    let t = listed(Some(("ses_far", HOME_MAC))).await;
    assert_eq!(machine_of(&t, "ses_far"), Err(404));
    assert!(!t.open_session("ses_far").await);
    assert_eq!(t.session_machine("ses_far"), None);
}

#[tokio::test]
async fn the_focused_listing_names_the_mac_of_a_duplicated_id() {
    let t = listed(Some(("ses_demo", HOME_MAC))).await;
    assert!(t.open_session("ses_demo").await);
    assert_eq!(t.session_machine("ses_demo").as_deref(), Some(HOME_MAC));
    assert_eq!(t.session_machine("ses_unknown"), None);
}

#[tokio::test]
async fn composer_waits_for_a_listing_in_progress() {
    let (transport, _) = setup_with_backend(Backend::default());
    crate::opencode_transport::tests::open(&transport).await;
    let navigation = transport.session_navigation.lock().await;
    let mut info = std::pin::pin!(transport.settled_focused_info("ses_demo"));
    assert!(futures_util::poll!(&mut info).is_pending());
    drop(navigation);
    assert_eq!(info.await.unwrap().id.as_str(), "ses_demo");
}
