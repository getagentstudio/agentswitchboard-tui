use super::*;
use adapter_api::generated::SessionForkInput;

async fn assert_fork_error(transport: SwitchboardTransport, reason: &str) {
    let client = Client::with_transport("http://switchboard.invalid", Arc::new(transport)).unwrap();
    let error = client
        .session_fork(&SessionForkInput {
            session_id: "ses_demo".into(),
            before: None,
        })
        .await
        .unwrap_err();
    let declared = error.declared().unwrap_or_else(|| panic!("{error}"));
    assert_eq!(declared.status, 400);
    assert_eq!(declared.message.as_deref(), Some(reason));
    assert_eq!(declared.body["error"], reason);
    assert_eq!(error.to_string(), reason);
}

#[tokio::test]
async fn fork_errors_distinguish_an_unknown_outcome_from_an_invalid_child() {
    for (ending, reason) in [
        (
            json!({"kind":"mayHaveHappened"}),
            agstui_projection::router_reason_words::UNKNOWN_OUTCOME,
        ),
        (
            json!({"kind":"received"}),
            "It may have been sent. Look at the session before you send it again.",
        ),
        (
            json!({"kind":"queueChanged"}),
            "It may have been sent. Look at the session before you send it again.",
        ),
        (
            json!({"kind":"sideChatAnswered"}),
            "It may have been sent. Look at the session before you send it again.",
        ),
        (
            json!({"kind":"forked"}),
            "It may have been sent. Look at the session before you send it again.",
        ),
        (
            json!({"kind":"forked","child":{"sessionId":"bad\0id"}}),
            "Fork created, refresh sessions to open it",
        ),
    ] {
        let (transport, _) = ready("forkSession", ending).await;
        assert_fork_error(transport, reason).await;
    }
}

#[tokio::test]
async fn fork_errors_cover_missing_focus_and_failed_submission() {
    let (transport, _) = setup();
    assert_fork_error(transport, "session is not focused").await;
    let (transport, backend) = ready("forkSession", json!({})).await;
    backend.fail.store(true, Ordering::SeqCst);
    assert_fork_error(
        transport,
        agstui_projection::router_reason_words::UNKNOWN_OUTCOME,
    )
    .await;
}

#[tokio::test]
async fn fork_errors_preserve_revocation_and_reject_invalid_input_before_submission() {
    use agentstudio_gateway_contract::observation_records::EndReason;
    let (transport, backend) = ready("forkSession", json!({})).await;
    let (status, body) = action(&transport, "POST", "/fork", json!({"unknown":true})).await;
    assert_eq!(status, 400);
    assert_eq!(body["message"], "invalid session action");
    let generation = transport.lock().generation;
    transport
        .apply_event(
            generation,
            SessionObservation::Ended(EndReason::NotAdmitted),
        )
        .unwrap();
    assert_eq!(action(&transport, "POST", "/fork", json!({})).await.0, 403);
    assert!(backend.commands.lock().unwrap().is_empty());
}

#[tokio::test]
async fn only_a_definite_refusal_restores_the_side_command_once_to_its_parent() {
    for refused in [true, false] {
        let ending = if refused {
            json!({"kind":"refused","reason":"forkUnsupported"})
        } else {
            json!({"kind":"mayHaveHappened","reason":"unknown"})
        };
        let (source, backend) = ready("forkSession", ending).await;
        let parent = source.lock().focused.clone().unwrap();
        let outcome = source.ask_side_question(&parent, "which file?").await;
        assert_eq!(backend.commands.lock().unwrap().len(), 1);
        assert!(source.take_undelivered("ses_1").is_none());
        if refused {
            assert!(matches!(outcome, crate::SideQuestion::Refused(_)));
            assert_eq!(
                source.take_undelivered("ses_demo").unwrap(),
                ("/btw which file?".to_owned(), None)
            );
        } else {
            assert!(matches!(outcome, crate::SideQuestion::Unknown));
        }
        assert!(source.take_undelivered("ses_demo").is_none());
    }
}

#[tokio::test]
async fn fork_and_side_zero_list_calls_and_immediate_focus() {
    for side in [false, true] {
        let (transport, backend) = ready(
            "forkSession",
            json!({"kind":"forked","child":{"sessionId":"new-child"}}),
        )
        .await;
        let reads = backend.directory_reads.load(Ordering::SeqCst);
        let parent = transport.lock().focused.clone().unwrap();
        if side {
            transport.ask_side_question(&parent, "question").await;
        } else {
            let (status, _) = action(&transport, "POST", "/fork", json!({})).await;
            assert_eq!(status, 200);
        }
        assert_eq!(backend.directory_reads.load(Ordering::SeqCst), reads);
        let (child, row) = transport.listed("new-child").unwrap();
        assert_eq!(child.endpoint, parent.endpoint);
        assert_eq!(row.session_state.as_deref(), Some("active"));
        assert!(transport.open_session("new-child").await);
    }
}
