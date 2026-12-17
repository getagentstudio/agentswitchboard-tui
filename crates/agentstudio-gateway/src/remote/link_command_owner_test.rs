//! The owner against a link that only records what it is told: the upward slots and the slot
//! kept for a stop (R49), and what a repeated command id sends (R42).

use std::sync::Mutex as StdMutex;

use agentstudio_gateway_contract::session_command_wire::SessionCommandOutcome;
use agentstudio_link_quiche::ManualLinkClock;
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
    let owner = LinkCommandOwner::start(
        Arc::new(move |command| record.lock().unwrap().push(command)),
        Arc::new(ManualLinkClock::at_unix_ms(1_800_000_000_000)),
        Some(ConnectionNumber(1)),
    );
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
    let owner = LinkCommandOwner::start(
        Arc::new(move |command| record.lock().unwrap().push(command)),
        Arc::new(ManualLinkClock::at_unix_ms(0)),
        None,
    );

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
