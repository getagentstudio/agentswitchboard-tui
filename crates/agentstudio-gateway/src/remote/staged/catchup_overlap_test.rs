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
    // Seed a Central-confirmed foreign machine anchor in the shared table so overlap must filter by keeps_machine.
    let mut multi_machines = std::collections::BTreeMap::new();
    multi_machines.insert(
        MACHINE.parse().unwrap(),
        crate::session::gateway_scope::MachineScope {
            service_id: target("one").endpoint.service_id,
            endpoints: ["claude-local".into()].into(),
        },
    );
    multi_machines.insert(
        OTHER_MACHINE.parse().unwrap(),
        crate::session::gateway_scope::MachineScope {
            service_id: "01900000-0000-7000-8000-000000000099".into(),
            endpoints: ["claude-local".into()].into(),
        },
    );
    let multi_routes = crate::session::gateway_scope::SessionRoutes {
        scope: crate::session::gateway_scope::GatewayScope::multi_machine(multi_machines).unwrap(),
        session_endpoints: Default::default(),
    };
    addresses.replace_from_routed_machines(
        &multi_routes,
        &[
            summary(1, MACHINE, "known-1"),
            summary(20, OTHER_MACHINE, "foreign-known"),
        ],
        true,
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
    assert!(
        updated.partial,
        "repeated-cursor truncated catch-up must report partial=true"
    );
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
    assert!(
        timed.partial,
        "budget-truncated catch-up must report partial=true"
    );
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

#[tokio::test]
async fn local_creation_on_page_one_does_not_stop_catchup_before_page_two() {
    use DirectoryRead::*;
    let central = central_listing(vec![
        // Initial 2-page complete walk: [old_anchor, old_tail].
        page(vec![summary(1, MACHINE, "old_anchor")], true),
        page(vec![summary(2, MACHINE, "old_tail")], false),
        // Catch-up #1: Page 1 has locally created + forked chats + new_p1; Page 2 bridges to old_anchor.
        page(
            vec![
                summary(10, MACHINE, "local_created"),
                summary(11, MACHINE, "local_fork"),
                summary(12, MACHINE, "new_p1"),
            ],
            true,
        ),
        page(
            vec![
                summary(13, MACHINE, "missed_p2"),
                summary(1, MACHINE, "old_anchor"),
            ],
            true,
        ),
        // Catch-up #2: Page 1 overlaps now-confirmed local_created -> stops in 1 call.
        page(
            vec![
                summary(14, MACHINE, "newest_after_bridge"),
                summary(10, MACHINE, "local_created"),
            ],
            true,
        ),
        page(
            vec![summary(15, MACHINE, "unreachable_after_bridge")],
            false,
        ),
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

    let old_anchor_row = initial
        .sessions
        .iter()
        .find(|s| s.session_id == "old_anchor")
        .unwrap();
    let anchor_endpoint = old_anchor_row.endpoint.clone().unwrap();
    let old_anchor_target = SessionRef {
        endpoint: anchor_endpoint.clone(),
        session_id: "old_anchor".into(),
    };
    addresses.upsert_created(
        SessionRef {
            endpoint: anchor_endpoint,
            session_id: "local_created".into(),
        },
        MACHINE.parse().unwrap(),
        None,
    );
    addresses.record_ending(
        &old_anchor_target,
        &serde_json::json!({"kind":"forked","child":{"sessionId":"local_fork"}}),
        123,
    );

    let updated = read(Catchup).await.unwrap();
    assert_eq!(
        central.calls().len(),
        4,
        "local creations/forks on Page 1 must not stop catch-up before Page 2 bridges"
    );
    assert!(!updated.partial);
    let cached = read(Cached).await.unwrap();
    assert!(!cached.partial);
    assert_eq!(cached, updated);
    let ids: Vec<&str> = updated
        .sessions
        .iter()
        .map(|s| s.session_id.as_str())
        .collect();
    for expected in [
        "local_created",
        "local_fork",
        "new_p1",
        "missed_p2",
        "old_anchor",
        "old_tail",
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

    // Now that Catch-up #1 bridged, local_created is Central-confirmed and stops Catch-up #2 in 1 call.
    let second = read(Catchup).await.unwrap();
    assert_eq!(
        central.calls().len(),
        5,
        "bridged local_created should now anchor Catch-up #2 in 1 call"
    );
    let second_ids: Vec<&str> = second
        .sessions
        .iter()
        .map(|s| s.session_id.as_str())
        .collect();
    assert!(
        second_ids.contains(&"newest_after_bridge"),
        "{second_ids:?}"
    );
    assert!(
        !second_ids.contains(&"unreachable_after_bridge"),
        "{second_ids:?}"
    );
}

#[tokio::test]
async fn truncated_catchup_does_not_advance_anchor_and_next_catchup_bridges_gap() {
    use DirectoryRead::*;
    let p1 = page(vec![summary(10, MACHINE, "new_p1")], true);
    let mut p1_loop = page(vec![summary(11, MACHINE, "new_p1_b")], true);
    p1_loop.next = p1.next.clone();
    let (central, list) = scripted_directory(vec![
        // Initial complete walk: [old_anchor].
        Ok(page(vec![summary(1, MACHINE, "old_anchor")], false)),
        // Catch-up #1: repeated cursor truncates BEFORE reaching old_anchor.
        Ok(p1),
        Ok(p1_loop),
        // Catch-up #2: Page 1 has new_p1 again (must NOT stop!), Page 2 bridges to old_anchor.
        Ok(page(vec![summary(10, MACHINE, "new_p1")], true)),
        Ok(page(
            vec![
                summary(12, MACHINE, "missed_p2"),
                summary(1, MACHINE, "old_anchor"),
            ],
            true,
        )),
        Ok(page(vec![summary(99, MACHINE, "unwalked_tail")], false)),
    ])
    .await;
    let read = |mode| list.directory(mode, CancellationToken::new());
    assert!(!read(AwaitInitial).await.unwrap().partial);
    assert_eq!(central.calls().len(), 1);

    let truncated = read(Catchup).await.unwrap();
    assert_eq!(central.calls().len(), 3);
    assert!(
        truncated.partial,
        "truncated catch-up must report partial=true"
    );

    let bridged = read(Catchup).await.unwrap();
    assert!(
        !bridged.partial,
        "subsequent catch-up that bridges must report partial=false"
    );
    assert_eq!(
        central.calls().len(),
        5,
        "truncated catch-up must not poison anchors; next catch-up must walk Pages 1-2 to bridge"
    );
    let ids: Vec<&str> = bridged
        .sessions
        .iter()
        .map(|s| s.session_id.as_str())
        .collect();
    assert!(ids.contains(&"new_p1"), "{ids:?}");
    assert!(ids.contains(&"missed_p2"), "{ids:?}");
    assert!(ids.contains(&"old_anchor"), "{ids:?}");
    assert!(!ids.contains(&"unwalked_tail"), "{ids:?}");
}

#[tokio::test]
async fn page_two_error_preserves_page_one_and_reports_partial() {
    use DirectoryRead::*;
    let (central, list) = scripted_directory(vec![
        Ok(page(vec![summary(1, MACHINE, "old")], false)),
        // Catch-up #1: Page 1 succeeds with ["wanted", "n1"], Page 2 fails.
        Ok(page(
            vec![summary(10, MACHINE, "wanted"), summary(11, MACHINE, "n1")],
            true,
        )),
        Err(LinkCallRefusal::CentralFault),
        // Catch-up #2: must still walk past "wanted"/"n1" (anchors unchanged) to reach "old".
        Ok(page(
            vec![summary(10, MACHINE, "wanted"), summary(11, MACHINE, "n1")],
            true,
        )),
        Ok(page(
            vec![
                summary(12, MACHINE, "missed_p2"),
                summary(1, MACHINE, "old"),
            ],
            true,
        )),
        Ok(page(vec![summary(99, MACHINE, "unwalked")], false)),
    ])
    .await;
    let read = |mode| list.directory(mode, CancellationToken::new());
    assert!(!read(AwaitInitial).await.unwrap().partial);
    assert_eq!(central.calls().len(), 1);

    let first = read(Catchup).await.unwrap();
    assert_eq!(central.calls().len(), 3);
    assert!(
        first.partial,
        "page-2 errored catch-up must report partial=true"
    );
    let first_ids: Vec<&str> = first
        .sessions
        .iter()
        .map(|s| s.session_id.as_str())
        .collect();
    assert!(
        first_ids.contains(&"wanted") && first_ids.contains(&"n1") && first_ids.contains(&"old"),
        "page 1 rows must be preserved on page 2 error: {first_ids:?}"
    );
    let cached = read(Cached).await.unwrap();
    assert!(
        cached.sessions.iter().any(|s| s.session_id == "wanted"),
        "cached directory must keep preserved page 1 rows"
    );

    let second = read(Catchup).await.unwrap();
    assert!(!second.partial);
    assert_eq!(
        central.calls().len(),
        5,
        "page-2 error must not advance anchors; next catch-up must bridge to old"
    );
    let second_ids: Vec<&str> = second
        .sessions
        .iter()
        .map(|s| s.session_id.as_str())
        .collect();
    assert!(second_ids.contains(&"wanted"), "{second_ids:?}");
    assert!(second_ids.contains(&"missed_p2"), "{second_ids:?}");
    assert!(second_ids.contains(&"old"), "{second_ids:?}");
    assert!(!second_ids.contains(&"unwalked"), "{second_ids:?}");
}
