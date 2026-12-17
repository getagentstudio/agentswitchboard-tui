//! The driving tools over the link source with a scripted daemon: an inline prompt and a stop,
//! a prompt over the inline bound sent in pieces cut on its characters (R50), the call bound
//! giving a prompt's text back and the status question that settles it (A17, R44, R43), and a
//! lost connection whose command is never sent again while the next one asks what happened
//! (R42).

use agentstudio_link_wire::wire_limits::{COMMAND_INLINE_MAX_BYTES, STAGE_PIECE_MAX_BYTES};

use super::*;

/// Answers a staged prompt's begin and every piece as the Router would, until the next call that
/// is not a piece: the begin, the text the pieces rebuild, each piece's number and length, and
/// that call (the finalize) with its connection.
async fn stage_to_finalize(
    rig: &mut LinkRig,
) -> (
    CommandCall,
    String,
    Vec<(u32, usize)>,
    (ConnectionNumber, CommandCall),
) {
    let (connection, begin) = rig.next_call().await;
    rig.answer(
        connection,
        &begin,
        json!({ "kind": "staging", "stageId": "stage-1", "expiresAtMs": UNIX_MS + 60_000, "receivedBytes": 0 }),
    );
    let mut rebuilt = String::new();
    let mut pieces = Vec::new();
    loop {
        match rig.next_upward().await {
            Upward::Piece(connection, piece) => {
                let text = std::str::from_utf8(piece.payload.as_bytes()).unwrap();
                rebuilt.push_str(text);
                pieces.push((piece.stage_seq, piece.payload.len()));
                rig.answer_request(
                    connection,
                    piece.request_id,
                    json!({ "kind": "staging", "stageId": "stage-1", "expiresAtMs": UNIX_MS + 60_000, "receivedBytes": rebuilt.len() }),
                );
            }
            Upward::Call(connection, call) => return (begin, rebuilt, pieces, (connection, call)),
        }
    }
}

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

    let (begin, rebuilt, pieces, finalize) = stage_to_finalize(&mut rig).await;
    let manifest = LinkRig::arguments(&begin);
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
    let retired = rig.next_retired().await;

    assert_eq!(sent.kind, CommandCallKind::Submit);
    assert_eq!(
        retired,
        (ConnectionNumber(1), sent.request_id),
        "the settled prompt's own call is let go on the link"
    );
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

/// R43 with R49 (Reviewer B1): three prompts pass the call bound unanswered and are settled by
/// their status questions; each one's own call is let go on the link, so the slots they held
/// come back and a fourth prompt goes up at once and is answered.
#[tokio::test]
async fn prompts_settled_by_status_after_the_call_bound_give_their_slots_back() {
    let mut rig = link_rig().await;
    let socket = rig.running.socket.clone();
    let mut retired = Vec::new();
    let mut timed_out = Vec::new();
    for n in 1..=3 {
        let submitting = tokio::spawn(call(
            socket.clone(),
            "session_command_submit",
            submit(prompt(n, "queuePrompt", "held")),
        ));
        let (_, sent) = rig.next_call().await;
        rig.clock.advance(Duration::from_secs(10));
        submitting.await.unwrap();
        let asking = tokio::spawn(call(
            socket.clone(),
            "session_command_status",
            json!({ "target": fixture_target(), "commandId": command_id(n) }),
        ));
        let (connection, question) = rig.next_call().await;
        rig.answer(
            connection,
            &question,
            json!({ "kind": "answered", "outcome": { "kind": "notAdmitted", "requestId": command_id(n), "routerRunId": "run", "confirmedThrough": 9 } }),
        );
        asking.await.unwrap();
        timed_out.push((ConnectionNumber(1), sent.request_id));
        retired.push(rig.next_retired().await);
    }

    let prompting = tokio::spawn(call(
        socket,
        "session_command_submit",
        submit(prompt(4, "autoPrompt", "after")),
    ));
    let (connection, fourth) = rig.next_call().await;
    rig.answer(
        connection,
        &fourth,
        json!({ "kind": "answered", "ending": { "kind": "received", "eventNumber": 50 } }),
    );
    let (_, prompted) = prompting.await.unwrap();

    assert_eq!(
        retired, timed_out,
        "each settled prompt's own call is let go"
    );
    assert_eq!(fourth.kind, CommandCallKind::Submit);
    assert_eq!(
        LinkRig::arguments(&fourth),
        prompt(4, "autoPrompt", "after")
    );
    assert_eq!(
        prompted["outcome"],
        json!({ "kind": "onRecord", "receipt": 50 })
    );
    rig.running.shut().await;
}

/// R50 with A19 (Reviewer B2): a 256,000-byte prompt of quotes is within the inline bound as
/// text, but its request escapes to over 384 KiB, so it goes in whole-text pieces and is
/// admitted, never refused as fitting inline.
#[tokio::test]
async fn a_short_prompt_whose_request_escapes_past_the_inline_bound_goes_in_pieces() {
    let mut rig = link_rig().await;
    let text = "\"".repeat(256_000);
    let request = prompt(1, "queuePrompt", &text);
    let encoded = serde_json::to_vec(&request).unwrap().len();
    let submitting = tokio::spawn(call(
        rig.running.socket.clone(),
        "session_command_submit",
        submit(request),
    ));

    let (begin, rebuilt, pieces, finalize) = stage_to_finalize(&mut rig).await;
    rig.answer(
        finalize.0,
        &finalize.1,
        json!({ "kind": "answered", "ending": { "kind": "queued", "eventNumber": 78, "order": 1, "version": 1 } }),
    );
    let (status, submitted) = submitting.await.unwrap();

    assert!(text.len() <= COMMAND_INLINE_MAX_BYTES && encoded > COMMAND_INLINE_MAX_BYTES);
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    assert_eq!(begin.kind, CommandCallKind::StageBegin);
    assert_eq!(LinkRig::arguments(&begin)["encodedLen"], text.len());
    assert_eq!(rebuilt, text, "the pieces rebuild the prompt exactly");
    assert!(pieces.iter().all(|(_, len)| *len <= STAGE_PIECE_MAX_BYTES));
    assert_eq!(finalize.1.kind, CommandCallKind::StageFinalize);
    assert_eq!(
        submitted["outcome"],
        json!({ "kind": "onRecord", "receipt": 78 })
    );
    rig.running.shut().await;
}

/// R42, R43 (Reviewer B3): a gateway that never held a command (it restarted) asks the Router
/// about it when asked for its status: one status question goes up, nothing of the action, and
/// the Router's receipt answers. A later request reusing that id is refused, never sent.
#[tokio::test]
async fn a_fresh_gateway_asks_the_router_about_a_command_it_never_held() {
    let mut rig = link_rig().await;
    let socket = rig.running.socket.clone();
    let asking = tokio::spawn(call(
        socket.clone(),
        "session_command_status",
        json!({ "target": fixture_target(), "commandId": command_id(9) }),
    ));

    let (connection, question) = rig.next_call().await;
    rig.answer(
        connection,
        &question,
        json!({ "kind": "answered", "outcome": { "kind": "onRecord", "eventNumber": 12, "standing": "ended" } }),
    );
    let (status, asked) = asking.await.unwrap();
    let (_, reused) = call(
        socket,
        "session_command_submit",
        submit(prompt(9, "queuePrompt", "again")),
    )
    .await;

    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    assert_eq!(question.kind, CommandCallKind::Status);
    assert_eq!(
        LinkRig::arguments(&question),
        json!({ "requestId": command_id(9) })
    );
    assert_eq!(
        asked["outcome"],
        json!({ "kind": "onRecord", "receipt": 12 })
    );
    assert_eq!(
        reused["outcome"],
        json!({ "kind": "notTaken", "reason": "conflictingContent" })
    );
    assert!(
        rig.sent.try_recv().is_err(),
        "only the status question went up"
    );
    rig.running.shut().await;
}

/// R43, R44 (Review R2 B4): a prompt cut by a lost connection is asked about on the next one;
/// a status answer that its waiting entry was deleted, pulled back or expired is a receipt on
/// record and settles it, never leaving it unreachable. The text comes back for a pulled-back
/// or expired entry, never for one the person deleted.
#[tokio::test]
async fn a_cancelled_pulled_back_or_expired_entry_on_record_settles_the_prompt() {
    for (standing, gives_text_back) in [
        ("cancelled", false),
        ("pulledBack", true),
        ("expired", true),
    ] {
        let mut rig = link_rig().await;
        let submitting = tokio::spawn(call(
            rig.running.socket.clone(),
            "session_command_submit",
            submit(prompt(1, "queuePrompt", "held back")),
        ));
        let (first, _) = rig.next_call().await;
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
            json!({ "kind": "answered", "outcome": { "kind": "onRecord", "eventNumber": 7, "standing": standing } }),
        );
        let (status, submitted) = submitting.await.unwrap();

        assert!(status.starts_with("HTTP/1.1 200"), "{standing}: {status}");
        assert_eq!(question.kind, CommandCallKind::Status, "{standing}");
        assert_eq!(
            submitted["outcome"],
            json!({ "kind": "onRecord", "receipt": 7 }),
            "{standing}"
        );
        let returned = if gives_text_back {
            json!("held back")
        } else {
            Value::Null
        };
        assert_eq!(submitted["returnedText"], returned, "{standing}");
        rig.running.shut().await;
    }
}
