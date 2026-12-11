//! V16 on real sockets (gw/DEL-05, M4): command calls and stage pieces
//! between the real `GatewayLink` and `DaemonLink` on stock tokio-quiche over
//! loopback UDP, a scripted Router behind the daemon (`socket_harness`).
//!
//! Each case checks what the scripted Router received against what the
//! gateway sent, byte for byte and in order, and what the gateway handed on
//! against what the Router answered: an inline call's round trip (R44), a
//! prompt over the inline bound as begin, ordered pieces and finalize (R50),
//! a stop and a status question taking the next free slot ahead of queued
//! prompts and pieces (R49), and a lost connection that sends nothing again
//! while the next one answers a status question (R42, R43).

use agentstudio_link_quiche::{
    CommandKey, CommandStreamFailure, DaemonCommand, GatewayCommand, GatewayOutput,
    NegativeControls, WindowProfile,
};
use agentstudio_link_wire::wire_limits::{
    COMMAND_INLINE_MAX_BYTES, STAGE_PIECE_MAX_BYTES, UPWARD_STREAM_SLOTS,
};
use agentstudio_link_wire::{
    CommandArguments, CommandCall, CommandCallKind, CommandPiece, CommandReply, ConnectionNumber,
    RequestId, StagePieceBytes,
};

use crate::socket_harness::{LinkPair, ScriptedCommand, ScriptedSessions, answered, session};

async fn command_pair(answer_later: bool) -> LinkPair {
    let source = ScriptedSessions {
        commands_answer_later: answer_later,
        ..ScriptedSessions::default()
    };
    let mut pair = LinkPair::start(
        source,
        WindowProfile::Narrow,
        NegativeControls::none(),
        NegativeControls::none(),
    )
    .await;
    pair.hello_accepted().await;
    pair
}

fn call(request: u64, kind: CommandCallKind, arguments: Vec<u8>) -> CommandCall {
    CommandCall {
        request_id: RequestId(request),
        session: session("a"),
        kind,
        arguments: CommandArguments::new(arguments).unwrap(),
    }
}

fn send_call(pair: &LinkPair, connection: ConnectionNumber, call: CommandCall) {
    pair.send(GatewayCommand::SendCommandCall { connection, call });
}

/// The reply to `request` the gateway handed on, within the outcome limit.
async fn reply_to(pair: &mut LinkPair, request: u64) -> Option<CommandReply> {
    pair.expect(|output| match output {
        GatewayOutput::CommandReply { reply, .. } if reply.request_id == RequestId(request) => {
            Some(reply.clone())
        }
        _ => None,
    })
    .await
}

/// The requests the scripted Router received, in order.
fn received_requests(pair: &LinkPair) -> Vec<u64> {
    pair.source
        .lock()
        .unwrap()
        .commands
        .iter()
        .map(|(key, _)| key.request.0)
        .collect()
}

fn key_of(pair: &LinkPair, request: u64) -> CommandKey {
    pair.source
        .lock()
        .unwrap()
        .commands
        .iter()
        .find(|(key, _)| key.request == RequestId(request))
        .map(|(key, _)| *key)
        .unwrap()
}

async fn wait_for_commands(pair: &LinkPair, count: usize) {
    pair.wait_until("the scripted Router received the commands", |pair| {
        pair.source.lock().unwrap().commands.len() >= count
    })
    .await;
}

/// R44 inline: one call goes up whole, reaches the Router once with its
/// exact arguments, and its reply comes back as the Router's own bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v16_an_inline_call_reaches_the_router_once_whole_and_its_reply_comes_back() {
    let mut pair = command_pair(false).await;
    let connection = pair.gateway.current_connection().unwrap();
    // A prompt at the inline bound, every byte distinct in its position.
    let arguments: Vec<u8> = (0..COMMAND_INLINE_MAX_BYTES)
        .map(|index| u8::try_from(index % 251).unwrap())
        .collect();
    let sent = call(1, CommandCallKind::Submit, arguments);
    send_call(&pair, connection, sent.clone());

    let reply = reply_to(&mut pair, 1).await.expect("the call is answered");

    assert_eq!(reply.outcome, answered(RequestId(1)));
    let received = pair.source.lock().unwrap().commands.clone();
    assert_eq!(received.len(), 1, "sent once: {received:?}");
    assert_eq!(received[0].1, ScriptedCommand::Call(sent));
    assert_eq!(pair.daemon.stats().command_calls_taken, 1);
}

/// R50: a prompt over the inline bound goes up as begin, pieces of at most
/// 16 KiB numbered from 0 in order, each after the last was taken, and
/// finalize; the Router receives the body whole and in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v16_a_prompt_over_the_inline_bound_goes_up_as_ordered_pieces_and_arrives_whole() {
    let mut pair = command_pair(false).await;
    let connection = pair.gateway.current_connection().unwrap();
    let body: Vec<u8> = (0..COMMAND_INLINE_MAX_BYTES + 7_000)
        .map(|index| u8::try_from(index % 241).unwrap())
        .collect();
    send_call(
        &pair,
        connection,
        call(1, CommandCallKind::StageBegin, b"{\"begin\":1}".to_vec()),
    );
    reply_to(&mut pair, 1).await.expect("begin is answered");
    let mut request = 2;
    for (stage_seq, chunk) in body.chunks(STAGE_PIECE_MAX_BYTES).enumerate() {
        pair.send(GatewayCommand::SendCommandPiece {
            connection,
            piece: CommandPiece {
                request_id: RequestId(request),
                session: session("a"),
                stage_id: "stage-1".to_owned(),
                stage_seq: u32::try_from(stage_seq).unwrap(),
                payload: StagePieceBytes::new(chunk.to_vec()).unwrap(),
            },
        });
        reply_to(&mut pair, request)
            .await
            .unwrap_or_else(|| panic!("piece {stage_seq} is answered"));
        request += 1;
    }
    send_call(
        &pair,
        connection,
        call(request, CommandCallKind::StageFinalize, b"{}".to_vec()),
    );
    reply_to(&mut pair, request)
        .await
        .expect("finalize is answered");

    let received = pair.source.lock().unwrap().commands.clone();
    let mut rebuilt = Vec::new();
    let mut next_seq = 0;
    for (_, command) in &received[1..received.len() - 1] {
        let ScriptedCommand::Piece(piece) = command else {
            panic!("only pieces between begin and finalize: {command:?}");
        };
        assert_eq!(piece.stage_seq, next_seq, "numbered from 0 with no gap");
        assert!(piece.payload.len() <= STAGE_PIECE_MAX_BYTES);
        rebuilt.extend_from_slice(piece.payload.as_bytes());
        next_seq += 1;
    }
    assert!(matches!(
        &received[0].1,
        ScriptedCommand::Call(begin) if begin.kind == CommandCallKind::StageBegin
    ));
    assert!(matches!(
        &received[received.len() - 1].1,
        ScriptedCommand::Call(end) if end.kind == CommandCallKind::StageFinalize
    ));
    assert_eq!(rebuilt, body, "the body arrives whole and in order");
    assert_eq!(
        pair.daemon.stats().command_pieces_taken,
        u64::from(next_seq)
    );
}

/// R49: with every upward slot held by calls the Router has not answered, a
/// piece, a prompt and then a stop wait; as slots free one at a time the
/// stop goes first, then the prompt, then the piece.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v16_a_stop_takes_the_next_free_slot_ahead_of_a_waiting_prompt_and_piece() {
    let mut pair = command_pair(true).await;
    let connection = pair.gateway.current_connection().unwrap();
    for request in 1..=UPWARD_STREAM_SLOTS as u64 {
        send_call(
            &pair,
            connection,
            call(request, CommandCallKind::Submit, b"{\"held\":1}".to_vec()),
        );
    }
    wait_for_commands(&pair, UPWARD_STREAM_SLOTS).await;
    // Queued behind full slots, most urgent last.
    pair.send(GatewayCommand::SendCommandPiece {
        connection,
        piece: CommandPiece {
            request_id: RequestId(10),
            session: session("a"),
            stage_id: "stage-1".to_owned(),
            stage_seq: 0,
            payload: StagePieceBytes::new(vec![7; 1_000]).unwrap(),
        },
    });
    send_call(
        &pair,
        connection,
        call(11, CommandCallKind::Submit, b"{\"prompt\":1}".to_vec()),
    );
    send_call(
        &pair,
        connection,
        call(12, CommandCallKind::Interrupt, b"{\"stop\":1}".to_vec()),
    );
    // Every slot is held: the three wait at the gateway.
    assert_eq!(received_requests(&pair), vec![1, 2, 3, 4]);

    // Each answer frees one slot, so exactly one more call reaches the Router per answer.
    for (received, (freed, expected)) in
        (UPWARD_STREAM_SLOTS + 1..).zip([(1, 12), (2, 11), (3, 10)])
    {
        let key = key_of(&pair, freed);
        pair.daemon.send(DaemonCommand::AnswerCommand {
            command: key,
            outcome: answered(key.request),
        });
        reply_to(&mut pair, freed)
            .await
            .unwrap_or_else(|| panic!("call {freed} is answered"));
        wait_for_commands(&pair, received).await;
        assert_eq!(
            received_requests(&pair).get(received - 1).copied(),
            Some(expected),
            "the freed slot went to {expected}: {:?}",
            received_requests(&pair)
        );
    }
}

/// R49 with R42: a call the gateway waits no longer for (its command ended another way) lets go
/// of its stream. A retired call still waiting is never sent; a retired open call frees its slot
/// for the next waiting one; and its late answer reaches nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v16_a_retired_call_frees_its_slot_and_its_late_answer_reaches_nothing() {
    let mut pair = command_pair(true).await;
    let connection = pair.gateway.current_connection().unwrap();
    for request in 1..=UPWARD_STREAM_SLOTS as u64 {
        send_call(
            &pair,
            connection,
            call(request, CommandCallKind::Submit, b"{\"held\":1}".to_vec()),
        );
    }
    wait_for_commands(&pair, UPWARD_STREAM_SLOTS).await;
    for request in [5, 6] {
        send_call(
            &pair,
            connection,
            call(request, CommandCallKind::Submit, b"{\"waits\":1}".to_vec()),
        );
    }

    pair.send(GatewayCommand::RetireCommandCall {
        connection,
        request: RequestId(6),
    });
    pair.send(GatewayCommand::RetireCommandCall {
        connection,
        request: RequestId(1),
    });
    wait_for_commands(&pair, UPWARD_STREAM_SLOTS + 1).await;
    for request in [1, 5] {
        let key = key_of(&pair, request);
        pair.daemon.send(DaemonCommand::AnswerCommand {
            command: key,
            outcome: answered(key.request),
        });
    }
    let first_handed_on = pair
        .expect(|output| match output {
            GatewayOutput::CommandReply { reply, .. } => Some(reply.request_id),
            GatewayOutput::CommandStreamFailed { request, .. } => Some(*request),
            _ => None,
        })
        .await;

    assert_eq!(received_requests(&pair), vec![1, 2, 3, 4, 5]);
    assert_eq!(
        first_handed_on,
        Some(RequestId(5)),
        "the retired call's answer is never handed on"
    );
    assert_eq!(pair.gateway.stats().command_calls_retired, 1);
}

/// R42, R43: a call with the Router when the connection is lost is never
/// sent again; its late answer reaches nothing; a send still naming the old
/// connection is never made; and on the next connection a status question
/// goes up and is answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v16_a_lost_connection_sends_nothing_again_and_the_next_one_answers_a_status_question() {
    let mut pair = command_pair(true).await;
    let old = pair.gateway.current_connection().unwrap();
    send_call(
        &pair,
        old,
        call(1, CommandCallKind::Submit, b"{\"prompt\":1}".to_vec()),
    );
    wait_for_commands(&pair, 1).await;
    let cut = key_of(&pair, 1);
    pair.send(GatewayCommand::AbandonConnection);
    let lost = pair
        .expect(|output| match output {
            GatewayOutput::ConnectionLost { connection } => Some(*connection),
            _ => None,
        })
        .await
        .expect("the connection is abandoned");
    assert_eq!(lost, old);
    pair.dial_again(pair.daemon_addr).await;
    pair.hello_accepted().await;
    let new = pair.gateway.current_connection().unwrap();
    assert_ne!(new, old);

    // The old call's answer comes late: nothing reaches the gateway.
    pair.daemon.send(DaemonCommand::AnswerCommand {
        command: cut,
        outcome: answered(cut.request),
    });
    // A send still naming the old connection is never made.
    send_call(
        &pair,
        old,
        call(2, CommandCallKind::Submit, b"{\"prompt\":2}".to_vec()),
    );
    let not_sent = pair
        .expect(|output| match output {
            GatewayOutput::CommandStreamFailed {
                request, failure, ..
            } => Some((*request, *failure)),
            GatewayOutput::CommandReply { reply, .. } => {
                panic!("no reply may arrive here: {reply:?}")
            }
            _ => None,
        })
        .await
        .expect("the stale send is refused");
    assert_eq!(not_sent, (RequestId(2), CommandStreamFailure::NotSent));

    pair.source.lock().unwrap().commands_answer_later = false;
    send_call(
        &pair,
        new,
        call(3, CommandCallKind::Status, b"{\"requestId\":1}".to_vec()),
    );
    let status = reply_to(&mut pair, 3)
        .await
        .expect("the status question is answered");
    assert_eq!(status.outcome, answered(RequestId(3)));
    let received = pair.source.lock().unwrap().commands.clone();
    let requests: Vec<(u64, CommandCallKind)> = received
        .iter()
        .map(|(key, command)| match command {
            ScriptedCommand::Call(call) => (key.request.0, call.kind),
            ScriptedCommand::Piece(piece) => panic!("no piece was sent: {piece:?}"),
        })
        .collect();
    assert_eq!(
        requests,
        vec![(1, CommandCallKind::Submit), (3, CommandCallKind::Status)],
        "the cut call reached the Router once and was never sent again"
    );
    assert_ne!(received[0].0.link, received[1].0.link);
}
