use super::*;
use agentstudio_gateway_contract::session_list_wire::DirectoryRead;
use agentstudio_gateway_core::remote::central_session_list::CentralSessionListSource;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn warm_catchup_walks_new_pages_until_overlap_and_preserves_older_tail() {
    use DirectoryRead::*;
    let central = central_listing(vec![
        // Initial 2-page complete walk.
        page(
            vec![
                summary(1, MACHINE, "known-1"),
                summary(2, MACHINE, "known-2"),
            ],
            true,
        ),
        page(vec![summary(3, MACHINE, "known-tail")], false),
        // Catch-up: 2 full pages of new chats, overlap on Page 3, Pages 4-5 untouched.
        page(
            vec![summary(10, MACHINE, "new-1"), summary(11, MACHINE, "new-2")],
            true,
        ),
        page(
            vec![summary(12, MACHINE, "new-3"), summary(13, MACHINE, "new-4")],
            true,
        ),
        page(
            vec![
                summary(14, MACHINE, "new-5"),
                summary(1, MACHINE, "known-1"),
            ],
            true,
        ),
        page(vec![summary(2, MACHINE, "known-2")], true),
        page(vec![summary(3, MACHINE, "known-tail")], false),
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
    let initial = read(AwaitInitial).await.unwrap();
    assert!(!initial.partial);
    assert_eq!(central.calls().len(), 2);

    let updated = read(Catchup).await.unwrap();
    assert_eq!(
        central.calls().len(),
        5,
        "catch-up must fetch only Pages 1-3"
    );
    assert!(!updated.partial, "catch-up must keep complete coverage");
    let cached = read(Cached).await.unwrap();
    assert!(!cached.partial);
    assert_eq!(cached, updated);
    let ids: Vec<&str> = updated
        .sessions
        .iter()
        .map(|s| s.session_id.as_str())
        .collect();
    for expected in [
        "new-1",
        "new-2",
        "new-3",
        "new-4",
        "new-5",
        "known-1",
        "known-2",
        "known-tail",
    ] {
        assert!(ids.contains(&expected), "missing {expected} in {ids:?}");
        let session = updated
            .sessions
            .iter()
            .find(|s| s.session_id == expected)
            .unwrap();
        let target = SessionRef {
            endpoint: session.endpoint.clone().unwrap(),
            session_id: expected.into(),
        };
        assert!(
            addresses.link_session(&target).is_some(),
            "missing address for {expected}"
        );
    }
}

#[tokio::test]
async fn catchup_ignores_overlap_from_unkept_machines() {
    use DirectoryRead::*;
    let central = central_listing(vec![
        page(vec![summary(1, MACHINE, "known-1")], false),
        page(
            vec![
                summary(10, MACHINE, "new-1"),
                summary(20, OTHER_MACHINE, "foreign-known"),
                summary(21, OTHER_MACHINE, "known-1"),
            ],
            true,
        ),
        page(
            vec![
                summary(11, MACHINE, "new-2"),
                summary(1, MACHINE, "known-1"),
            ],
            true,
        ),
        page(vec![summary(99, MACHINE, "unwalked")], false),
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
    let initial = read(AwaitInitial).await.unwrap();
    assert!(!initial.partial);
    // Seed a foreign machine address in the shared table so overlap must filter by keeps_machine.
    addresses.upsert_created(
        SessionRef {
            endpoint: EndpointRef {
                service_id: "01900000-0000-7000-8000-000000000099".into(),
                endpoint_id: "claude-local".into(),
            },
            session_id: "foreign-known".into(),
        },
        OTHER_MACHINE.parse().unwrap(),
        None,
    );

    let updated = read(Catchup).await.unwrap();
    assert_eq!(
        central.calls().len(),
        3,
        "foreign overlap must not stop Page 1"
    );
    let ids: Vec<&str> = updated
        .sessions
        .iter()
        .map(|s| s.session_id.as_str())
        .collect();
    assert!(ids.contains(&"new-1"), "{ids:?}");
    assert!(ids.contains(&"new-2"), "{ids:?}");
    assert!(ids.contains(&"known-1"), "{ids:?}");
    assert!(!ids.contains(&"unwalked"), "{ids:?}");
}

#[tokio::test]
async fn empty_warm_complete_cache_catchup_walks_all_new_pages_to_end() {
    use DirectoryRead::*;
    let (central, list) = scripted_directory(vec![
        Ok(page(vec![], false)),
        Ok(page(vec![summary(1, MACHINE, "new-1")], true)),
        Ok(page(vec![summary(2, MACHINE, "new-2")], true)),
        Ok(page(vec![summary(3, MACHINE, "new-3")], false)),
    ])
    .await;
    let read = |mode| list.directory(mode, CancellationToken::new());
    let empty = read(AwaitInitial).await.unwrap();
    assert!(!empty.partial && empty.sessions.is_empty());

    let updated = read(Catchup).await.unwrap();
    assert_eq!(central.calls().len(), 4);
    assert!(!updated.partial);
    assert_eq!(
        updated
            .sessions
            .iter()
            .map(|s| s.session_id.as_str())
            .collect::<Vec<_>>(),
        ["new-1", "new-2", "new-3"]
    );
}

#[tokio::test]
async fn multi_page_catchup_stops_on_repeated_cursor_and_refresh_budget() {
    use DirectoryRead::*;
    use agentstudio_gateway_core::remote::person_link_session_list::SESSION_LIST_REFRESH_BUDGET;

    let first_new = page(vec![summary(10, MACHINE, "new-1")], true);
    let mut second_new = page(vec![summary(11, MACHINE, "new-2")], true);
    second_new.next = first_new.next.clone();
    let (central, list) = scripted_directory(vec![
        Ok(page(vec![summary(1, MACHINE, "known-1")], false)),
        Ok(first_new),
        Ok(second_new),
        Ok(page(vec![summary(12, MACHINE, "unwalked")], false)),
    ])
    .await;
    let read = |mode| list.directory(mode, CancellationToken::new());
    assert!(!read(AwaitInitial).await.unwrap().partial);
    let updated = read(Catchup).await.unwrap();
    assert_eq!(
        central.calls().len(),
        3,
        "repeated cursor must stop catch-up"
    );
    let ids: Vec<&str> = updated
        .sessions
        .iter()
        .map(|s| s.session_id.as_str())
        .collect();
    assert_eq!(ids, ["new-1", "new-2", "known-1"]);

    // Now prove SESSION_LIST_REFRESH_BUDGET bounds a slow multi-page catch-up using ManualLinkClock.
    let clock = Arc::new(ManualLinkClock::at_unix_ms(1));
    let call_clock = clock.clone();
    let call_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count_ref = call_count.clone();
    let central = FakePersonCentral::start(
        Arc::new(move |call| {
            let CentralCall::ListPersonSessions(request) = call else {
                panic!("unexpected RPC")
            };
            let n = count_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            match n {
                0 => TypedCallResult::Answered {
                    reply: ListPersonSessionsRpc::reply(Envelope {
                        target: request.target.clone(),
                        body: page(vec![summary(1, MACHINE, "known-1")], false),
                    }),
                },
                1 => TypedCallResult::Answered {
                    reply: ListPersonSessionsRpc::reply(Envelope {
                        target: request.target.clone(),
                        body: page(vec![summary(10, MACHINE, "new-1")], true),
                    }),
                },
                2 => {
                    call_clock.advance(SESSION_LIST_REFRESH_BUDGET);
                    TypedCallResult::Answered {
                        reply: ListPersonSessionsRpc::reply(Envelope {
                            target: request.target.clone(),
                            body: page(vec![summary(11, MACHINE, "new-2")], true),
                        }),
                    }
                }
                _ => panic!("catch-up must stop after refresh budget expires"),
            }
        }),
        Some(LINK_SUBPROTOCOL),
        AfterReply::KeepOpen,
    )
    .await;
    let client = Arc::new(crate::desktop_central_transport::desktop_client(
        central.settings(),
        clock.clone(),
    ));
    let list = PersonLinkSessionList::new(
        client,
        Default::default(),
        machine_routes(),
        MACHINE.parse().unwrap(),
        clock,
    );
    assert!(
        !list
            .directory(AwaitInitial, CancellationToken::new())
            .await
            .unwrap()
            .partial
    );
    let timed = list
        .directory(Catchup, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(central.calls().len(), 3);
    let ids: Vec<&str> = timed
        .sessions
        .iter()
        .map(|s| s.session_id.as_str())
        .collect();
    assert!(
        ids.contains(&"new-1") && ids.contains(&"known-1"),
        "{ids:?}"
    );
}
