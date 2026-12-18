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

#[cfg(not(feature = "staged-authority"))]
#[test]
fn machine_list_has_no_guessed_endpoint_without_staged_authority() {
    use crate::session::gateway_scope::{GatewayScope, SessionRoutes};
    let routes = SessionRoutes {
        scope: GatewayScope::machine(
            "01900000-0000-7000-8000-000000000050".into(),
            ["claude-local".into()].into(),
        )
        .unwrap(),
    };
    let row = super::PersonLinkSessionList::listed_session(
        &routes,
        &summary(1, "01938a3e-7c2d-7a11-8b22-334455667741", "a"),
    );
    assert_eq!(row.session_id, "a");
    assert_eq!(row.endpoint, None);
    assert_eq!(
        row.workspace_id.as_deref(),
        Some("01938a3e-7c2d-7a11-8b22-334455667755")
    );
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
    use crate::remote::central_person_link::tests::{
        AfterReply, FakePersonCentral, MACHINE, bounded,
    };
    use crate::remote::central_person_link::{CentralPersonLinkClient, LINK_SUBPROTOCOL};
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

    async fn walk(
        pages: Vec<PersonSessionPage>,
        filter: Option<&str>,
    ) -> (Vec<String>, ReplaceableLinkSessions) {
        let expected = pages.len();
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
        let client = CentralPersonLinkClient::new(
            central.settings(),
            Arc::new(ManualLinkClock::at_unix_ms(1_796_691_000_000)),
        );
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
        );
        let title = filter.map(|value| TitleFilter::try_from(value.to_owned()).unwrap());

        let reply = bounded("session pages", list.refresh(title.as_ref()))
            .await
            .unwrap();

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
}
