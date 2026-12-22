//! The owner against a link that only records what it is told: the upward slots and the slot
//! kept for a stop (R49), and what a repeated command id sends (R42).

use std::sync::Mutex as StdMutex;

use crate::manual_clock_test::ManualLinkClock;
use agentstudio_gateway_contract::session_command_wire::SessionCommandOutcome;
use agentstudio_link_wire::{CommandCallKind, CommandReply, CommandWireOutcome, RouterReply};
use serde_json::json;

use super::*;
use crate::session::command_requests::read_command_request;

fn link_session() -> LinkSessionRef {
    LinkSessionRef {
        session_id: "native/thread".to_owned(),
        history: 2,
    }
}

fn command_id(n: u16) -> String {
    format!("01936b2e-1a2b-7c3d-8e4f-{n:012x}")
}

fn rename(n: u16, title: &str) -> Map<String, Value> {
    json!({ "requestId": command_id(n), "action": { "kind": "renameSession", "title": title } })
        .as_object()
        .cloned()
        .unwrap()
}

fn stop(n: u16) -> Map<String, Value> {
    json!({ "requestId": command_id(n), "action": { "kind": "interruptTurn", "targetTurnId": "t" } })
        .as_object()
        .cloned()
        .unwrap()
}

/// An owner on connection 1 whose link records every command it is told.
fn owner() -> (Arc<LinkCommandOwner>, Arc<StdMutex<Vec<GatewayCommand>>>) {
    let sent = Arc::new(StdMutex::new(Vec::new()));
    let record = Arc::clone(&sent);
    let owner = LinkCommandOwner::new(
        Arc::new(move |command| record.lock().unwrap().push(command)),
        Arc::new(ManualLinkClock::at_unix_ms(1_800_000_000_000)),
        Some(ConnectionNumber(1)),
    )
    .start(&crate::ports::task_spawner::tests::TestSpawner);
    (owner, sent)
}

fn submit(owner: &LinkCommandOwner, request: &Map<String, Value>) -> watch::Receiver<CommandView> {
    let read = read_command_request(request).unwrap();
    owner.submit(link_session(), read, request, DrivingTool::Command)
}

fn sent_kinds(sent: &StdMutex<Vec<GatewayCommand>>) -> Vec<CommandCallKind> {
    sent.lock()
        .unwrap()
        .iter()
        .map(|command| match command {
            GatewayCommand::SendCommandCall { call, .. } => call.kind,
            other => panic!("only command calls: {other:?}"),
        })
        .collect()
}

#[tokio::test]
async fn the_last_upward_slot_waits_for_a_stop_which_takes_it_ahead_of_a_waiting_command() {
    let (owner, sent) = owner();

    for n in 1..=4 {
        submit(&owner, &rename(n, "title"));
    }
    let before_stop = sent_kinds(&sent);
    let stopped = submit(&owner, &stop(9));

    assert_eq!(
        before_stop,
        vec![CommandCallKind::Submit; UPWARD_STREAM_SLOTS - 1],
        "the last slot is kept for rank 1"
    );
    assert_eq!(sent_kinds(&sent).last(), Some(&CommandCallKind::Interrupt));
    assert_eq!(sent_kinds(&sent).len(), UPWARD_STREAM_SLOTS);
    assert_eq!(stopped.borrow().outcome, SessionCommandOutcome::InFlight);
}

#[tokio::test]
async fn the_same_id_sends_nothing_more_and_with_another_request_is_not_taken() {
    let (owner, sent) = owner();
    let first = submit(&owner, &rename(1, "first"));

    let repeat = submit(&owner, &rename(1, "first"));
    let conflicting = submit(&owner, &rename(1, "other"));

    assert_eq!(
        sent_kinds(&sent),
        vec![CommandCallKind::Submit],
        "sent once"
    );
    assert_eq!(repeat.borrow().outcome, first.borrow().outcome);
    assert_eq!(
        conflicting.borrow().outcome,
        SessionCommandOutcome::NotTaken {
            reason: CommandNotTakenReason::ConflictingContent
        }
    );
}

#[tokio::test]
async fn nothing_is_sent_while_no_connection_admits_reads_and_the_command_waits() {
    let sent = Arc::new(StdMutex::new(Vec::new()));
    let record = Arc::clone(&sent);
    let owner = LinkCommandOwner::new(
        Arc::new(move |command| record.lock().unwrap().push(command)),
        Arc::new(ManualLinkClock::at_unix_ms(0)),
        None,
    )
    .start(&crate::ports::task_spawner::tests::TestSpawner);

    let waiting = submit(&owner, &rename(1, "title"));
    let before = sent_kinds(&sent);
    owner.on_output(&GatewayOutput::WorkspaceTicketAccepted {
        connection: ConnectionNumber(3),
        grant_generation: 1,
    });

    assert!(before.is_empty());
    assert_eq!(waiting.borrow().outcome, SessionCommandOutcome::InFlight);
    match sent.lock().unwrap().as_slice() {
        [GatewayCommand::SendCommandCall { connection, .. }] => {
            assert_eq!(*connection, ConnectionNumber(3));
        }
        other => panic!("one call on connection 3: {other:?}"),
    }
}

fn structured_request(payload: &str) -> Map<String, Value> {
    json!({"requestId":command_id(20),"action":{"kind":"autoPrompt","parts":[
        {"kind":"text","text":payload},{"kind":"fileRef","path":"src/main.rs"}
    ],"settings":{"mode":"code"}}})
    .as_object()
    .unwrap()
    .clone()
}

#[test]
fn prompt_admission_charges_each_retained_buffer_once() {
    for (len, structured) in [(12, false), (384 * 1024, false), (384 * 1024, true)] {
        let text = "x".repeat(len);
        let mut request = structured_request(&text);
        if !structured {
            request["action"]["parts"] = json!([{"kind":"text","text":text}]);
        }
        let parsed = read_command_request(&request).unwrap();
        let DrivingKind::Prompt(prompt) = &parsed.kind else {
            panic!()
        };
        let staged = parsed.inline_arguments.len() > COMMAND_INLINE_MAX_BYTES;
        let charge = if staged {
            stage_manifest(&request, prompt).len()
                + prompt.staged_body.content().len()
                + if structured { text.len() } else { 0 }
        } else {
            parsed.inline_arguments.len() + text.len()
        };
        let owner = LinkCommandOwner::new(
            Arc::new(|_| panic!("no link")),
            Arc::new(ManualLinkClock::at_unix_ms(0)),
            None,
        )
        .with_structured_staging(true);
        // Model the bytes already reserved by other requests. Reject before taking this id.
        owner.lock().held_bytes = HELD_COMMAND_BYTES - charge + 1;
        assert_eq!(
            submit(&owner, &request).borrow().outcome,
            SessionCommandOutcome::NotTaken {
                reason: CommandNotTakenReason::NoRoom
            }
        );
        assert!(owner.lock().held.is_empty());
        owner.lock().held_bytes -= 1;
        let _waiting = submit(&owner, &request);
        let state = owner.lock();
        let held = state.held.get(&CommandId(parsed.command_id)).unwrap();
        assert_eq!(state.held_bytes, HELD_COMMAND_BYTES);
        assert_eq!(held.bytes(), charge);
        assert_eq!(held.prompt_text.as_deref(), Some(text.as_str()));
        assert_eq!(held.staged.is_some(), staged);
        if let Some((_, body)) = &held.staged {
            assert_eq!(
                Arc::ptr_eq(held.prompt_text.as_ref().unwrap(), body),
                !structured
            );
        }
    }
}

#[tokio::test]
async fn default_owner_rejects_inline_and_large_structured_parts_before_sending() {
    let (owner, sent) = owner();
    assert!(!owner.supports_structured_staging());
    for text in ["short".to_owned(), "x".repeat(384 * 1024)] {
        let answer = submit(&owner, &structured_request(&text));
        assert_eq!(
            answer.borrow().outcome,
            SessionCommandOutcome::NotTaken {
                reason: CommandNotTakenReason::BadRequest
            }
        );
        assert!(sent.lock().unwrap().is_empty());
    }
}

fn answer(owner: &LinkCommandOwner, request_id: RequestId, reply: Value) {
    owner.on_output(&GatewayOutput::CommandReply {
        connection: ConnectionNumber(1),
        reply: CommandReply {
            request_id,
            outcome: CommandWireOutcome::Answered(
                RouterReply::new(reply.to_string().into_bytes()).unwrap(),
            ),
        },
    });
}

#[tokio::test]
async fn structured_parts_round_trip_through_begin_utf8_pieces_and_finalize() {
    let sent = Arc::new(StdMutex::new(VecDeque::new()));
    let record = sent.clone();
    let owner = LinkCommandOwner::new(
        Arc::new(move |command| record.lock().unwrap().push_back(command)),
        Arc::new(ManualLinkClock::at_unix_ms(1_800_000_000_000)),
        Some(ConnectionNumber(1)),
    )
    .with_structured_staging(true)
    .start(&crate::ports::task_spawner::tests::TestSpawner);
    let next = || sent.lock().unwrap().pop_front().unwrap();
    assert!(owner.supports_structured_staging());
    let request = structured_request(&"€".repeat(140_000));
    let expected = request["action"]["parts"].to_string();
    let waiting = submit(&owner, &request);
    let GatewayCommand::SendCommandCall { call, .. } = next() else {
        panic!("missing stage begin")
    };
    assert_eq!(call.kind, CommandCallKind::StageBegin);
    let manifest: Value = serde_json::from_slice(call.arguments.as_bytes()).unwrap();
    assert_eq!(
        manifest["mediaType"],
        "application/vnd.switchboard.prompt+json"
    );
    assert_eq!(manifest["isText"], false);
    assert_eq!(manifest["name"], "prompt-parts.json");
    assert_eq!(manifest["settings"], json!({"mode":"code"}));
    assert_eq!(manifest["encodedLen"], expected.len());
    let staging = json!({"kind":"staging","stageId":"stage-1","expiresAtMs":1_800_000_060_000_u64});
    answer(&owner, call.request_id, staging.clone());
    let mut received = String::new();
    let mut count = 0;
    while received.len() < expected.len() {
        let GatewayCommand::SendCommandPiece { piece, .. } = next() else {
            panic!("missing piece")
        };
        assert_eq!(piece.stage_id, "stage-1");
        assert_eq!(piece.stage_seq, count);
        let text = std::str::from_utf8(piece.payload.as_bytes()).unwrap();
        assert!((1..=16384).contains(&text.len()));
        received.push_str(text);
        count += 1;
        answer(&owner, piece.request_id, staging.clone());
    }
    assert!(count > 24);
    assert_eq!(received, expected);
    assert_eq!(
        manifest["sha256Hex"],
        crate::session::command_requests::sha256_hex(received.as_bytes())
    );
    let GatewayCommand::SendCommandCall { call, .. } = next() else {
        panic!("missing finalize")
    };
    assert_eq!(call.kind, CommandCallKind::StageFinalize);
    assert_eq!(
        serde_json::from_slice::<Value>(call.arguments.as_bytes()).unwrap(),
        json!({"stageId":"stage-1"})
    );
    answer(
        &owner,
        call.request_id,
        json!({"kind":"answered","ending":{"kind":"received","eventNumber":42}}),
    );
    assert_eq!(
        waiting.borrow().outcome,
        SessionCommandOutcome::OnRecord { receipt: 42 }
    );
    assert!(sent.lock().unwrap().is_empty());
}
