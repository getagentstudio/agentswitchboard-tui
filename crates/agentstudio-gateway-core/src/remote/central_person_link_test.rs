//! Exercise actual typed Person-Link frames on an already connected, scripted socket.
use super::budget_tests::{History, MACHINE, target};
use super::*;
use crate::manual_clock_test::ManualLinkClock;
use crate::remote::{
    link_session_addresses::ReplaceableLinkSessions,
    person_link_session_list::{PersonLinkSessionList, tests::summary},
};
use crate::session::gateway_scope::{GatewayScope, SessionRoutes};
use central_link_protocol::person_link_rpc::ListOrganizationWorkspacesRpc;
use futures_util::{FutureExt, future::BoxFuture};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

const FIRST: &str = "01938a3e-7c2d-7a11-8b22-3344556655a1";
const SECOND: &str = "01938a3e-7c2d-7a11-8b22-334455666a04";

#[derive(Clone, Copy)]
enum Directory {
    Pages,
    Missing,
    RepeatedCursor,
    Refused,
    Stalled,
}

struct DirectorySocket {
    response: Option<String>,
    directory: Directory,
    calls: Arc<AtomicUsize>,
}

impl CentralTextSocket for DirectorySocket {
    fn send_text(&mut self, text: String) -> BoxFuture<'_, Result<(), CentralSocketError>> {
        Box::pin(async move {
            let LinkFrame::Data(DataFrame::CallCentral {
                correlation_id,
                request,
            }) = decode_text(&text, FrameDirection::ToCentral).unwrap()
            else {
                panic!("expected Central request")
            };
            let result = match *request {
                CentralCall::ListPersonSessions(call) => TypedCallResult::Answered {
                    reply: ListPersonSessionsRpc::reply(Envelope {
                        target: call.target,
                        body: PersonSessionPage {
                            sessions: vec![summary(1, MACHINE, "seen")],
                            next: None,
                        },
                    }),
                },
                CentralCall::ListOrganizationWorkspaces(call) => {
                    let page = self.calls.fetch_add(1, Ordering::SeqCst);
                    assert_ne!(
                        call.body.operation_id.to_string(),
                        String::from(correlation_id.clone())
                    );
                    match self.directory {
                        Directory::Stalled => return Ok(()),
                        Directory::Refused => TypedCallResult::Refused {
                            reason: LinkCallRefusal::CentralFault,
                        },
                        Directory::Missing | Directory::RepeatedCursor => {
                            let next = matches!(self.directory, Directory::RepeatedCursor)
                                .then_some(FIRST);
                            let body =
                                serde_json::from_value(json!({"workspaces":[], "next":next}))
                                    .unwrap();
                            TypedCallResult::Answered {
                                reply: ListOrganizationWorkspacesRpc::reply(Envelope {
                                    target: call.target,
                                    body,
                                }),
                            }
                        }
                        Directory::Pages => {
                            let (id, name, next) = match page {
                                0 => (FIRST, "Switchboard", Some(FIRST)),
                                1 => (SECOND, "Sunstack Workflows", None),
                                _ => panic!("cached names were fetched again"),
                            };
                            assert_eq!(
                                call.body.after.map(|id| id.to_string()),
                                (page == 1).then(|| FIRST.to_owned())
                            );
                            let body = serde_json::from_value(json!({"workspaces":[
                                {"workspace":{"workspaceId":id,"name":name,"description":"Example","state":"active"},
                                "callerMembership":"activeOperator"}],"next":next})).unwrap();
                            TypedCallResult::Answered {
                                reply: ListOrganizationWorkspacesRpc::reply(Envelope {
                                    target: call.target,
                                    body,
                                }),
                            }
                        }
                    }
                }
                _ => panic!("unexpected call"),
            };
            self.response = Some(
                encode_text(
                    &LinkFrame::Data(DataFrame::CentralCallReply {
                        correlation_id,
                        result: Box::new(result),
                    }),
                    FrameDirection::ToRouter,
                )
                .unwrap(),
            );
            Ok(())
        })
    }

    fn recv_text(&mut self) -> BoxFuture<'_, Result<String, CentralSocketError>> {
        match self.response.take() {
            Some(frame) => Box::pin(async move { Ok(frame) }),
            None => Box::pin(std::future::pending()),
        }
    }
}

#[tokio::test]
async fn granted_workspace_names_are_paged_cached_and_optional() {
    for directory in [
        Directory::Missing,
        Directory::Pages,
        Directory::Refused,
        Directory::RepeatedCursor,
        Directory::Stalled,
    ] {
        let mut client = History::with_approval_pages(Default::default()).client;
        let clock = Arc::new(ManualLinkClock::at_unix_ms(client.clock.now_unix_ms()));
        Arc::get_mut(&mut client).unwrap().clock = clock.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let socket = DirectorySocket {
            response: None,
            directory,
            calls: calls.clone(),
        };
        client.dial.lock().await.socket = Some((Box::new(socket), client.clock.now()));
        let machine: workspace_ids::MachineId = MACHINE.parse().unwrap();
        client.grants.lock().unwrap().insert(
            machine.clone(),
            WorkspaceGrant {
                expires_at_ms: client.clock.now_unix_ms() + 60_000,
                ids: vec![FIRST.parse().unwrap(), SECOND.parse().unwrap()],
            },
        );
        let routes = SessionRoutes {
            scope: GatewayScope::machine(
                target("seen").endpoint.service_id,
                ["claude-local".to_owned()].into(),
            )
            .unwrap(),
        };
        let list = PersonLinkSessionList::new(
            client.clone(),
            ReplaceableLinkSessions::default(),
            routes,
            machine,
            clock.clone(),
        );
        let mut read = std::pin::pin!(list.refresh(None));
        if matches!(directory, Directory::Stalled) {
            assert!(futures_util::poll!(&mut read).is_pending());
            clock.advance(crate::remote::person_link_session_list::SESSION_LIST_REFRESH_BUDGET);
        }
        let reply = read.now_or_never().expect("unbounded lookup").unwrap();
        assert_eq!(reply.sessions[0].session_id, "seen");
        assert!(!reply.partial);
        let rows = reply.workspaces.unwrap();
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .all(|r| r.machine_id.as_deref() == Some(MACHINE))
        );
        if matches!(directory, Directory::Pages) {
            assert_eq!(rows[0].name.as_deref(), Some("Switchboard"));
            assert_eq!(rows[1].name.as_deref(), Some("Sunstack Workflows"));
        } else {
            assert!(rows.iter().all(|r| r.name.is_none()));
        }
        if matches!(directory, Directory::Stalled) {
            client.dial.lock().await.socket = Some((
                Box::new(DirectorySocket {
                    response: None,
                    directory: Directory::Refused,
                    calls: calls.clone(),
                }),
                client.clock.now(),
            ));
        }
        assert_eq!(list.refresh(None).await.unwrap().workspaces.unwrap(), rows);
        let expected = match directory {
            Directory::Missing => 1,
            Directory::RepeatedCursor => 4,
            Directory::Pages | Directory::Refused | Directory::Stalled => 2,
        };
        assert_eq!(calls.load(Ordering::SeqCst), expected);
    }
}
