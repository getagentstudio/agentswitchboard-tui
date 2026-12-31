use super::*;
#[tokio::test]
async fn reconnect_and_picker_open_at_most_one_catchup_page() {
    use agentstudio_gateway_contract::session_list_wire::DirectoryRead;
    use agentstudio_gateway_core::remote::central_session_list::CentralSessionListSource;
    use tokio_util::sync::CancellationToken;
    let central = central_listing(vec![
        page(vec![summary(1, MACHINE, "first")], true),
        page(vec![summary(2, MACHINE, "tail")], false),
        page(vec![summary(3, MACHINE, "elsewhere")], true),
        page(vec![summary(4, MACHINE, "another")], true),
        page(vec![summary(5, MACHINE, "first")], true),
        page(vec![summary(6, MACHINE, "last")], false),
    ])
    .await;
    let clock = Arc::new(ManualLinkClock::at_unix_ms(1));
    let client = Arc::new(crate::desktop_central_transport::desktop_client(
        central.settings(),
        clock.clone(),
    ));
    let addresses = ReplaceableLinkSessions::default();
    let list = PersonLinkSessionList::new(
        client,
        addresses.clone(),
        machine_routes(),
        MACHINE.parse().unwrap(),
        clock,
    );
    let read = |mode| list.directory(mode, CancellationToken::new());
    let cold = read(DirectoryRead::Cached).await.unwrap();
    assert!(cold.partial && cold.sessions.is_empty());
    assert!(central.calls().is_empty());
    let (start, reply) = tokio::join!(list.initial_refresh(), read(DirectoryRead::AwaitInitial));
    start.unwrap();
    assert_eq!(reply.unwrap().sessions.len(), 2);
    assert_eq!(read(DirectoryRead::Cached).await.unwrap().sessions.len(), 2);
    assert_eq!(central.calls().len(), 2);
    for (expected, id) in [(3, "elsewhere"), (4, "another")] {
        let list = read(DirectoryRead::Catchup).await.unwrap();
        assert_eq!(central.calls().len(), expected);
        assert!(list.partial);
        assert_eq!(list.sessions[0].session_id, id);
        assert!(list.sessions.iter().any(|s| s.session_id == "tail"));
    }
    let verified = read(DirectoryRead::Membership).await.unwrap();
    assert!(!verified.partial);
    assert_eq!(central.calls().len(), 6);
    assert_eq!(
        verified
            .sessions
            .iter()
            .map(|s| s.session_id.as_str())
            .collect::<Vec<_>>(),
        ["first", "last"]
    );
}
