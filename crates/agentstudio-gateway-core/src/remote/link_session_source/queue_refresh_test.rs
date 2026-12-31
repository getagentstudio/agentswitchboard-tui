use super::super::{tests::ScriptedLink, *};
use crate::remote::{
    link_inspect_search::tests::{carried_reply, inspect_reply, live},
    link_page_calls::tests::{carried, fixture, target},
};
use agentstudio_gateway_contract::observation_records::{QueuePauseReason, TranscriptEvent};
use agentstudio_link_core::FollowEffect;
use agentstudio_link_wire::{ConnectionNumber, FollowStart, RouterFrame, RouterReadTool};
use serde_json::{Value, json};

#[tokio::test]
async fn opening_and_follow_use_authorized_queue_cuts_and_ignore_redacted_steps() {
    let mut link = ScriptedLink::new();
    let source = link.source.clone();
    let request = ObserveArguments {
        target: target(),
        timeout_seconds: 30,
        max_events: 50,
        max_bytes: 1024 * 1024,
        after_sequence: None,
        epoch: None,
    };
    let opening =
        tokio::spawn(async move { source.observe(request, CancellationToken::new()).await });
    let asked = link.page_asked().await;
    let mut page: Value = serde_json::from_str(&fixture("newest-page")).unwrap();
    let id = "01900000-0000-7000-8000-000000000001";
    page["body"]["openTurnId"] = json!("other-client");
    page["unreadableWaiting"] = json!(2);
    page["waitingPrompts"] = json!([{"requestId":id,"version":4,"order":1,"state":"paused","reason":"restarted","preview":{"text":"draft","cut":false}}]);
    link.hand_on(GatewayOutput::PagePublished {
        request: asked.request_id,
        connection: ConnectionNumber(1),
        page: carried(&page.to_string()),
    });
    let mut stream = opening.await.unwrap().unwrap();
    assert!(matches!(
        stream.next().await,
        Some(SessionObservation::History { .. })
    ));
    let Some(SessionObservation::History { record, .. }) = stream.next().await else {
        panic!("missing turn at cut")
    };
    assert_eq!(
        record.event,
        TranscriptEvent::TurnBaseline {
            open_turn_id: Some("other-client".into())
        }
    );
    assert!(matches!(
        stream.next().await,
        Some(SessionObservation::SnapshotEnd(_))
    ));
    let Some(SessionObservation::Live { record, .. }) = stream.next().await else {
        panic!("missing initial queue")
    };
    let TranscriptEvent::QueueSnapshot {
        entries,
        paused,
        unreadable_waiting,
    } = record.event
    else {
        panic!("wrong queue event")
    };
    assert_eq!(unreadable_waiting.unwrap().get(), 2);
    assert_eq!(entries[0].reason.as_deref(), Some("restarted"));
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].entry_id, id);
    assert_eq!(entries[0].preview, "draft");
    assert_eq!(entries[0].version.get(), 4);
    assert_eq!(paused, Some(QueuePauseReason::Unspecified));
    assert!(matches!(
        link.sent_since().as_slice(),
        [GatewayCommand::OpenFollow { .. }]
    ));
    link.hand_on(GatewayOutput::Follow(FollowEffect::OpenAttempt(
        FollowStart::After {
            position: EventNumber(41),
        },
    )));
    for (event, payload) in [
        (42, json!({"kind":"receiptStep"})),
        (
            43,
            json!({"kind":"receiptStatus","status":{"state":"pulledBack"}}),
        ),
    ] {
        let frame = json!({"kind":"event","record":{"payload":payload}});
        link.hand_on(GatewayOutput::LiveEvent {
            event: EventNumber(event),
            frame: RouterFrame::new(serde_json::to_vec(&frame).unwrap()).unwrap(),
        });
    }
    let read = tokio::spawn(async move { stream.next().await });
    let ask = link.page_asked().await;
    assert!(matches!(
        ask.query,
        PageQuery::RouterCall {
            tool: RouterReadTool::Inspect,
            ..
        }
    ));
    link.hand_on(GatewayOutput::PagePublished {
        request: ask.request_id,
        connection: ConnectionNumber(1),
        page: carried_reply(&inspect_reply("native/thread", live(43))),
    });
    let Some(SessionObservation::Live { record, .. }) = read.await.unwrap() else {
        panic!("missing refreshed queue")
    };
    assert!(
        matches!(record.event,TranscriptEvent::QueueSnapshot{entries,paused:None,unreadable_waiting:None} if entries.is_empty())
    );
    assert!(
        !link
            .sent_since()
            .iter()
            .any(|command| matches!(command, GatewayCommand::RequestPage(_)))
    );
}

#[tokio::test]
async fn start_options_need_no_session_even_for_the_first_page() {
    use crate::remote::link_session_addresses::FixedLinkSessions;
    use agentstudio_gateway_contract::session_commands_ext_wire::ClientTool;
    use tokio::sync::mpsc;
    let (sent, mut commands) = mpsc::unbounded_channel();
    let source = LinkSessionSource::<crate::ports::task_spawner::tests::TestSpawner>::new(
        Arc::new(move |cmd| {
            let _ = sent.send(cmd);
        }),
        stream::pending(),
        Arc::new(FixedLinkSessions::default()),
    );
    let call = ClientTool::SessionStartOptions {
        endpoint: target().endpoint,
        workspace_id: "01938a3e-7c2d-7a11-8b22-334455667741".into(),
    };
    let mut pending = std::pin::pin!(source.client_tool(call, CancellationToken::new()));
    assert!(futures_util::poll!(&mut pending).is_pending());
    let GatewayCommand::RequestStartOptions { arguments, .. } = commands.try_recv().unwrap() else {
        panic!("no session should be requested")
    };
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(arguments.as_bytes()).unwrap(),
        serde_json::json!({"workspaceId":"01938a3e-7c2d-7a11-8b22-334455667741"})
    );
}

#[tokio::test]
async fn activity_uses_one_admitted_page_without_opening_a_follow_and_drops_on_timeout() {
    use agentstudio_gateway_contract::session_activity::Activity;
    let mut link = ScriptedLink::new();
    let source = link.source.clone();
    let sample = tokio::spawn(async move {
        source
            .local_activity(target(), CancellationToken::new())
            .await
    });
    let ask = link.page_asked().await;
    assert_eq!(ask.session, super::super::tests::link_session());
    assert!(
        matches!(ask.query,PageQuery::RouterCall{tool:RouterReadTool::WaitingApprovals,arguments} if arguments.as_bytes()==br#"{"activity":true}"#)
    );
    link.hand_on(GatewayOutput::PagePublished {
        request: ask.request_id,
        connection: ConnectionNumber(1),
        page: carried(r#"{"state":"running","turnId":"busy","waiting":2}"#),
    });
    assert_eq!(
        sample.await.unwrap(),
        Activity::Running {
            turn_id: "busy".into(),
            waiting: Some(2)
        }
    );
    assert!(link.sent_since().is_empty());

    let source = link.source.clone();
    let sample = tokio::spawn(async move {
        source
            .local_activity(target(), CancellationToken::new())
            .await
    });
    let ask = link.page_asked().await;
    sample.abort();
    assert!(sample.await.unwrap_err().is_cancelled());
    assert!(super::super::tests::cancels(
        &link.sent_since(),
        ask.request_id
    ));
    let source = Arc::get_mut(&mut link.source).unwrap();
    source.version = agentstudio_link_wire::WireVersion(1);
    assert_eq!(
        source
            .local_activity(target(), CancellationToken::new())
            .await,
        Activity::Unknown
    );
    assert!(link.sent_since().is_empty());
}

#[tokio::test]
async fn recovery_assembles_the_observed_cut_with_one_newest_over_the_link() {
    use crate::service::{
        GatewayCallOutcome, GatewayService, GatewayToolCall, gateway_service::ObservationOptions,
    };
    use crate::session::{gateway_scope::GatewayScope, page_service::ReadLimits};
    use agentstudio_gateway_contract::{
        local_gateway_wire::RequestId as CallId,
        session_read_wire::RecoveryObservation,
        session_read_wire::{PageSelector, ReadPageArguments},
    };
    let mut session = target();
    session.endpoint.endpoint_id = "claude-local".into();
    let mut link = ScriptedLink::with_target(Default::default(), session.clone());
    let service = GatewayService::new(
        link.source.clone(),
        GatewayScope::Single(session.clone()),
        ReadLimits::CANDIDATE,
        Arc::new(crate::manual_clock_test::ManualLinkClock::at_unix_ms(1)),
    );
    let request = RecoveryObservation {
        observe: ObserveArguments {
            target: session.clone(),
            timeout_seconds: 30,
            max_events: 4096,
            max_bytes: 1048576,
            after_sequence: None,
            epoch: None,
        },
        page: ReadPageArguments {
            target: session.clone(),
            selector: PageSelector::Newest,
            message_limit: 10,
            max_bytes: 400 * 1024,
        },
    };
    let call = GatewayToolCall {
        id: CallId::Integer(1),
        raw_arguments: serde_json::value::to_raw_value(&request).unwrap(),
        tool_name: "events_observe".into(),
        accepts_event_stream: true,
        raw_request_bytes: 0,
    };
    let opening = service.dispatch_with_observation_options(
        call,
        CancellationToken::new(),
        true,
        ObservationOptions {
            waiting_details: true,
            turn_events: true,
        },
    );
    tokio::pin!(opening);
    assert!(futures_util::poll!(&mut opening).is_pending());
    let sent = link.sent_since();
    let [GatewayCommand::RequestPage(ask)] = sent.as_slice() else {
        panic!("expected a single newest page")
    };
    let PageQuery::RouterCall { arguments, .. } = &ask.query else {
        panic!("not a Router page")
    };
    assert_eq!(
        serde_json::from_slice::<Value>(arguments.as_bytes()).unwrap()["selector"]["kind"],
        "newest"
    );
    let mut page: Value = serde_json::from_str(&fixture("newest-page")).unwrap();
    page["body"]["older"] = json!({"kind":"exhausted"});
    let text = "界".repeat(40_000);
    page["body"]["items"][0]["body"]["body"]["text"]["text"] = json!(text);
    link.hand_on(GatewayOutput::PagePublished {
        request: ask.request_id,
        connection: ConnectionNumber(1),
        page: carried(&page.to_string()),
    });
    let outcome = tokio::select! {
        biased;
        result=&mut opening=>result,
        command=link.next_command()=>{
            assert!(matches!(command,GatewayCommand::OpenFollow{after:EventNumber(41),..}));
            panic!("the sole page was not enough to finish opening");
        }
    };
    let GatewayCallOutcome::Observation(mut frames) = outcome else {
        panic!("no observation")
    };
    let mut raw = String::new();
    let mut count = 0;
    loop {
        let frame = frames.next().await.unwrap();
        assert!(
            frame.json_data.len()
                <= agentstudio_gateway_contract::local_gateway_wire::MAX_ITEM_FRAME_BYTES
        );
        raw.push_str(&serde_json::from_str::<String>(&frame.json_data).unwrap());
        count += 1;
        if frame.event == "recoveryEnd" {
            break;
        }
        assert_eq!(frame.event, "recoveryPart");
    }
    assert!(count > 1);
    let result: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(result["target"], json!(session));
    assert_eq!(result["page"]["asOf"]["event"], "41");
    assert_eq!(result["page"]["pinId"], page["body"]["pinId"]);
    assert_eq!(
        result["page"]["messages"][0]["items"],
        page["body"]["items"]
    );
    let baseline = frames.next().await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&baseline.json_data).unwrap()["record"]["event"]["openTurnId"],
        "turn-a"
    );
    assert_eq!(frames.next().await.unwrap().event, "snapshotEnd");
    assert!(matches!(
        link.sent_since().as_slice(),
        [GatewayCommand::OpenFollow {
            after: EventNumber(41),
            ..
        }]
    ));
}
