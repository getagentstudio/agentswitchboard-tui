use agentstudio_link_wire::CommandPriority;
use uuid::Uuid;

use super::*;

fn queued(command: u128, step: CallStep) -> QueuedCall {
    QueuedCall {
        command_id: CommandId(Uuid::from_u128(command)),
        session: SessionRef {
            session_id: "s".to_owned(),
            history: 1,
        },
        step,
    }
}

fn piece(stage_seq: u32) -> CallStep {
    CallStep::StagePiece {
        stage_id: "stage".to_owned(),
        stage_seq,
        offset: 0,
        len: 1,
    }
}

#[test]
fn an_interrupt_queued_after_pieces_and_a_prompt_is_taken_first() {
    let mut queue = UpwardCallQueue::new();
    queue.push(queued(1, piece(0)));
    queue.push(queued(2, CallStep::Submit));
    queue.push(queued(3, CallStep::Interrupt));
    queue.push(queued(4, CallStep::Status));
    assert_eq!(queue.next_priority(), Some(CommandPriority::Urgent));
    let order: Vec<CallStep> = std::iter::from_fn(|| queue.pop_next())
        .map(|queued| queued.step)
        .collect();
    assert_eq!(
        order,
        vec![
            CallStep::Interrupt,
            CallStep::Status,
            CallStep::Submit,
            piece(0)
        ]
    );
}

#[test]
fn calls_of_one_rank_keep_their_order() {
    let mut queue = UpwardCallQueue::new();
    for stage_seq in 0..5 {
        queue.push(queued(1, piece(stage_seq)));
    }
    for stage_seq in 0..5 {
        assert_eq!(queue.pop_next().unwrap().step, piece(stage_seq));
    }
    assert!(queue.is_empty());
}

#[test]
fn removing_a_commands_stage_steps_leaves_its_status_and_other_commands() {
    let mut queue = UpwardCallQueue::new();
    queue.push(queued(1, piece(0)));
    queue.push(queued(1, CallStep::Status));
    queue.push(queued(2, piece(0)));
    let command = CommandId(Uuid::from_u128(1));
    assert_eq!(queue.remove(command, CallStep::is_stage_step), 1);
    assert!(queue.holds(command, |step| *step == CallStep::Status));
    assert!(!queue.holds(command, CallStep::is_stage_step));
    assert_eq!(queue.len(), 2);
    assert_eq!(queue.tracked_bytes(), 2 * QUEUED_CALL_RECORD_BYTES);
}
