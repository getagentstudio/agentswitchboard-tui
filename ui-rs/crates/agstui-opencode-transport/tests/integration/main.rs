//! Exercise both public adapters with a framed socket and an HTTP peer.
#![cfg(unix)]
#[cfg(test)]
mod relay_fixture;
mod store_paging;

use agentstudio_gateway_contract::{
    observation_records::SessionObservation, session_focus_wire::SessionFocusArguments,
};
use agstui_driving_core::{BackendError, GatewayBackendPort};
use futures_util::StreamExt;
use relay_fixture::{Fixture, target};
use serde_json::json;

const COMMAND_ID: &str = "00000000-0000-7000-8000-000000000001";

fn rejection(message: &str) -> BackendError {
    BackendError::Transport {
        message: message.into(),
    }
}

#[tokio::test]
async fn rejects_reply_for_another_command() {
    use agentstudio_gateway_contract::session_command_wire::SessionCommandStatusArguments;

    let fixture = Fixture::with_reply_edit(|result| {
        result["commandId"] = json!("00000000-0000-7000-8000-000000000002");
    })
    .await;
    let reply = fixture
        .backend
        .command_status(SessionCommandStatusArguments {
            target: target("ses_one"),
            command_id: COMMAND_ID.into(),
        })
        .await;
    assert_eq!(reply, Err(rejection("command id mismatch")));
    fixture.shutdown().await;
}

#[tokio::test]
async fn rejects_page_for_another_session() {
    use agentstudio_gateway_contract::session_read_wire::{PageSelector, ReadPageArguments};

    let fixture = Fixture::with_reply_edit(|result| {
        result["target"] = json!(target("ses_two"));
    })
    .await;
    let reply = fixture
        .backend
        .read_page(ReadPageArguments {
            target: target("ses_one"),
            selector: PageSelector::Newest,
            message_limit: 100,
            max_bytes: 409600,
        })
        .await;
    assert_eq!(reply, Err(rejection("page target mismatch")));
    fixture.shutdown().await;
}

#[tokio::test]
async fn rejects_daemon_owned_fields_before_opening_a_stream() {
    use agentstudio_gateway_contract::session_command_wire::{
        SessionBodyRangeArguments, SessionCommandArguments,
    };
    use agstui_opencode_transport::{Fd3GatewayBackend, Fd3HttpClient, Fd3MuxClient};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, duplex};

    let (io, mut peer) = duplex(4096);
    let (mux, driver) = Fd3MuxClient::new(io);
    let backend = Fd3GatewayBackend::new(Arc::new(Fd3HttpClient::new(mux)));
    let task = tokio::spawn(driver);
    let check = async {
        for (field, value) in [
            ("address", json!({"sessionId":"other"})),
            ("readVersion", json!(1)),
        ] {
            let command = |action| SessionCommandArguments {
                target: target("ses_one"),
                request: serde_json::from_value(json!({
                    "requestId":COMMAND_ID, "action":action, (field):value
                }))
                .unwrap(),
            };
            let prompt =
                command(json!({"kind":"autoPrompt","parts":[{"kind":"text","text":"hello"}]}));
            let interrupt = command(json!({"kind":"interruptTurn","targetTurnId":"turn-a"}));
            let range = SessionBodyRangeArguments {
                target: target("ses_one"),
                command_id: COMMAND_ID.into(),
                request: serde_json::from_value(json!({"start":10,(field):value})).unwrap(),
            };
            let denied = Err(rejection("daemon-owned command field"));
            assert_eq!(
                backend.submit_command(prompt).await,
                denied,
                "submit {field}"
            );
            assert_eq!(
                backend.interrupt_command(interrupt).await,
                denied,
                "interrupt {field}"
            );
            assert_eq!(
                backend.read_body_range(range).await,
                denied,
                "range {field}"
            );
        }
    };
    tokio::select! {
        () = check => {}
        byte = peer.read_u8() => panic!("daemon-owned field reached the relay: {byte:?}"),
    }
    drop(backend);
    task.await.unwrap().unwrap();
    assert_eq!(peer.read(&mut [0]).await.unwrap(), 0);
}

#[tokio::test]
async fn rejects_invalid_command_and_observation_ids() {
    use agentstudio_gateway_contract::session_command_wire::SessionCommandStatusArguments;
    let fixture = Fixture::start().await;
    let invalid = fixture
        .backend
        .command_status(SessionCommandStatusArguments {
            target: target("ses_one"),
            command_id: "not-a-uuid".into(),
        })
        .await;
    assert_eq!(invalid, Err(rejection("invalid command id")));
    assert_eq!(
        fixture.backend.observe(target("")).await.err(),
        Some(rejection("invalid observation target"))
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn multiplexed_loopback_cancels_only_the_live_observation() {
    let mut fixture = Fixture::start().await;
    let backend = &fixture.backend;
    let session = target("ses_one");
    let (events, list, focus) = tokio::join!(
        backend.observe(session.clone()),
        backend.list_sessions(Default::default()),
        backend.focus_session(SessionFocusArguments {
            target: session,
            switch_number: 9
        })
    );
    assert!(list.unwrap().partial);
    assert_eq!(focus.unwrap().current_switch_number, 9);
    let mut stream = events.unwrap();
    let SessionObservation::History {
        cursor: history,
        record,
    } = stream.next().await.unwrap().unwrap()
    else {
        panic!("expected history before the nonzero snapshot cut");
    };
    assert_eq!(history.epoch, 9);
    assert_eq!(history.sequence, 9_007_199_254_740_993);
    assert_eq!(record.sequence, history.sequence);
    assert!(matches!(stream.next().await.unwrap().unwrap(),
        SessionObservation::SnapshotEnd(cursor) if cursor == history));
    let SessionObservation::Live { cursor, record } = stream.next().await.unwrap().unwrap() else {
        panic!("expected live item after snapshot cut");
    };
    assert_eq!(cursor.epoch, history.epoch);
    assert_eq!(cursor.sequence, 9_007_199_254_740_994);
    assert_eq!(record.sequence, cursor.sequence);
    drop(stream);
    assert_eq!(
        fixture.cancelled.recv().await,
        Some("events_observe".into())
    );
    assert_eq!(
        backend
            .list_sessions(Default::default())
            .await
            .unwrap()
            .sessions
            .len(),
        2
    );
    fixture.shutdown().await;
}
#[tokio::test]
async fn page_reply_preserves_raw_router_items() {
    use agentstudio_gateway_contract::session_read_wire::{
        PageSelector, ReadPageArguments, ReadPageReply,
    };
    let fixture = Fixture::start().await;
    let reply = fixture
        .backend
        .read_page(ReadPageArguments {
            target: target("ses_one"),
            selector: PageSelector::Newest,
            message_limit: 100,
            max_bytes: 409600,
        })
        .await
        .unwrap();
    let ReadPageReply::Ok { page, .. } = reply else {
        panic!("expected a page")
    };
    assert_eq!(page.messages.len(), 100);
    assert!(page.messages[0].items[0].as_str().contains("row 4901"));
    fixture.shutdown().await;
}
#[tokio::test]
async fn every_driving_tool_uses_its_gateway_contract() {
    use agentstudio_gateway_contract::{
        local_approval_wire::{
            ApprovalDecideArguments, ApprovalDecideReply, GatewayApprovalAnswer,
            SessionApprovalsArguments, SessionApprovalsReply,
        },
        session_command_wire::{
            SessionBodyRangeArguments, SessionCommandArguments, SessionCommandOutcome,
            SessionCommandStatusArguments,
        },
        session_commands_ext_wire::{
            SessionCapabilitiesArguments, SessionCreateRefusalReason, SessionCreateReply,
        },
        session_read_wire::{SearchArguments, SearchReply, SearchScope},
    };
    let fixture = Fixture::with_reply_edit(|reply| {
        if reply.get("agentProgram").is_some() {
            *reply = json!({"kind":"unavailable","reason":"storeUnavailable"});
        }
    })
    .await;
    let backend = &fixture.backend;
    let target = target("ses_one");
    let uuid = COMMAND_ID;
    let search = SearchArguments {
        scope: SearchScope::Workspace {
            endpoint: target.endpoint.clone(),
        },
        words: "needle".to_owned().try_into().unwrap(),
        limit: 20,
    };
    assert_eq!(
        backend.search(search).await.unwrap(),
        SearchReply::Ok {
            hits: vec![],
            truncated: true
        }
    );
    let args = |action| SessionCommandArguments {
        target: target.clone(),
        request: serde_json::from_value(json!({"requestId":uuid,"action":action})).unwrap(),
    };
    let prompt = backend
        .submit_command(args(
            json!({"kind":"autoPrompt","parts":[{"kind":"text","text":"hello"}]}),
        ))
        .await
        .unwrap();
    let stop = backend
        .interrupt_command(args(json!({"kind":"interruptTurn","targetTurnId":"t"})))
        .await
        .unwrap();
    for result in [prompt, stop] {
        assert_eq!(result.command_id, uuid);
        assert_eq!(
            result.outcome,
            SessionCommandOutcome::OnRecord {
                receipt: 9007199254740993
            }
        );
    }
    let status = backend
        .command_status(SessionCommandStatusArguments {
            command_id: uuid.into(),
            target: target.clone(),
        })
        .await
        .unwrap();
    assert_eq!(status.outcome, SessionCommandOutcome::UnknownCommand);
    let range = backend
        .read_body_range(SessionBodyRangeArguments {
            command_id: uuid.into(),
            target: target.clone(),
            request: serde_json::from_value(json!({"start":10})).unwrap(),
        })
        .await
        .unwrap();
    assert_eq!(range.outcome, SessionCommandOutcome::Read);
    assert_eq!(
        backend
            .list_approvals(SessionApprovalsArguments {
                target: target.clone()
            })
            .await
            .unwrap(),
        SessionApprovalsReply::Unavailable {
            reason: "offline".into()
        }
    );
    let decision = ApprovalDecideArguments {
        target: target.clone(),
        request_id: "req".into(),
        operation_id: uuid.into(),
        answer: GatewayApprovalAnswer::Approval { option_id: 7 },
    };
    assert_eq!(
        backend.decide_approval(decision).await.unwrap(),
        ApprovalDecideReply::SavedDecision {}
    );
    let create=serde_json::from_value(json!({"operationId":uuid,"targetMachineId":uuid,"endpoint":target.endpoint,"agentProgram":"codex","workingDirectory":"/","access":"workspaceWrite","mode":"default","workRoots":[],"delegate":false})).unwrap();
    assert_eq!(
        backend.create_session(create).await.unwrap(),
        SessionCreateReply::Refused {
            reason: SessionCreateRefusalReason::MachineOffline,
            detail: "offline".into()
        }
    );
    assert_eq!(
        backend
            .session_capabilities(SessionCapabilitiesArguments { target })
            .await
            .unwrap(),
        Err("offline".into())
    );
    fixture.shutdown().await;
}
