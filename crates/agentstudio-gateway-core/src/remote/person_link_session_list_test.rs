use central_link_protocol::person_link_rpc::PersonSessionSummary;
use serde_json::json;

pub(crate) fn summary(index: usize, machine: &str, id: &str) -> PersonSessionSummary {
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

#[test]
fn machine_list_resolves_the_admitted_harness_without_staged_authority() {
    use crate::session::gateway_scope::{GatewayScope, SessionRoutes};
    let routes = SessionRoutes {
        scope: GatewayScope::machine(
            "01900000-0000-7000-8000-000000000050".into(),
            ["claude-local".into()].into(),
        )
        .unwrap(),
    };
    let row = super::PersonLinkSessionList::<crate::remote::person_link_settings::PersonLinkUrl>::listed_session(
        &routes,
        &"01938a3e-7c2d-7a11-8b22-334455667741".parse().unwrap(),
        &summary(1, "01938a3e-7c2d-7a11-8b22-334455667741", "a"),
    );
    assert_eq!(row.session_id, "a");
    assert_eq!(row.machine_label.as_deref(), Some("this-mac"));
    assert_eq!(row.session_state.as_deref(), Some("active"));
    assert_eq!(row.registered_at_ms, Some(1_796_860_800_000));
    assert_eq!(row.endpoint.unwrap().endpoint_id, "claude-local");
    assert_eq!(
        row.workspace_id.as_deref(),
        Some("01938a3e-7c2d-7a11-8b22-334455667755")
    );
}

#[tokio::test]
async fn ended_history_is_readable_and_a_router_refusal_is_preserved() {
    use crate::manual_clock_test::ManualLinkClock;
    use crate::ports::task_spawner::tests::TestSpawner;
    use crate::remote::{
        link_page_calls::tests::{carried, fixture},
        link_session_addresses::{LinkSessionAddresses, ReplaceableLinkSessions},
        link_session_source::LinkSessionSource,
        person_link_settings::PersonLinkUrl,
    };
    use crate::session::{
        gateway_scope::{GatewayScope, SessionRoutes},
        session_source::{
            DrivingCall, SessionSource, SourcePageOutcome, SourcePageRequest, SourcePageSelector,
        },
    };
    use agentstudio_gateway_contract::{
        session_command_wire::{CommandRefusalCause, SessionCommandOutcome},
        session_contract::SessionRef,
    };
    use agentstudio_link_core::{GatewayCommand, GatewayOutput};
    use agentstudio_link_wire::{CommandReply, CommandWireOutcome, ConnectionNumber, RouterReply};
    use central_link_protocol::person_link_rpc::PersonSessionState;
    use std::sync::Arc;
    use tokio_util::sync::CancellationToken;

    let routes = SessionRoutes {
        scope: GatewayScope::machine(
            "01900000-0000-7000-8000-000000000050".into(),
            ["claude-local".into()].into(),
        )
        .unwrap(),
    };
    let mut ended = summary(2, "01938a3e-7c2d-7a11-8b22-334455667741", "native/thread");
    ended.session_state = PersonSessionState::Ended;
    let machine = ended.read_address.machine_id.clone();
    let row =
        super::PersonLinkSessionList::<PersonLinkUrl>::listed_session(&routes, &machine, &ended);
    assert_eq!(row.session_state.as_deref(), Some("ended"));
    let target = SessionRef {
        endpoint: row.endpoint.unwrap(),
        session_id: row.session_id,
    };
    let addresses = Arc::new(ReplaceableLinkSessions::default());
    addresses.replace_from_summaries(&routes, &machine, &[ended.clone()], true);
    let attachment = addresses.link_session(&target).unwrap();
    assert_eq!(attachment.history, 2);

    let (send, receive) = tokio::sync::mpsc::unbounded_channel();
    let outputs = futures_util::stream::unfold(receive, |mut rx| async move {
        rx.recv().await.map(|output| (output, rx))
    });
    let commands = Arc::new(move |command| {
        let output = match command {
            GatewayCommand::RequestPage(request) => {
                assert_eq!(request.session, attachment);
                GatewayOutput::PagePublished {
                    connection: ConnectionNumber(1),
                    request: request.request_id,
                    page: carried(&fixture("newest-page")),
                }
            }
            GatewayCommand::SendCommandCall { connection, call } => {
                assert_eq!(call.session, attachment);
                GatewayOutput::CommandReply {
                    connection,
                    reply: CommandReply {
                        request_id: call.request_id,
                        outcome: CommandWireOutcome::Answered(
                            RouterReply::new(br#"{"kind":"refused"}"#.to_vec()).unwrap(),
                        ),
                    },
                }
            }
            GatewayCommand::RetireCommandCall { .. } => return,
            other => panic!("unexpected command {other:?}"),
        };
        send.send(output).unwrap();
    });
    let source = LinkSessionSource::<TestSpawner>::new(commands, outputs, addresses.clone())
        .with_command_driving(
            Arc::new(ManualLinkClock::at_unix_ms(1_800_000_000_000)),
            Some(ConnectionNumber(1)),
        );
    let request = SourcePageRequest {
        target: target.clone(),
        selector: SourcePageSelector::Newest,
        item_limit: 20,
        max_bytes: 400 * 1024,
    };
    let page = source
        .read_page(request, CancellationToken::new())
        .await
        .unwrap();
    let SourcePageOutcome::Page(page) = page else {
        panic!("expected transcript")
    };
    assert_eq!(page.items.len(), 1);
    let prompt = json!({
        "requestId": "01936b2e-1a2b-7c3d-8e4f-000000000001",
        "expiresAtMs": 1_800_000_060_000_u64,
        "action": {"kind": "queuePrompt", "parts": [{"kind": "text", "text": "example"}], "settings": {}}
    });
    let result = source
        .drive(DrivingCall::Submit {
            target: target.clone(),
            request: prompt.as_object().unwrap().clone(),
        })
        .await
        .unwrap();
    assert_eq!(
        result.outcome,
        SessionCommandOutcome::Refused {
            reason: CommandRefusalCause::NotAdmitted
        }
    );
    assert_eq!(result.router_reply, Some(json!({"kind":"refused"})));

    let mut detached = ended;
    detached.session_state = PersonSessionState::Detached;
    addresses.replace_from_summaries(&routes, &machine, &[detached], false);
    assert_eq!(addresses.link_session(&target), None);
}

#[test]
fn registration_time_is_unsigned_utc_millis_including_leap_days() {
    for (raw, expected) in [
        ("1969-12-31T23:59:59.999Z", None),
        ("1970-01-01T00:00:00.000Z", Some(0)),
        ("2000-03-01T00:00:00.123Z", Some(951_868_800_123)),
        ("2100-03-01T00:00:00.000Z", Some(4_107_542_400_000)),
    ] {
        let time = fleet_identity_protocol::SessionTime::try_from(raw.to_string()).unwrap();
        assert_eq!(super::registration_millis(&time), expected);
    }
}
