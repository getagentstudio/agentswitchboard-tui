//! Each Router reply read into the machine's answer for the step it answers.

use agentstudio_link_wire::{RouterReply, StreamRefusal};
use serde_json::json;

use super::*;

const NOW_MS: u64 = 1_800_000_000_000;

fn answered(reply: Value) -> CommandWireOutcome {
    CommandWireOutcome::Answered(RouterReply::new(serde_json::to_vec(&reply).unwrap()).unwrap())
}

fn answer(step: &CallStep, reply: Value) -> CallAnswer {
    read_reply(step, &answered(reply), NOW_MS).answer
}

fn stage(stage_id: &str) -> String {
    stage_id.to_owned()
}

#[test]
fn a_command_with_a_receipt_is_on_record_and_one_without_is_not_admitted_or_unknown() {
    let on_record = json!({ "kind": "answered", "ending": { "kind": "queued", "eventNumber": 42, "order":1,"version":1 } });
    let recorded_refusal = json!({
        "kind": "answered",
        "ending": { "kind": "refused", "reason": "busy", "next": "queuePrompt", "eventNumber": 43 },
    });
    let unrecorded_refusal = json!({ "kind": "answered", "ending": { "kind": "refused", "reason": "busy", "next": "nothing" } });
    let being_delivered = json!({ "kind": "answered", "ending": { "kind": "beingDelivered", "targetRequestId": "r" } });
    let stop_unrecorded = json!({
        "kind": "answered",
        "ending": { "kind": "stopRequestedRecordingUnavailable", "turnId": "t" },
    });

    for step in [
        CallStep::Submit,
        CallStep::Interrupt,
        CallStep::StageFinalize {
            stage_id: stage("s"),
        },
    ] {
        assert_eq!(
            answer(&step, on_record.clone()),
            CallAnswer::OnRecord {
                receipt: EventNumber(42),
                state: RouterCommandState::Queued,
            },
            "{step:?}"
        );
    }
    assert_eq!(
        answer(&CallStep::Submit, recorded_refusal),
        CallAnswer::OnRecord {
            receipt: EventNumber(43),
            state: RouterCommandState::Refused {
                reason: "busy".to_owned()
            },
        }
    );
    assert_eq!(
        answer(&CallStep::Submit, unrecorded_refusal),
        CallAnswer::Refused(CommandRefusalReason::NotAdmitted)
    );
    assert_eq!(
        answer(&CallStep::Submit, being_delivered),
        CallAnswer::Refused(CommandRefusalReason::NotAdmitted)
    );
    assert_eq!(
        answer(&CallStep::Interrupt, stop_unrecorded),
        CallAnswer::Unavailable
    );
    assert_eq!(
        answer(&CallStep::Submit, json!({ "kind": "refused" })),
        CallAnswer::Refused(CommandRefusalReason::NotAdmitted)
    );
    assert_eq!(
        answer(
            &CallStep::Submit,
            json!({ "kind": "unavailable", "reason": "authorityUnavailable" })
        ),
        CallAnswer::Unavailable
    );
}

/// R62: every ending a decided command has (`CommandEnding`) and every standing a status answer
/// names (`RequestStanding`, all twelve, Review R2 B4) is read as the Router's own state; only a
/// standing outside the Router's contract, or an onRecord with no standing, leaves the fate open.
#[test]
fn each_router_ending_and_standing_is_read_as_its_own_state() {
    let ended = |ending: Value| {
        answer(
            &CallStep::Submit,
            json!({ "kind": "answered", "ending": ending }),
        )
    };
    let stood = |outcome: Value| {
        answer(
            &CallStep::Status,
            json!({ "kind": "answered", "outcome": outcome }),
        )
    };
    let on = |state: RouterCommandState| CallAnswer::OnRecord {
        receipt: EventNumber(7),
        state,
    };

    let endings = [
        ("received", RouterCommandState::Received),
        ("queued", RouterCommandState::Queued),
        ("started", RouterCommandState::Placed),
        ("steered", RouterCommandState::Placed),
        ("mayHaveHappened", RouterCommandState::MayHaveHappened),
        ("stopRequested", RouterCommandState::Ended),
        ("queueChanged", RouterCommandState::Ended),
        ("renamed", RouterCommandState::Ended),
        ("forked", RouterCommandState::Ended),
        ("compactionStarted", RouterCommandState::Placed),
        ("closed", RouterCommandState::Ended),
        ("reopened", RouterCommandState::Ended),
        ("archived", RouterCommandState::Ended),
        ("sideChatAnswered", RouterCommandState::Ended),
        ("sideChatClosed", RouterCommandState::Ended),
    ];
    for (ending, state) in endings {
        let mut body = match ending {
            "queued" => json!({"order":1,"version":1}),
            "started" | "steered" => json!({"turnId":"t","itemId":"i"}),
            "compactionStarted" | "stopRequested" => json!({"turnId":"t"}),
            "renamed" => json!({"title":"New title"}),
            "queueChanged" => json!({"change":{"kind":"deleted"}}),
            "forked" => {
                json!({"child":{"sessionId":"child","centralSessionId":"01938a3e-7c2d-7a11-8b22-334455667741","historyId":"01938a3e-7c2d-7a11-8b22-334455667742"}})
            }
            _ => json!({}),
        };
        body["kind"] = json!(ending);
        body["eventNumber"] = json!(7);
        if !ending.starts_with("sideChat") {
            let typed: switchboard_session_calls::CommandEnding =
                serde_json::from_value(body.clone()).unwrap_or_else(|e| panic!("{ending}: {e}"));
            assert_eq!(serde_json::to_value(typed).unwrap(), body);
        }
        assert_eq!(ended(body), on(state), "{ending}");
    }
    let standings = [
        ("received", RouterCommandState::Received),
        ("queued", RouterCommandState::Queued),
        ("paused", RouterCommandState::Paused),
        ("mayHaveHappened", RouterCommandState::MayHaveHappened),
        ("placed", RouterCommandState::Placed),
        ("seenAtAgent", RouterCommandState::SeenAtAgent),
        ("ended", RouterCommandState::Ended),
        ("failedBeforeEffect", RouterCommandState::FailedBeforeEffect),
        ("cancelled", RouterCommandState::Cancelled),
        ("pulledBack", RouterCommandState::PulledBack),
        ("expired", RouterCommandState::Expired),
    ];
    for (standing, state) in standings {
        assert_eq!(
            stood(json!({ "kind": "onRecord", "eventNumber": 7, "standing": standing })),
            on(state),
            "{standing}"
        );
    }
    assert_eq!(
        stood(
            json!({ "kind": "onRecord", "eventNumber": 7, "standing": "refused", "refusal": "busy" })
        ),
        on(RouterCommandState::Refused {
            reason: "busy".to_owned()
        })
    );
    assert_eq!(
        stood(json!({ "kind": "onRecord", "eventNumber": 7, "standing": "notAStanding" })),
        CallAnswer::Unavailable
    );
    assert_eq!(
        stood(json!({ "kind": "onRecord", "eventNumber": 7 })),
        CallAnswer::Unavailable
    );
}

#[test]
fn begin_answers_staging_with_the_expiry_from_now_and_a_piece_is_taken() {
    let staging = json!({
        "kind": "staging",
        "stageId": "stage-9",
        "expiresAtMs": NOW_MS + 60_000,
        "receivedBytes": 0,
    });

    assert_eq!(
        answer(
            &CallStep::StageBegin {
                body_bytes: 500_000
            },
            staging.clone()
        ),
        CallAnswer::Staging {
            stage_id: stage("stage-9"),
            expires_in: Duration::from_secs(60),
        }
    );
    let piece = CallStep::StagePiece {
        stage_id: stage("stage-9"),
        stage_seq: 0,
        offset: 0,
        len: 10,
    };
    assert_eq!(answer(&piece, staging), CallAnswer::PieceTaken);
    assert_eq!(
        answer(
            &CallStep::StageCancel {
                stage_id: stage("stage-9")
            },
            json!({ "kind": "cancelled", "stageId": "stage-9" }),
        ),
        CallAnswer::StageCancelled
    );
    // A begin decided as a whole command has no stage to fill: its fate is asked about.
    assert_eq!(
        answer(
            &CallStep::StageBegin {
                body_bytes: 500_000
            },
            json!({ "kind": "command", "response": { "kind": "answered", "ending": { "kind": "queued", "eventNumber": 5,"order":1,"version":1 } } }),
        ),
        CallAnswer::Unavailable
    );
    assert_eq!(
        answer(
            &CallStep::StageBegin {
                body_bytes: 500_000
            },
            json!({ "kind": "command", "response": { "kind": "refused" } }),
        ),
        CallAnswer::Refused(CommandRefusalReason::NotAdmitted)
    );
}

#[test]
fn the_status_question_answers_one_of_the_four() {
    let asked = |outcome: Value| {
        answer(
            &CallStep::Status,
            json!({ "kind": "answered", "outcome": outcome }),
        )
    };

    assert_eq!(
        asked(json!({ "kind": "onRecord", "eventNumber": 12, "standing": "ended" })),
        CallAnswer::OnRecord {
            receipt: EventNumber(12),
            state: RouterCommandState::Ended,
        }
    );
    assert_eq!(
        asked(
            json!({ "kind": "notAdmitted", "requestId": "r", "routerRunId": "x", "confirmedThrough": 3 })
        ),
        CallAnswer::NotAdmitted
    );
    assert_eq!(
        asked(json!({ "kind": "cannotTellYet" })),
        CallAnswer::CannotTellYet
    );
    assert_eq!(
        asked(json!({ "kind": "stopMayHaveBeenSent" })),
        CallAnswer::Unavailable
    );
}

#[test]
fn a_body_range_is_read_or_refused_and_a_reply_unread_or_never_sent_has_its_meaning() {
    assert_eq!(
        answer(
            &CallStep::BodyRange,
            json!({ "kind": "ok", "body": { "kind": "notFound" } })
        ),
        CallAnswer::OnRecord {
            receipt: EventNumber(0),
            state: RouterCommandState::Ended,
        }
    );
    assert_eq!(
        answer(
            &CallStep::BodyRange,
            json!({ "kind": "ending", "ending": { "kind": "refused" } })
        ),
        CallAnswer::Refused(CommandRefusalReason::NotAdmitted)
    );
    let unreadable = CommandWireOutcome::Answered(RouterReply::new(b"not json".to_vec()).unwrap());
    assert_eq!(
        read_reply(&CallStep::Submit, &unreadable, NOW_MS),
        ReadReply {
            answer: CallAnswer::Unavailable,
            router_reply: None
        }
    );
    assert_eq!(
        failed_call_answer(CommandStreamFailure::NotSent),
        CallAnswer::Refused(CommandRefusalReason::NoRoom)
    );
    assert_eq!(
        failed_call_answer(CommandStreamFailure::Refused(
            StreamRefusal::CommandStreamsFull
        )),
        CallAnswer::Refused(CommandRefusalReason::NoRoom)
    );
    assert_eq!(
        failed_call_answer(CommandStreamFailure::Cut),
        CallAnswer::Unavailable
    );
}

#[test]
fn typed_nonreceipt_endings_and_reopen_are_distinct() {
    use switchboard_session_calls::CommandEnding;
    let request: workspace_ids::RequestId = "01938a3e-7c2d-7a11-8b22-334455667741".parse().unwrap();
    for end in [
        CommandEnding::BeingDelivered {
            target_request_id: request.clone(),
        },
        CommandEnding::AlreadyPlaced {
            target_request_id: request,
        },
    ] {
        assert_eq!(
            answer(&CallStep::Submit, json!({"kind":"answered","ending":end})),
            CallAnswer::Refused(CommandRefusalReason::NotAdmitted)
        );
    }
    let reopen = CommandEnding::Reopened { event_number: 21 };
    let wire = json!({"kind":"answered","ending":reopen});
    let result = read_reply(&CallStep::Submit, &answered(wire.clone()), NOW_MS);
    assert_eq!(result.router_reply, Some(wire));
    assert_eq!(
        result.answer,
        CallAnswer::OnRecord {
            receipt: EventNumber(21),
            state: RouterCommandState::Ended
        }
    );
}
