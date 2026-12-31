use super::*;
// Keep the private action's reply checks even though public side-chat routes are unavailable.
async fn check_action(
    t: &SwitchboardTransport,
    method: &'static str,
    path: &str,
    body: Value,
) -> (u16, Value) {
    use crate::opencode_route_table::ActionRoute;
    let route = match path {
        "/side-chat" => ActionRoute::SideChat,
        "/side-chat/thread" => ActionRoute::CloseSideChat("thread"),
        _ => return action(t, method, path, body).await,
    };
    let bytes = if body.is_null() {
        Vec::new()
    } else {
        serde_json::to_vec(&body).unwrap()
    };
    let reply = t
        .session_action("ses_demo", route, &bytes)
        .await
        .unwrap_or_else(|e| e);
    (
        reply.status,
        serde_json::from_slice(&reply.bytes().await.unwrap()).unwrap(),
    )
}
#[tokio::test]
async fn only_matching_lifecycle_acknowledgements_survive_post_submit_revocation() {
    use agentstudio_gateway_contract::observation_records::EndReason;
    for (action_name, path, ending, confirmed) in [
        ("archiveSession", "/archive", "archived", true),
        ("closeSession", "/close", "closed", true),
        ("reopenSession", "/reopen", "reopened", true),
        ("archiveSession", "/archive", "closed", false),
        ("renameSession", "", "renamed", false),
    ] {
        let (t, backend) = setup_with_backend(Backend {
            expected_action: Some(action_name),
            command_reply: Some((
                SessionCommandOutcome::OnRecord { receipt: 3 },
                Some(json!({"kind":"answered","ending":{"kind":ending,"title":"private"}})),
            )),
            release_command: Some(Default::default()),
            ..Default::default()
        });
        open(&t).await;
        let target = t.lock().focused.clone().unwrap();
        if path == "/reopen" {
            t.lock()
                .change_availability(&target, agstui_projection::AvailabilityEvent::Closed);
        }
        let (method, body) = if path.is_empty() {
            ("PATCH", json!({"title":"private"}))
        } else {
            ("POST", json!({}))
        };
        let mut pending = std::pin::pin!(action(&t, method, path, body));
        assert!(futures_util::poll!(&mut pending).is_pending(), "{path}");
        assert_eq!(backend.commands.lock().unwrap().len(), 1);
        let generation = t.lock().generation;
        t.apply_event(
            generation,
            SessionObservation::Ended(EndReason::NotAdmitted),
        )
        .unwrap();
        backend.release_command.as_ref().unwrap().notify_one();
        let (status, response) = pending.await;
        if confirmed {
            assert_eq!((status, response), (200, json!({"data":{(ending): true}})));
        } else {
            assert_eq!(status, 403);
            assert!(!response.to_string().contains("private"));
        }
        assert_eq!(t.chat_archived(&target), ending == "archived");
        assert!(t.with_projection(|p| p.revoked()).unwrap());
        assert_eq!(action(&t, "POST", "/archive", json!({})).await.0, 403);
        assert_eq!(backend.commands.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn late_archive_acknowledgement_keeps_the_new_chat_following() {
    let (t, backend) = setup_with_backend(Backend {
        expected_action: Some("archiveSession"),
        command_reply: Some((
            SessionCommandOutcome::OnRecord { receipt: 3 },
            Some(json!({"kind":"answered","ending":{"kind":"archived"}})),
        )),
        release_command: Some(Default::default()),
        extra_sessions: 1,
        ..Default::default()
    });
    assert!(t.refresh_sessions().await && t.open_session("ses_demo").await);
    get(&t, "session/ses_demo/message").await;
    let original = t.lock().focused.clone().unwrap();
    let mut pending = std::pin::pin!(action(&t, "POST", "/archive", json!({})));
    assert!(futures_util::poll!(&mut pending).is_pending());
    assert!(t.open_session("ses_1").await);
    get(&t, "session/ses_1/message").await;
    let follow = t.attached.borrow().clone().unwrap();
    assert_eq!(follow.1.session_id, "ses_1");
    backend.release_command.as_ref().unwrap().notify_one();
    assert_eq!(pending.await, (200, json!({"data":{"archived":true}})));
    assert!(t.chat_archived(&original));
    assert!(!t.chat_archived(&follow.1));
    assert_eq!(*t.attached.borrow(), Some(follow));
}

#[tokio::test]
async fn daily_routes_require_matching_endings_and_decode_native_compaction() {
    for (kind, method, path, body, wire, ending, response) in [
        (
            "closeSession",
            "POST",
            "/close",
            json!({}),
            json!({"kind":"closeSession"}),
            json!({"kind":"closed"}),
            json!({"closed":true}),
        ),
        (
            "reopenSession",
            "POST",
            "/reopen",
            json!({}),
            json!({"kind":"reopenSession"}),
            json!({"kind":"reopened"}),
            json!({"reopened":true}),
        ),
        (
            "archiveSession",
            "POST",
            "/archive",
            json!({}),
            json!({"kind":"archiveSession"}),
            json!({"kind":"archived"}),
            json!({"archived":true}),
        ),
        (
            "sideChat",
            "POST",
            "/side-chat",
            json!({"question":"next?","sideChatId":"thread"}),
            json!({"kind":"sideChat","question":"next?","sideChatId":"thread"}),
            json!({"kind":"sideChatAnswered","sideChatId":"thread","answerMarkdown":"**two**"}),
            json!({"sideChatId":"thread","answer":"**two**"}),
        ),
        (
            "closeSideChat",
            "DELETE",
            "/side-chat/thread",
            Value::Null,
            json!({"kind":"closeSideChat","sideChatId":"thread"}),
            json!({"kind":"sideChatClosed"}),
            json!({"closed":true}),
        ),
    ] {
        let (t, b) = ready(kind, ending).await;
        if path.starts_with("/side-chat") {
            assert_eq!(action(&t, method, path, body.clone()).await.0, 501);
            assert!(b.commands.lock().unwrap().is_empty());
            // The private action still owns wire validation.
        }
        if kind == "reopenSession" {
            let mut state = t.lock();
            let target = state.focused.clone().unwrap();
            state.change_availability(&target, agstui_projection::AvailabilityEvent::Closed);
        }
        assert_eq!(
            check_action(&t, method, path, body.clone()).await,
            (200, json!({"data":response}))
        );
        assert_eq!(b.commands.lock().unwrap()[0].request["action"], wire);
        assert_eq!(t.chat_closed("ses_demo"), kind == "closeSession");
        if kind == "archiveSession" {
            assert!(t.reopen_chat("ses_demo").await.is_err());
            assert_eq!(
                action(&t, "POST", "/prompt", json!({"text":"no write"}))
                    .await
                    .0,
                409
            );
            let (status, body) = action(&t, "POST", "/compact", json!({})).await;
            assert_eq!(status, 409);
            assert_eq!(
                body["message"],
                "This session is archived. You can read it or copy it."
            );
            assert_eq!(b.commands.lock().unwrap().len(), 1);
            assert!(get(&t, "session/ses_demo/message").await["data"].is_array());
        }
        let (t, _) = ready(kind, json!({"kind":"mayHaveHappened"})).await;
        if kind == "reopenSession" {
            let mut state = t.lock();
            let target = state.focused.clone().unwrap();
            state.change_availability(&target, agstui_projection::AvailabilityEvent::Closed);
        }
        let (status, unknown) = check_action(&t, method, path, body.clone()).await;
        assert_eq!(status, 409);
        assert_eq!(
            unknown["message"],
            "It may have been sent. Look at the session before you send it again."
        );
        let (t, _) = ready(kind, json!({"kind":"received"})).await;
        assert_eq!(check_action(&t, method, path, body).await.0, 409);
    }
    let (t, _) = ready(
        "compactSession",
        json!({"kind":"compactionStarted","turnId":"turn"}),
    )
    .await;
    let (status, body) = action(&t, "POST", "/compact", json!({"id":"msg_one"})).await;
    assert_eq!(status, 200);
    assert_eq!(body["data"]["compacted"], true);
    assert_eq!(body["data"]["turnId"], "turn");
    let compact: adapter_api::generated::SessionCompactOutput =
        serde_json::from_value(body["data"].clone()).unwrap();
    assert_eq!(compact.id.as_str(), "msg_one");
    assert_eq!(compact.session_id.as_str(), "ses_demo");
    let (t, _) = ready("compactSession", json!({"kind":"mayHaveHappened"})).await;
    let (status, unknown) = action(&t, "POST", "/compact", json!({})).await;
    assert_eq!(status, 409);
    assert_eq!(
        unknown["message"],
        "It may have been sent. Look at the session before you send it again."
    );
}

#[tokio::test]
async fn unserved_side_chat_never_dispatches_and_compact_preserves_refusals() {
    let (t, b) = ready(
        "sideChat",
        json!({"kind":"refused","reason":"sideChatUnsupported"}),
    )
    .await;
    for body in [
        json!({"question":"a","extra":0}),
        json!({"question":"a","sideChatId":null}),
        json!({"question":" "}),
        json!(["hi"]),
    ] {
        assert_eq!(action(&t, "POST", "/side-chat", body.clone()).await.0, 501);
        assert_eq!(check_action(&t, "POST", "/side-chat", body).await.0, 400);
    }
    assert!(b.commands.lock().unwrap().is_empty());
    let (status, reply) = action(&t, "POST", "/side-chat", json!({"question":"hi"})).await;
    assert_eq!(status, 501);
    assert_eq!(reply["error"], "SideChat unavailable");
    assert!(b.commands.lock().unwrap().is_empty());
    let (status, reply) = check_action(&t, "POST", "/side-chat", json!({"question":"hi"})).await;
    assert_eq!(status, 409);
    assert_eq!(reply["error"], "This agent can't take a side question.");
    for (reason, display) in [
        ("compactUnsupported", "This agent can't compact."),
        (
            "turnRunning",
            "A turn is running. Stop it or wait, then try again.",
        ),
        (
            "stopNotSettled",
            "The stop isn't finished yet. Wait a moment.",
        ),
    ] {
        let (t, _) = ready("compactSession", json!({"kind":"refused","reason":reason})).await;
        let (status, reply) = action(&t, "POST", "/compact", json!({})).await;
        assert_eq!(status, 409);
        assert_eq!(reply["error"], display);
    }
}

#[tokio::test]
async fn disconnected_or_unsupported_image_keeps_the_draft_out_of_the_gateway() {
    use agentstudio_gateway_contract::observation_records::EndReason;
    let (transport, backend) = setup();
    open(&transport).await;
    let path = "session/ses_demo/prompt";
    let image=send(&transport,path,Some(json!({"text":"describe","files":[{"name":"one-pixel.png","uri":"data:image/png;base64,AAAA"}]}))).await;
    assert_eq!(image.status, 400);
    let notice: Value = serde_json::from_slice(&image.bytes().await.unwrap()).unwrap();
    assert!(
        notice["message"]
            .as_str()
            .unwrap()
            .contains("one-pixel.png")
    );
    let generation = transport.lock().generation;
    transport
        .apply_event(generation, SessionObservation::Ended(EndReason::Lost))
        .unwrap();
    assert!(transport.lost_at_ms().is_some());
    let prompt = send(&transport, path, Some(json!({"text":"draft"}))).await;
    assert_eq!(prompt.status, 409);
    let notice: Value = serde_json::from_slice(&prompt.bytes().await.unwrap()).unwrap();
    assert_eq!(notice["message"], "Not connected. Your text is still here.");
    assert!(backend.commands.lock().unwrap().is_empty());
}

#[tokio::test]
async fn compact_on_a_legacy_mac_explains_the_required_update() {
    use agentstudio_gateway_contract::session_command_wire::CommandNotTakenReason;
    let (t, _) = setup_with_backend(Backend {
        expected_action: Some("compactSession"),
        command_reply: Some((
            SessionCommandOutcome::NotTaken {
                reason: CommandNotTakenReason::OlderRouter,
            },
            None,
        )),
        ..Default::default()
    });
    open(&t).await;
    let (status, body) = action(&t, "POST", "/compact", json!({})).await;
    assert_eq!(status, 409);
    assert_eq!(
        body["message"],
        "The Router there is older. Update it to use this."
    );
}

#[tokio::test]
async fn late_compact_refusal_stays_with_the_original_mac() {
    use agentstudio_gateway_contract::session_command_wire::CommandNotTakenReason;
    let (t,b) = setup_with_backend(Backend {
        directory:Some(serde_json::from_value(json!({"partial":true,"sessions":[
            {"sessionId":"ses_demo","machineId":"m","title":"Demo","endpoint":{"serviceId":"00000000-0000-0000-0000-000000000001","endpointId":"codex-local"}},
            {"sessionId":"ses_far","machineId":"far","machineLabel":"Garden","title":"Far","endpoint":{"serviceId":"00000000-0000-0000-0000-000000000002","endpointId":"claude-local"}}
        ]})).unwrap()),
        expected_action: Some("compactSession"),
        command_reply: Some((SessionCommandOutcome::NotTaken { reason: CommandNotTakenReason::OlderRouter }, None)),
        release_command:Some(tokio::sync::Notify::new()),
        ..Default::default()
    });
    open(&t).await;
    let pending = action(&t, "POST", "/compact", json!({}));
    tokio::pin!(pending);
    tokio::select! {biased; _=&mut pending=>panic!("reply was not held"), ()=std::future::ready(())=>{}}
    assert_eq!(b.commands.lock().unwrap().len(), 1);
    assert!(t.open_session("ses_far").await);
    assert_eq!(t.prompt_machine(Some("ses_far")), "Garden");
    b.release_command.as_ref().unwrap().notify_one();
    let (status, body) = pending.await;
    assert_eq!(status, 409);
    assert_eq!(
        body["message"],
        "The Router there is older. Update it to use this."
    );
}

#[tokio::test]
async fn reopening_needs_no_fresh_page_and_a_matching_ended_status_restarts_the_follow() {
    use agentstudio_gateway_contract::{
        observation_records::{EndReason, SessionObservation},
        session_command_wire::{SessionCommandResult, SessionCommandStatusArguments},
    };
    let (t, b) = setup_with_backend(Backend {
        expected_action: Some("reopenSession"),
        command_reply: Some((SessionCommandOutcome::CannotTellYet, None)),
        ..Default::default()
    });
    super::open(&t).await;
    let target = t.lock().focused.clone().unwrap();
    let generation = t.lock().generation;
    t.lock()
        .change_availability(&target, agstui_projection::AvailabilityEvent::Closed);
    t.apply_event(generation, SessionObservation::Ended(EndReason::StartAgain))
        .unwrap();
    assert!(t.reopen_chat("ses_demo").await.is_err());
    assert!(t.chat_closed("ses_demo"));
    let command_id = b.commands.lock().unwrap()[0].request["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    *b.status_reply.lock().unwrap() = Some(SessionCommandResult {
        command_id: command_id.clone(),
        outcome: SessionCommandOutcome::OnRecord { receipt: 42 },
        router_reply: Some(
            json!({"kind":"answered","outcome":{"kind":"onRecord","standing":"ended","eventNumber":42}}),
        ),
        returned_text: None,
    });
    t.check_status(SessionCommandStatusArguments {
        command_id,
        target: target.clone(),
    })
    .await;
    assert!(!t.chat_closed("ses_demo"));
    assert_eq!(t.may_follow(generation, &target), Some(true));
    assert_eq!(b.commands.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn archive_zero_list_calls() {
    let (t, backend) = ready("archiveSession", json!({"kind":"archived"})).await;
    let reads = backend.directory_reads.load(Ordering::SeqCst);
    assert_eq!(action(&t, "POST", "/archive", json!({})).await.0, 200);
    let (target, row) = t.listed("ses_demo").unwrap();
    assert_eq!(row.session_state.as_deref(), Some("ended"));
    assert!(t.chat_archived(&target));
    assert_eq!(backend.directory_reads.load(Ordering::SeqCst), reads);
}
