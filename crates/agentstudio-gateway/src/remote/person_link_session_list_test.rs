use central_link_protocol::person_link_rpc::PersonSessionSummary;
use serde_json::json;

fn summary(index: usize, machine: &str, id: &str) -> PersonSessionSummary {
    serde_json::from_value(json!({
        "centralSessionId": format!("01938a3e-7c2d-7a11-8b22-33445566{index:04x}"),
        "readAddress": { "machineId": machine, "sessionId": id },
        "attachmentGeneration": index,
        "workspaceId": "01938a3e-7c2d-7a11-8b22-334455667755",
        "agentProgram": "claude", "title": format!("parser {index}"),
        "sessionState": "active", "registeredAt": "2026-12-10T00:00:00.000Z",
        "settledAt": null,
    }))
    .unwrap()
}

#[cfg(feature = "staged-authority")]
mod staged {
    use super::summary;
    use std::sync::{Arc, Mutex};

    use agentstudio_gateway_contract::session_contract::{EndpointRef, SessionRef};
    use agentstudio_gateway_contract::session_list_wire::TitleFilter;
    use agentstudio_link_quiche::ManualLinkClock;
    use agentstudio_link_wire::SessionRef as LinkSessionRef;
    use central_link_protocol::person_link_rpc::{
        ListPersonSessionsRpc, PersonSessionCursor, PersonSessionPage, PersonSessionSummary,
    };
    use central_link_protocol::{CentralCall, CentralLinkRpc, TypedCallResult};
    use fleet_rpc::Envelope;

    use super::super::PersonLinkSessionList;
    use crate::remote::central_person_link::LINK_SUBPROTOCOL;
    use crate::remote::central_person_link::tests::{
        AfterReply, FakePersonCentral, MACHINE, bounded,
    };
    use crate::remote::link_session_addresses::{LinkSessionAddresses, ReplaceableLinkSessions};

    const OTHER_MACHINE: &str = "01938a3e-7c2d-7a11-8b22-334455667742";

    fn target(id: &str) -> SessionRef {
        SessionRef {
            endpoint: EndpointRef {
                service_id: "01900000-0000-7000-8000-000000000050".into(),
                endpoint_id: "far-mac-0051".into(),
            },
            session_id: id.into(),
        }
    }

    fn page(sessions: Vec<PersonSessionSummary>, more: bool) -> PersonSessionPage {
        let next = more.then(|| {
            let last = sessions.last().unwrap();
            PersonSessionCursor {
                registered_at: last.registered_at.clone(),
                central_session_id: last.central_session_id.clone(),
            }
        });
        PersonSessionPage { sessions, next }
    }

    fn machine_routes() -> crate::session::gateway_scope::SessionRoutes {
        crate::session::gateway_scope::SessionRoutes {
            scope: crate::session::gateway_scope::GatewayScope::machine(
                target("one").endpoint.service_id,
                ["claude-local".into(), "other".into()].into(),
            )
            .unwrap(),
            session_endpoints: Default::default(),
        }
    }

    #[tokio::test]
    async fn empty_directory_lists_only_active_ticket_workspaces_before_any_session() {
        use crate::remote::central_person_link::tests::answers;
        let ticket = answers(10_000, None);
        let central = FakePersonCentral::start(
            Arc::new(move |call| match call {
                CentralCall::ListPersonSessions(request) => TypedCallResult::Answered {
                    reply: ListPersonSessionsRpc::reply(Envelope {
                        target: request.target.clone(),
                        body: page(vec![], false),
                    }),
                },
                other => ticket(other),
            }),
            Some(LINK_SUBPROTOCOL),
            AfterReply::KeepOpen,
        )
        .await;
        let clock = Arc::new(ManualLinkClock::at_unix_ms(1));
        let client = Arc::new(crate::desktop_central_transport::desktop_client(
            central.settings(),
            clock.clone(),
        ));
        let list = PersonLinkSessionList::new(
            client.clone(),
            ReplaceableLinkSessions::default(),
            machine_routes(),
            MACHINE.parse().unwrap(),
            clock.clone(),
        );
        bounded(
            "issue ticket",
            client.issue_machine_capability_ticket(MACHINE.parse().unwrap(), None),
        )
        .await
        .unwrap();
        use agentstudio_gateway_contract::session_list_wire::DirectoryRead;
        use agentstudio_gateway_core::remote::central_session_list::CentralSessionListSource;
        use tokio_util::sync::CancellationToken;
        let mut initial = Box::pin(list.initial_refresh());
        assert!(futures_util::poll!(&mut initial).is_pending());
        let cold = list
            .directory(DirectoryRead::Cached, CancellationToken::new())
            .await
            .unwrap();
        assert!(cold.partial);
        assert_eq!(cold.machines.unwrap()[0].machine_id, MACHINE);
        assert_eq!(
            cold.workspaces.unwrap()[0].workspace_id,
            "01938a3e-7c2d-7a11-8b22-334455667755"
        );
        bounded("initial walk", initial).await.unwrap();
        let reply = bounded(
            "empty list",
            list.directory(DirectoryRead::Cached, CancellationToken::new()),
        )
        .await
        .unwrap();
        assert!(reply.sessions.is_empty());
        let machines = reply.machines.unwrap();
        assert_eq!(machines.len(), 1);
        assert!(machines[0].this_mac);
        assert_eq!(machines[0].machine_id, MACHINE);
        assert_eq!(machines[0].endpoints.len(), 2);
        let workspaces = reply.workspaces.unwrap();
        assert_eq!(workspaces.len(), 1);
        assert_eq!(workspaces[0].machine_id.as_deref(), Some(MACHINE));
        assert_eq!(
            workspaces[0].workspace_id,
            "01938a3e-7c2d-7a11-8b22-334455667755"
        );
        clock.advance(std::time::Duration::from_secs(10));
        let expired = bounded("expired ticket", list.remote_peer().refresh(None))
            .await
            .unwrap();
        assert!(expired.workspaces.unwrap().is_empty());
        assert!(!expired.machines.unwrap()[0].this_mac);
    }

    #[test]
    fn staged_overrides_require_an_admitted_endpoint_and_attached_machine() {
        use crate::session::gateway_scope::SessionEndpointResolver;
        use central_link_protocol::person_link_rpc::PersonSessionState;
        let mut routes = machine_routes();
        let machine = MACHINE.parse().unwrap();
        let mut row = summary(1, MACHINE, "one");
        routes
            .session_endpoints
            .insert("one".into(), "unlisted".into());
        assert_eq!(
            routes.endpoint_for(&row, &machine).unwrap().endpoint_id,
            "claude-local"
        );
        routes
            .session_endpoints
            .insert("one".into(), "other".into());
        assert_eq!(
            routes.endpoint_for(&row, &machine).unwrap().endpoint_id,
            "other"
        );
        assert_eq!(
            routes.endpoint_for(&row, &OTHER_MACHINE.parse().unwrap()),
            None
        );
        row.session_state = PersonSessionState::Detached;
        assert_eq!(routes.endpoint_for(&row, &machine), None);
    }

    #[tokio::test]
    async fn first_page_waiting_for_the_dial_lock_uses_the_refresh_budget() {
        use crate::remote::central_person_link::tests::answers;
        use crate::remote::central_session_list::CentralListError;
        let central = FakePersonCentral::start(
            answers(0, None),
            Some(LINK_SUBPROTOCOL),
            AfterReply::KeepOpen,
        )
        .await;
        let clock = Arc::new(ManualLinkClock::at_unix_ms(1));
        let client = Arc::new(crate::desktop_central_transport::desktop_client(
            central.settings(),
            clock.clone(),
        ));
        let list = PersonLinkSessionList::new(
            client.clone(),
            ReplaceableLinkSessions::default(),
            machine_routes(),
            MACHINE.parse().unwrap(),
            clock.clone(),
        );
        let mut first = Box::pin(client.list_person_sessions(None));
        assert!(futures_util::poll!(&mut first).is_pending());
        let mut waiting = Box::pin(list.refresh(None));
        assert!(futures_util::poll!(&mut waiting).is_pending());
        clock.advance(std::time::Duration::from_millis(19_999));
        assert!(futures_util::poll!(&mut waiting).is_pending());
        clock.advance(std::time::Duration::from_millis(1));
        assert_eq!(
            bounded("queued refresh", waiting).await,
            Err(CentralListError::Unreachable(
                "session list refresh timed out".into()
            ))
        );
        drop(first);
    }

    #[tokio::test]
    async fn second_page_uses_remaining_budget_and_preserves_unseen_addresses() {
        use central_link_protocol::person_link_rpc::PersonSessionState;
        let clock = Arc::new(ManualLinkClock::at_unix_ms(1));
        let elapsed = clock.clone();
        let central = FakePersonCentral::start(
            Arc::new(move |call| {
                let CentralCall::ListPersonSessions(request) = call else {
                    panic!("expected a list")
                };
                let body = if request.body.after.is_none() {
                    elapsed.advance(std::time::Duration::from_secs(7));
                    let mut ended = summary(2, MACHINE, "history");
                    ended.session_state = PersonSessionState::Ended;
                    let mut detached = summary(3, MACHINE, "detached");
                    detached.session_state = PersonSessionState::Detached;
                    page(
                        vec![ended, detached, summary(4, OTHER_MACHINE, "elsewhere")],
                        true,
                    )
                } else {
                    elapsed.advance(std::time::Duration::from_secs(13));
                    page(vec![summary(5, MACHINE, "late")], false)
                };
                TypedCallResult::Answered {
                    reply: ListPersonSessionsRpc::reply(Envelope {
                        target: request.target.clone(),
                        body,
                    }),
                }
            }),
            Some(LINK_SUBPROTOCOL),
            AfterReply::KeepOpen,
        )
        .await;
        let client =
            crate::desktop_central_transport::desktop_client(central.settings(), clock.clone());
        let stale = LinkSessionRef {
            session_id: "stale".into(),
            history: 7,
        };
        let addresses = ReplaceableLinkSessions::new([(target("stale"), stale.clone())]);
        let list = PersonLinkSessionList::new(
            Arc::new(client),
            addresses.clone(),
            machine_routes(),
            MACHINE.parse().unwrap(),
            clock,
        );
        let reply = bounded("partial list", list.refresh(None)).await.unwrap();
        assert_eq!(central.calls().len(), 2);
        assert!(reply.partial);
        assert_eq!(
            reply
                .sessions
                .iter()
                .map(|row| row.session_id.as_str())
                .collect::<Vec<_>>(),
            ["history", "detached"]
        );
        let mut history = target("history");
        history.endpoint.endpoint_id = "claude-local".into();
        assert_eq!(reply.sessions[0].endpoint.as_ref(), Some(&history.endpoint));
        assert!(reply.sessions[1].endpoint.is_none());
        assert_eq!(addresses.link_session(&history).unwrap().history, 2);
        assert_eq!(addresses.link_session(&target("stale")), Some(stale));
        assert_eq!(addresses.readable_sessions().len(), 2);
        assert_eq!(serde_json::to_value(&reply).unwrap()["partial"], true);
    }

    async fn walk(
        pages: Vec<PersonSessionPage>,
        filter: Option<&str>,
    ) -> (Vec<String>, ReplaceableLinkSessions) {
        let expected = pages.len();
        let partial = pages.last().unwrap().next.is_some();
        let clock = Arc::new(ManualLinkClock::at_unix_ms(1_796_691_000_000));
        let mut cursors = vec![None];
        cursors.extend(pages.iter().map(|page| page.next.clone()));
        let replies = Mutex::new(pages.into_iter());
        let central = FakePersonCentral::start(
            Arc::new(move |call| {
                let CentralCall::ListPersonSessions(request) = call else {
                    panic!("unexpected call");
                };
                TypedCallResult::Answered {
                    reply: ListPersonSessionsRpc::reply(Envelope {
                        target: request.target.clone(),
                        body: replies
                            .lock()
                            .unwrap()
                            .next()
                            .expect("walk passed its boundary"),
                    }),
                }
            }),
            Some(LINK_SUBPROTOCOL),
            AfterReply::KeepOpen,
        )
        .await;
        let client =
            crate::desktop_central_transport::desktop_client(central.settings(), clock.clone());
        let addresses = ReplaceableLinkSessions::new([(
            target("stale"),
            LinkSessionRef {
                session_id: "stale".into(),
                history: 7,
            },
        )]);
        let list = PersonLinkSessionList::new(
            Arc::new(client),
            addresses.clone(),
            crate::session::gateway_scope::SessionRoutes {
                scope: crate::session::gateway_scope::GatewayScope::Endpoint(
                    target("stale").endpoint,
                ),
                session_endpoints: Default::default(),
            },
            MACHINE.parse().unwrap(),
            clock,
        );
        let title = filter.map(|value| TitleFilter::try_from(value.to_owned()).unwrap());

        let reply = bounded("session pages", list.refresh(title.as_ref()))
            .await
            .unwrap();

        assert_eq!(reply.partial, partial);
        let wire = serde_json::to_value(&reply).unwrap();
        assert_eq!(wire.get("partial").is_some(), partial);
        assert_eq!(
            serde_json::from_value::<
                agentstudio_gateway_contract::session_list_wire::SessionListReply,
            >(wire)
            .unwrap(),
            reply
        );
        let calls = central.calls();
        assert_eq!(calls.len(), expected);
        for (call, cursor) in calls.iter().zip(cursors) {
            let CentralCall::ListPersonSessions(request) = call else {
                panic!("unexpected call")
            };
            assert_eq!(request.body.after, cursor);
            assert_eq!(
                request
                    .body
                    .title_contains
                    .as_ref()
                    .map(|title| title.as_str()),
                filter
            );
        }
        for row in &reply.sessions {
            assert_eq!(row.endpoint, Some(target("a").endpoint));
            assert_eq!(
                row.workspace_id.as_deref(),
                Some("01938a3e-7c2d-7a11-8b22-334455667755")
            );
        }
        let ids = reply
            .sessions
            .into_iter()
            .map(|session| session.session_id)
            .collect();
        (ids, addresses)
    }

    /// Answers one page per list, whatever is asked for.
    async fn central_listing(pages: Vec<PersonSessionPage>) -> FakePersonCentral {
        let replies = Mutex::new(pages.into_iter());
        let answer = move |call: &CentralCall| {
            let CentralCall::ListPersonSessions(request) = call else {
                panic!("expected a list")
            };
            TypedCallResult::Answered {
                reply: ListPersonSessionsRpc::reply(Envelope {
                    target: request.target.clone(),
                    body: replies.lock().unwrap().next().expect("one page per list"),
                }),
            }
        };
        FakePersonCentral::start(
            Arc::new(answer),
            Some(LINK_SUBPROTOCOL),
            AfterReply::KeepOpen,
        )
        .await
    }

    #[tokio::test]
    async fn a_multi_machine_list_keeps_every_served_machine_and_labels_only_this_one() {
        use crate::session::gateway_scope::{GatewayScope, MachineScope, SessionRoutes};
        const UNKNOWN_MACHINE: &str = "01938a3e-7c2d-7a11-8b22-334455667743";
        const REMOTE_SERVICE: &str = "01900000-0000-7000-8000-000000000051";
        let session_on = |service_id: &str| SessionRef {
            endpoint: EndpointRef {
                service_id: service_id.into(),
                endpoint_id: "claude-local".into(),
            },
            session_id: "s1".into(),
        };
        let local = session_on(&target("s1").endpoint.service_id);
        let remote = session_on(REMOTE_SERVICE);
        let machines = [(MACHINE, &local), (OTHER_MACHINE, &remote)].map(|(machine, session)| {
            let scope = MachineScope {
                service_id: session.endpoint.service_id.clone(),
                endpoints: ["claude-local".into()].into(),
            };
            (machine.parse().unwrap(), scope)
        });
        let everywhere = [MACHINE, OTHER_MACHINE, UNKNOWN_MACHINE];
        let rows = everywhere
            .iter()
            .enumerate()
            .map(|(index, machine)| summary(index + 1, machine, "s1"))
            .collect();
        let central = central_listing(vec![
            page(rows, false),
            page(vec![summary(9, OTHER_MACHINE, "s1")], false),
        ])
        .await;
        let clock = Arc::new(ManualLinkClock::at_unix_ms(1));
        let client =
            crate::desktop_central_transport::desktop_client(central.settings(), clock.clone());
        let addresses = ReplaceableLinkSessions::default();
        let list = PersonLinkSessionList::new_multi_machine(
            Arc::new(client),
            addresses.clone(),
            SessionRoutes {
                scope: GatewayScope::multi_machine(machines.into()).unwrap(),
                session_endpoints: Default::default(),
            },
            MACHINE.parse().unwrap(),
            clock,
        );

        let reply = bounded("whole list", list.refresh(None)).await.unwrap();

        let rows: Vec<_> = reply
            .sessions
            .iter()
            .map(|row| {
                (
                    row.machine_id.as_str(),
                    row.machine_label.as_deref(),
                    row.endpoint.as_ref(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                (MACHINE, Some("this-mac"), Some(&local.endpoint)),
                (OTHER_MACHINE, None, Some(&remote.endpoint)),
            ]
        );
        let address = |session: &SessionRef| {
            let (machine, link) = addresses.machine_and_link_session(session).unwrap();
            (machine.to_string(), link.history)
        };
        assert_eq!(address(&local), (MACHINE.to_owned(), 1));
        assert_eq!(address(&remote), (OTHER_MACHINE.to_owned(), 2));

        // A filtered list names the remote "s1" alone.
        let filter = TitleFilter::try_from("parser".to_owned()).unwrap();
        bounded("filtered list", list.refresh(Some(&filter)))
            .await
            .unwrap();

        assert_eq!(address(&local), (MACHINE.to_owned(), 1));
        assert_eq!(address(&remote), (OTHER_MACHINE.to_owned(), 9));
    }

    #[tokio::test]
    async fn complete_walk_keeps_first_address_in_order_and_evicts_stale_targets() {
        let pages = vec![
            page(
                vec![summary(1, MACHINE, "a"), summary(2, MACHINE, "b")],
                true,
            ),
            page(
                vec![summary(3, MACHINE, "b"), summary(4, OTHER_MACHINE, "a")],
                true,
            ),
            page(vec![summary(5, MACHINE, "c")], false),
        ];
        let (ids, addresses) = walk(pages, None).await;
        assert_eq!(ids, ["a", "b", "c"]);
        assert_eq!(addresses.link_session(&target("b")).unwrap().history, 2);
        assert_eq!(addresses.link_session(&target("c")).unwrap().history, 5);
        assert!(addresses.link_session(&target("stale")).is_none());
    }

    #[tokio::test]
    async fn cursor_cycle_ends_a_partial_walk_without_eviction() {
        let first = page(vec![summary(1, MACHINE, "a")], true);
        let second = page(vec![summary(2, MACHINE, "b")], true);
        let mut third = page(vec![summary(3, MACHINE, "c")], true);
        third.next = first.next.clone();
        let (ids, addresses) = walk(vec![first, second, third], None).await;
        assert_eq!(ids, ["a", "b", "c"]);
        assert!(addresses.link_session(&target("stale")).is_some());
    }

    #[tokio::test]
    async fn thirty_two_pages_with_more_to_come_preserve_old_addresses() {
        let pages = (1..=32)
            .map(|i| page(vec![summary(i, MACHINE, &format!("s-{i}"))], true))
            .collect();
        let (ids, addresses) = walk(pages, None).await;
        assert_eq!(ids.len(), 32);
        assert_eq!(addresses.link_session(&target("s-32")).unwrap().history, 32);
        assert!(addresses.link_session(&target("stale")).is_some());
    }

    #[tokio::test]
    async fn title_filter_follows_every_page_and_preserves_unmatched_targets() {
        let pages = vec![
            page(vec![summary(1, MACHINE, "a")], true),
            page(vec![summary(2, MACHINE, "b")], false),
        ];
        let (ids, addresses) = walk(pages, Some("parser")).await;
        assert_eq!(ids, ["a", "b"]);
        assert!(addresses.link_session(&target("b")).is_some());
        assert!(addresses.link_session(&target("stale")).is_some());
    }

    #[path = "directory_budget_test.rs"]
    mod directory_budget;
}
