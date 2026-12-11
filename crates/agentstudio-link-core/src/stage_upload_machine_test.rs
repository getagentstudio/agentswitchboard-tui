use agentstudio_link_wire::wire_limits::STAGE_PIECE_MAX_BYTES;
use uuid::Uuid;

use super::*;

const MIB: usize = 1024 * 1024;

fn command(n: u128) -> CommandId {
    CommandId(Uuid::from_u128(n))
}

fn session(name: &str) -> SessionRef {
    SessionRef {
        session_id: name.to_owned(),
        history: 1,
    }
}

fn opened(machine: &mut StageUploadMachine, id: CommandId, body_bytes: usize) -> CallStep {
    machine.reserve(id, session("a"), body_bytes).unwrap();
    machine
        .begun(
            id,
            "stage-1".to_owned(),
            Duration::from_secs(60),
            LinkInstant::from_millis(0),
        )
        .unwrap()
}

#[test]
fn a_prompt_within_the_inline_bound_is_not_staged() {
    let mut machine = StageUploadMachine::new(64 * MIB);
    assert_eq!(
        machine.reserve(command(1), session("a"), COMMAND_INLINE_MAX_BYTES),
        Err(StageRefusal::InlineSized)
    );
    assert_eq!(machine.reserved_bytes(), 0);
    assert_eq!(
        machine.reserve(command(1), session("a"), COMMAND_INLINE_MAX_BYTES + 1),
        Ok(CallStep::StageBegin {
            body_bytes: COMMAND_INLINE_MAX_BYTES + 1
        })
    );
    assert_eq!(machine.reserved_bytes(), COMMAND_INLINE_MAX_BYTES + 1);
}

#[test]
fn pieces_cover_the_body_in_order_at_most_16_kib_then_finalize() {
    let body_bytes = COMMAND_INLINE_MAX_BYTES + 5;
    let mut machine = StageUploadMachine::new(64 * MIB);
    let mut step = opened(&mut machine, command(1), body_bytes);
    let mut expected_offset = 0;
    let mut expected_seq = 0;
    while let CallStep::StagePiece {
        stage_seq,
        offset,
        len,
        ..
    } = step
    {
        assert_eq!((stage_seq, offset), (expected_seq, expected_offset));
        assert!((1..=STAGE_PIECE_MAX_BYTES).contains(&len));
        expected_seq += 1;
        expected_offset += len;
        step = machine.piece_taken(command(1)).unwrap();
    }
    assert_eq!(
        expected_offset, body_bytes,
        "every byte, no gap, no overlap"
    );
    assert_eq!(expected_seq, 25, "24 whole pieces and a 5-byte tail");
    assert_eq!(
        step,
        CallStep::StageFinalize {
            stage_id: "stage-1".to_owned()
        }
    );
    assert_eq!(machine.piece_taken(command(1)), None);
}

#[test]
fn a_text_stage_hands_out_its_pieces_on_character_boundaries() {
    // A three-byte character straddles the first 16 KiB cut.
    let mut text = "a".repeat(STAGE_PIECE_MAX_BYTES - 2);
    text.push('€');
    text.push_str(&"b".repeat(COMMAND_INLINE_MAX_BYTES));
    let mut machine = StageUploadMachine::new(64 * MIB);
    machine
        .reserve_planned(
            command(1),
            session("a"),
            StagePiecePlan::for_text(&text),
            text.len(),
        )
        .unwrap();
    assert_eq!(machine.reserved_bytes(), text.len());
    let mut step = machine
        .begun(
            command(1),
            "stage-1".to_owned(),
            Duration::from_secs(60),
            LinkInstant::from_millis(0),
        )
        .unwrap();
    let mut pieces = Vec::new();
    while let CallStep::StagePiece { offset, len, .. } = step {
        pieces.push((offset, len));
        step = machine.piece_taken(command(1)).unwrap();
    }
    assert_eq!(
        pieces[0],
        (0, STAGE_PIECE_MAX_BYTES - 2),
        "stepped back off '€'"
    );
    assert_eq!(pieces[1].0, STAGE_PIECE_MAX_BYTES - 2);
    for (offset, len) in &pieces {
        assert!(text.get(*offset..offset + len).is_some(), "whole text");
    }
    let (last_offset, last_len) = pieces[pieces.len() - 1];
    assert_eq!(last_offset + last_len, text.len());
    assert!(matches!(step, CallStep::StageFinalize { .. }));
}

#[test]
fn a_stage_over_the_room_left_is_refused_before_anything_is_reserved() {
    let body_bytes = COMMAND_INLINE_MAX_BYTES + 1;
    let mut machine = StageUploadMachine::new(2 * body_bytes - 1);
    machine
        .reserve(command(1), session("a"), body_bytes)
        .unwrap();
    assert_eq!(
        machine.reserve(command(2), session("a"), body_bytes),
        Err(StageRefusal::NoRoom)
    );
    assert_eq!(machine.reserved_bytes(), body_bytes);
    assert_eq!(machine.forget(command(1)), body_bytes);
    assert_eq!(machine.reserved_bytes(), 0);
    assert!(
        machine
            .reserve(command(2), session("a"), body_bytes)
            .is_ok()
    );
}

#[test]
fn a_flood_of_stages_on_one_session_stops_at_the_waiting_list_count() {
    let body_bytes = COMMAND_INLINE_MAX_BYTES + 1;
    let mut machine = StageUploadMachine::new(usize::MAX);
    for n in 0..COMMAND_QUEUE_MAX_ENTRIES {
        machine
            .reserve(command(n as u128), session("a"), body_bytes)
            .unwrap();
    }
    assert_eq!(
        machine.reserve(command(1000), session("a"), body_bytes),
        Err(StageRefusal::TooManyStages)
    );
    assert!(
        machine
            .reserve(command(1000), session("b"), body_bytes)
            .is_ok()
    );
}

#[test]
fn a_stop_cancels_an_open_stage_and_releases_its_room_at_once() {
    let mut machine = StageUploadMachine::new(64 * MIB);
    opened(&mut machine, command(1), 2 * MIB);
    assert_eq!(
        machine.cancel(command(1)),
        StageCancelOutcome::Cancel(CallStep::StageCancel {
            stage_id: "stage-1".to_owned()
        })
    );
    assert_eq!(machine.reserved_bytes(), 0);
    assert_eq!(
        machine.piece_taken(command(1)),
        None,
        "no piece after cancel"
    );
    assert_eq!(machine.cancel(command(1)), StageCancelOutcome::Untouched);
}

#[test]
fn a_stop_while_begin_is_on_the_link_cancels_when_begin_is_answered() {
    let mut machine = StageUploadMachine::new(64 * MIB);
    machine.reserve(command(1), session("a"), 2 * MIB).unwrap();
    assert_eq!(
        machine.cancel(command(1)),
        StageCancelOutcome::AwaitingBegin
    );
    assert_eq!(machine.reserved_bytes(), 0);
    assert_eq!(
        machine.begun(
            command(1),
            "stage-9".to_owned(),
            Duration::from_secs(60),
            LinkInstant::from_millis(0)
        ),
        Some(CallStep::StageCancel {
            stage_id: "stage-9".to_owned()
        })
    );
}

#[test]
fn a_stage_whose_finalize_has_left_is_left_to_the_ordinary_command_rules() {
    let mut machine = StageUploadMachine::new(64 * MIB);
    let mut step = opened(&mut machine, command(1), COMMAND_INLINE_MAX_BYTES + 1);
    while matches!(step, CallStep::StagePiece { .. }) {
        step = machine.piece_taken(command(1)).unwrap();
    }
    machine.finalize_sent(command(1));
    assert_eq!(machine.cancel(command(1)), StageCancelOutcome::Untouched);
    assert_eq!(machine.reserved_bytes(), COMMAND_INLINE_MAX_BYTES + 1);
    // Its expiry no longer applies: the finalize call's own bound does.
    let long_after = LinkInstant::from_millis(0).after(STAGE_EXPIRY_LIMIT * 2);
    assert!(machine.expire(long_after).is_empty());
    assert_eq!(
        machine.phase(command(1)),
        Some(&StagePhase::FinalizeSent {
            stage_id: "stage-1".to_owned()
        })
    );
}

#[test]
fn a_stage_whose_finalize_has_not_left_is_still_staging_and_is_cancelled() {
    let mut machine = StageUploadMachine::new(64 * MIB);
    let mut step = opened(&mut machine, command(1), COMMAND_INLINE_MAX_BYTES + 1);
    while matches!(step, CallStep::StagePiece { .. }) {
        step = machine.piece_taken(command(1)).unwrap();
    }
    assert!(matches!(step, CallStep::StageFinalize { .. }));
    assert_eq!(
        machine.cancel(command(1)),
        StageCancelOutcome::Cancel(CallStep::StageCancel {
            stage_id: "stage-1".to_owned()
        })
    );
    assert_eq!(machine.reserved_bytes(), 0);
}

/// Verifier finding F1 (2922dac): the stage's expiry holds while finalize
/// is queued and not sent (A36).
#[test]
fn a_stage_whose_finalize_has_not_left_still_expires_and_is_released() {
    let mut machine = StageUploadMachine::new(64 * MIB);
    let begun_at = LinkInstant::from_millis(0);
    machine
        .reserve(command(1), session("a"), COMMAND_INLINE_MAX_BYTES + 1)
        .unwrap();
    let mut step = machine
        .begun(
            command(1),
            "stage-1".to_owned(),
            Duration::from_secs(1),
            begun_at,
        )
        .unwrap();
    while matches!(step, CallStep::StagePiece { .. }) {
        step = machine.piece_taken(command(1)).unwrap();
    }
    assert_eq!(
        machine.phase(command(1)),
        Some(&StagePhase::Finalizing {
            stage_id: "stage-1".to_owned(),
            expires_at: begun_at.after(Duration::from_secs(1)),
        })
    );
    assert!(machine.expire(LinkInstant::from_millis(999)).is_empty());
    assert_eq!(
        machine.expire(LinkInstant::from_millis(1_000)),
        vec![command(1)]
    );
    assert_eq!(machine.reserved_bytes(), 0);
    assert!(machine.is_empty());
}

#[test]
fn a_stage_expires_at_the_routers_expiry_but_never_past_the_ceiling() {
    let mut machine = StageUploadMachine::new(64 * MIB);
    let start = LinkInstant::from_millis(1_000);
    machine.reserve(command(1), session("a"), 2 * MIB).unwrap();
    machine.begun(
        command(1),
        "s1".to_owned(),
        Duration::from_secs(3_600),
        start,
    );
    machine.reserve(command(2), session("a"), 2 * MIB).unwrap();
    machine.begun(command(2), "s2".to_owned(), Duration::from_secs(20), start);
    let before_router_expiry = start.after(Duration::from_secs(20)).as_millis() - 1;
    assert!(
        machine
            .expire(LinkInstant::from_millis(before_router_expiry))
            .is_empty()
    );
    assert_eq!(
        machine.expire(start.after(Duration::from_secs(20))),
        vec![command(2)]
    );
    let before_ceiling = start.after(STAGE_EXPIRY_LIMIT).as_millis() - 1;
    assert!(
        machine
            .expire(LinkInstant::from_millis(before_ceiling))
            .is_empty()
    );
    assert_eq!(
        machine.expire(start.after(STAGE_EXPIRY_LIMIT)),
        vec![command(1)]
    );
    assert_eq!(machine.reserved_bytes(), 0);
    assert!(machine.is_empty());
}
