//! The driving tools over the link source with a scripted daemon: an inline prompt and a stop,
//! a prompt over the inline bound sent in pieces cut on its characters (R50), the call bound
//! giving a prompt's text back and the status question that settles it (A17, R44, R43), and a
//! lost connection whose command is never sent again while the next one asks what happened
//! (R42).

use agentstudio_link_wire::wire_limits::{COMMAND_INLINE_MAX_BYTES, STAGE_PIECE_MAX_BYTES};

use super::*;

#[tokio::test]
async fn an_inline_prompt_and_a_stop_each_go_up_once_and_come_back_on_record() {
    let mut rig = link_rig().await;
    let socket = rig.running.socket.clone();
    let prompting = tokio::spawn(call(
        socket.clone(),
        "session_command_submit",
        submit(prompt(1, "autoPrompt", "hello")),
    ));

    let (connection, sent) = rig.next_call().await;
    rig.answer(
        connection,
        &sent,
        json!({ "kind": "answered", "ending": { "kind": "received", "eventNumber": 42 } }),
    );
    let (status, prompted) = prompting.await.unwrap();
    let stopping = tokio::spawn(call(socket, "session_command_interrupt", submit(stop(2))));
    let (stop_connection, stop_call) = rig.next_call().await;
    rig.answer(
        stop_connection,
        &stop_call,
        json!({ "kind": "answered", "ending": { "kind": "stopRequested", "eventNumber": 43, "turnId": "turn-1" } }),
    );
    let (_, stopped) = stopping.await.unwrap();

    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    assert_eq!(connection, ConnectionNumber(1));
    assert_eq!(sent.kind, CommandCallKind::Submit);
    assert_eq!(LinkRig::arguments(&sent), prompt(1, "autoPrompt", "hello"));
    assert_eq!(
        prompted["outcome"],
        json!({ "kind": "onRecord", "receipt": 42 })
    );
    assert_eq!(prompted["routerReply"]["ending"]["eventNumber"], 42);
    assert_eq!(stop_call.kind, CommandCallKind::Interrupt);
    assert_eq!(
        stopped["outcome"],
        json!({ "kind": "onRecord", "receipt": 43 })
    );
    assert!(rig.sent.try_recv().is_err(), "each went up once");
    rig.running.shut().await;
}

/// A prompt over the inline bound, of two-byte characters with a three-byte one straddling the
/// first 16 KiB cut, goes up as begin, pieces of whole text in order, and finalize; the pieces
/// rebuild the prompt exactly and match the length and hash the begin named.
#[tokio::test]
async fn a_prompt_over_the_inline_bound_goes_up_in_whole_text_pieces_and_is_admitted() {
    let mut rig = link_rig().await;
    let mut text = "a".repeat(STAGE_PIECE_MAX_BYTES - 1);
    text.push('€');
    text.push_str(&"é".repeat(COMMAND_INLINE_MAX_BYTES / 2));
    let submitting = tokio::spawn(call(
        rig.running.socket.clone(),
        "session_command_submit",
        submit(prompt(1, "queuePrompt", &text)),
    ));

    let (connection, begin) = rig.next_call().await;
    let manifest = LinkRig::arguments(&begin);
    rig.answer(
        connection,
        &begin,
        json!({ "kind": "staging", "stageId": "stage-1", "expiresAtMs": UNIX_MS + 60_000, "receivedBytes": 0 }),
    );
    let mut rebuilt = String::new();
    let mut pieces = Vec::new();
    let finalize = loop {
        match rig.next_upward().await {
            Upward::Piece(connection, piece) => {
                let text = std::str::from_utf8(piece.payload.as_bytes()).expect("whole text");
                rebuilt.push_str(text);
                pieces.push((piece.stage_seq, piece.payload.len()));
                rig.answer_request(
                    connection,
                    piece.request_id,
                    json!({ "kind": "staging", "stageId": "stage-1", "expiresAtMs": UNIX_MS + 60_000, "receivedBytes": rebuilt.len() }),
                );
            }
            Upward::Call(connection, call) => break (connection, call),
        }
    };
    rig.answer(
        finalize.0,
        &finalize.1,
        json!({ "kind": "answered", "ending": { "kind": "queued", "eventNumber": 77, "order": 1, "version": 1 } }),
    );
    let (_, submitted) = submitting.await.unwrap();

    assert_eq!(begin.kind, CommandCallKind::StageBegin);
    assert_eq!(manifest["encodedLen"], text.len());
    assert_eq!(manifest["verb"], json!({ "kind": "queue" }));
    assert_eq!(manifest["requestId"], command_id(1));
    assert_eq!(rebuilt, text, "the pieces rebuild the prompt exactly");
    assert_eq!(
        pieces[0],
        (0, STAGE_PIECE_MAX_BYTES - 1),
        "the cut stepped back off '€'"
    );
    assert!(pieces.iter().all(|(_, len)| *len <= STAGE_PIECE_MAX_BYTES));
    assert!(
        pieces
            .iter()
            .enumerate()
            .all(|(index, (seq, _))| *seq as usize == index)
    );
    assert_eq!(finalize.1.kind, CommandCallKind::StageFinalize);
    assert_eq!(
        LinkRig::arguments(&finalize.1),
        json!({ "stageId": "stage-1" })
    );
    assert_eq!(
        submitted["outcome"],
        json!({ "kind": "onRecord", "receipt": 77 })
    );
    rig.running.shut().await;
}

/// A prompt whose call is unanswered at the 10 second bound comes back unknown with its text
/// for the composer (A17, R44); the status question then goes up, never the prompt again, and
/// its answer settles it (R43).
#[tokio::test]
async fn the_call_bound_gives_the_text_back_and_the_status_question_settles_the_prompt() {
    let mut rig = link_rig().await;
    let socket = rig.running.socket.clone();
    let submitting = tokio::spawn(call(
        socket.clone(),
        "session_command_submit",
        submit(prompt(1, "queuePrompt", "keep me")),
    ));
    let (_, sent) = rig.next_call().await;

    rig.clock.advance(Duration::from_secs(10));
    let (_, at_bound) = submitting.await.unwrap();
    let asking = tokio::spawn(call(
        socket,
        "session_command_status",
        json!({ "target": fixture_target(), "commandId": command_id(1) }),
    ));
    let (connection, question) = rig.next_call().await;
    rig.answer(
        connection,
        &question,
        json!({ "kind": "answered", "outcome": { "kind": "notAdmitted", "requestId": command_id(1), "routerRunId": "run", "confirmedThrough": 9 } }),
    );
    let (_, asked) = asking.await.unwrap();

    assert_eq!(sent.kind, CommandCallKind::Submit);
    assert_eq!(
        at_bound["outcome"],
        json!({ "kind": "unknown", "cause": "callBoundPassed" })
    );
    assert_eq!(at_bound["returnedText"], "keep me");
    assert_eq!(question.kind, CommandCallKind::Status);
    assert_eq!(
        LinkRig::arguments(&question),
        json!({ "requestId": command_id(1) })
    );
    assert_eq!(asked["outcome"], json!({ "kind": "notAdmitted" }));
    assert_eq!(asked["returnedText"], "keep me");
    assert!(
        rig.sent.try_recv().is_err(),
        "the prompt was never sent again"
    );
    rig.running.shut().await;
}

/// A 3 MiB prompt, an eighth of it quotes the answer escapes twice, still comes back whole at
/// the call bound (A17, R44): the answer carries the text as content and as that content's JSON
/// text, and the driving tools' response bound holds both.
#[tokio::test]
async fn a_3_mib_prompt_of_quotes_comes_back_whole_at_the_call_bound() {
    let mut rig = link_rig().await;
    let text: String = (0..3 * 1024 * 1024)
        .map(|index| if index % 8 == 0 { '"' } else { 'q' })
        .collect();
    let submitting = tokio::spawn(call(
        rig.running.socket.clone(),
        "session_command_submit",
        submit(prompt(1, "queuePrompt", &text)),
    ));
    let (_, begin) = rig.next_call().await;

    rig.clock.advance(Duration::from_secs(10));
    let (status, at_bound) = submitting.await.unwrap();

    assert_eq!(begin.kind, CommandCallKind::StageBegin);
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    assert_eq!(
        at_bound["outcome"],
        json!({ "kind": "unknown", "cause": "callBoundPassed" })
    );
    assert_eq!(at_bound["returnedText"].as_str(), Some(text.as_str()));
    rig.running.shut().await;
}

/// A command whose connection is lost before its answer is never sent again: the next
/// connection admitting reads asks what happened, and that answer settles the waiting call.
#[tokio::test]
async fn a_lost_connection_never_resends_and_the_next_one_asks_what_happened() {
    let mut rig = link_rig().await;
    let renaming = tokio::spawn(call(
        rig.running.socket.clone(),
        "session_command_submit",
        submit(
            json!({ "requestId": command_id(1), "action": { "kind": "renameSession", "title": "dunlin" } }),
        ),
    ));
    let (first, sent) = rig.next_call().await;

    rig.outputs
        .send(GatewayOutput::ConnectionLost { connection: first })
        .unwrap();
    rig.outputs
        .send(GatewayOutput::WorkspaceTicketAccepted {
            connection: ConnectionNumber(2),
            grant_generation: 1,
        })
        .unwrap();
    let (second, question) = rig.next_call().await;
    rig.answer(
        second,
        &question,
        json!({ "kind": "answered", "outcome": { "kind": "onRecord", "eventNumber": 5, "standing": "ended" } }),
    );
    let (_, renamed) = renaming.await.unwrap();

    assert_eq!(
        (first, sent.kind),
        (ConnectionNumber(1), CommandCallKind::Submit)
    );
    assert_eq!(
        (second, question.kind),
        (ConnectionNumber(2), CommandCallKind::Status)
    );
    assert_eq!(
        renamed["outcome"],
        json!({ "kind": "onRecord", "receipt": 5 })
    );
    assert!(
        rig.sent.try_recv().is_err(),
        "the rename was never sent again"
    );
    rig.running.shut().await;
}
