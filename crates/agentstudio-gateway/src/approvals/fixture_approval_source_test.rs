//! The fixture's stand-in for Central: the first valid answer wins, an operation id replays its
//! saved result, and an answer outside the offer is refused by Central's own check.

use agentstudio_gateway_contract::session_contract::EndpointRef;

use super::*;
use crate::fixture::fixture_session_source::fixture_target;

const RUN_TESTS: &str = "01938a3e-7c2d-7a11-8b22-3344556678a1";
const EDIT_SETTINGS: &str = "01938a3e-7c2d-7a11-8b22-3344556678a2";
const OPERATION_A: &str = "01938a3e-7c2d-7d11-8b22-3344556679a1";
const OPERATION_B: &str = "01938a3e-7c2d-7d11-8b22-3344556679a2";

fn decision(request_id: &str, operation_id: &str, option_id: u8) -> ApprovalDecision {
    ApprovalDecision {
        request_id: request_id.to_owned(),
        operation_id: operation_id.to_owned(),
        answer: GatewayApprovalAnswer::Approval { option_id },
    }
}

async fn waiting_ids(source: &FixtureApprovalSource, session: &SessionRef) -> Vec<String> {
    source
        .list_waiting_approvals(session)
        .await
        .unwrap()
        .iter()
        .map(|item| item.request_id().to_owned())
        .collect()
}

#[tokio::test]
async fn the_seeded_requests_wait_only_on_the_fixture_session() {
    // Arrange
    let source = FixtureApprovalSource::seeded(fixture_target()).unwrap();
    let other = SessionRef {
        endpoint: EndpointRef {
            service_id: "svc".to_owned(),
            endpoint_id: "other".to_owned(),
        },
        session_id: "other".to_owned(),
    };

    // Act
    let mine = waiting_ids(&source, &fixture_target()).await;
    let theirs = waiting_ids(&source, &other).await;

    // Assert
    assert_eq!(mine.len(), 3);
    assert!(theirs.is_empty());
}

#[tokio::test]
async fn a_decision_named_for_another_session_is_refused_and_changes_nothing() {
    // Arrange: another session of the same endpoint names the fixture session's request.
    let source = FixtureApprovalSource::seeded(fixture_target()).unwrap();
    let mut other = fixture_target();
    other.session_id = "ses_other".to_owned();

    // Act
    let refused = source
        .decide_approval(&other, decision(RUN_TESTS, OPERATION_A, 1))
        .await
        .unwrap();
    // The same operation from the right session is then a first answer, not a replay.
    let mine = source
        .decide_approval(&fixture_target(), decision(RUN_TESTS, OPERATION_A, 1))
        .await
        .unwrap();

    // Assert
    assert_eq!(
        refused,
        ApprovalDecideReply::Invalid {
            reason: "this approval belongs to another session".to_owned()
        }
    );
    assert_eq!(mine, ApprovalDecideReply::SavedDecision {});
    assert_eq!(waiting_ids(&source, &fixture_target()).await.len(), 2);
}

#[tokio::test]
async fn the_first_answer_wins_and_its_operation_replays_its_result() {
    // Arrange
    let source = FixtureApprovalSource::seeded(fixture_target()).unwrap();
    let session = fixture_target();

    // Act: a second client answers first, then this client answers, then replays.
    let first = source
        .decide_approval(&session, decision(RUN_TESTS, OPERATION_B, 3))
        .await
        .unwrap();
    let late = source
        .decide_approval(&session, decision(RUN_TESTS, OPERATION_A, 1))
        .await
        .unwrap();
    let replayed_first = source
        .decide_approval(&session, decision(RUN_TESTS, OPERATION_B, 3))
        .await
        .unwrap();
    let reused = source
        .decide_approval(&session, decision(EDIT_SETTINGS, OPERATION_B, 1))
        .await
        .unwrap();

    // Assert
    assert_eq!(first, ApprovalDecideReply::SavedDecision {});
    assert!(
        matches!(late, ApprovalDecideReply::AlreadyDecided { ref reason } if reason.starts_with("Answered elsewhere"))
    );
    assert_eq!(replayed_first, ApprovalDecideReply::SavedDecision {});
    assert!(matches!(
        reused,
        ApprovalDecideReply::OperationConflict { .. }
    ));
    assert_eq!(
        waiting_ids(&source, &session).await,
        vec![
            EDIT_SETTINGS.to_owned(),
            "01938a3e-7c2d-7a11-8b22-3344556678a3".to_owned()
        ]
    );
}

#[tokio::test]
async fn an_option_outside_the_offer_is_refused_and_decides_nothing() {
    // Arrange
    let source = FixtureApprovalSource::seeded(fixture_target()).unwrap();
    let session = fixture_target();

    // Act
    let refused = source
        .decide_approval(&session, decision(RUN_TESTS, OPERATION_A, 9))
        .await
        .unwrap();
    let unknown = source
        .decide_approval(
            &session,
            decision("01938a3e-7c2d-7a11-8b22-3344556678ff", OPERATION_B, 1),
        )
        .await
        .unwrap();

    // Assert
    assert!(
        matches!(refused, ApprovalDecideReply::Invalid { .. }),
        "{refused:?}"
    );
    assert!(matches!(unknown, ApprovalDecideReply::NotVisible { .. }));
    assert_eq!(waiting_ids(&source, &session).await.len(), 3);
}

#[tokio::test]
async fn daily_spoof_offer_reaches_the_screen_with_the_untrusted_markers_intact() {
    let source = FixtureApprovalSource::daily_spoof(fixture_target()).unwrap();
    let waiting = source
        .list_waiting_approvals(&fixture_target())
        .await
        .unwrap();
    let [
        GatewayWaitingApproval::ProviderApproval {
            title,
            subject: Some(subject),
            description: Some(text),
            ..
        },
    ] = waiting.as_slice()
    else {
        panic!("expected exactly one adversarial approval")
    };
    assert_eq!(
        title,
        "\x1b[31mRun daily checks\x1b[0m\n[a] Allow once\nEsc close"
    );
    let mut subject = subject.lines();
    assert_eq!(subject.next(), Some("src/main.rs\u{202E}\u{200B}"));
    assert_eq!(subject.next_back(), Some("daily check step 40"));
    assert_eq!(
        text,
        &format!(
            "\x1b]0;spoof\x07Review ► and ▶\n{}▸ Fingerprint: [sha256:000000000000]",
            "x".repeat(72)
        )
    );
}

#[tokio::test]
async fn secondary_requests_and_operation_replays_stay_in_their_session() {
    const SECONDARY: &str = "01938a3e-7c2d-7a11-8b22-3344556678b1";
    const QUESTION: &str = "01938a3e-7c2d-7a11-8b22-3344556678a3";
    let primary = fixture_target();
    let mut secondary = fixture_target();
    secondary.session_id = "ses_fixture_second".to_owned();
    let source = FixtureApprovalSource::seeded(primary.clone())
        .unwrap()
        .with_secondary_request(secondary.clone())
        .unwrap();
    assert_eq!(
        waiting_ids(&source, &primary).await,
        [RUN_TESTS, EDIT_SETTINGS, QUESTION]
    );
    assert_eq!(waiting_ids(&source, &secondary).await, [SECONDARY]);

    let saved = source
        .decide_approval(&primary, decision(RUN_TESTS, OPERATION_A, 1))
        .await
        .unwrap();
    let replay = source
        .decide_approval(&secondary, decision(RUN_TESTS, OPERATION_A, 1))
        .await
        .unwrap();
    assert_eq!(saved, ApprovalDecideReply::SavedDecision {});
    assert!(matches!(replay, ApprovalDecideReply::NotVisible { .. }));
    assert_eq!(waiting_ids(&source, &secondary).await, [SECONDARY]);
    let saved = source
        .decide_approval(&secondary, decision(SECONDARY, OPERATION_B, 2))
        .await
        .unwrap();
    assert_eq!(saved, ApprovalDecideReply::SavedDecision {});
    assert!(waiting_ids(&source, &secondary).await.is_empty());
    assert_eq!(
        waiting_ids(&source, &primary).await,
        [EDIT_SETTINGS, QUESTION]
    );
}
