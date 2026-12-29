//! Version two link to a daemon serving a first-catalog Router.
use crate::{
    fake_session_router::RouterFaults,
    live_link_scene::{FORTY, LiveLinkScene, OUTCOME_LIMIT, SceneClock, target},
};
use agentstudio_gateway::session::session_source::{DrivingCall, SessionSource};
use agentstudio_gateway_contract::session_command_wire::{
    CommandNotTakenReason, SessionCommandOutcome,
};
use agentstudio_link_quiche::LinkClock;
use serde_json::json;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_catalog_ends_compact_inline_and_staged_attachment_calls_without_status() {
    let mut scene = LiveLinkScene::start(
        RouterFaults {
            first_catalog: true,
            ..Default::default()
        },
        SceneClock::Manual,
    )
    .await;
    let source = scene
        .link_source()
        .with_command_driving(scene.clock.clone(), None);
    scene.connect().await;
    let now = scene.clock.now_unix_ms();
    let attachment =
        json!({"kind":"attachment","attachmentId":"01936b2e-1a2b-7c3d-8e4f-000000000090"});
    let prompt = |text: String| json!({"kind":"autoPrompt","parts":[{"kind":"text","text":text},attachment],"settings":{}});
    for (index, action) in [
        json!({"kind":"compactSession"}),
        prompt("describe".into()),
        prompt("a".repeat(400_000)),
    ]
    .into_iter()
    .enumerate()
    {
        let request = json!({"requestId":format!("01936b2e-1a2b-7c3d-8e4f-{index:012}"),"expiresAtMs":now+60_000,"action":action});
        let call = DrivingCall::Submit {
            target: target(FORTY),
            request: serde_json::from_value(request).unwrap(),
        };
        let result = tokio::select! {
            result=source.drive(call)=>result.unwrap(),
            ()=scene.guard.sleep_until(scene.guard.now().after(OUTCOME_LIMIT))=>panic!("command {index} waited for a clock tick"),
        };
        assert_eq!(
            result.outcome,
            SessionCommandOutcome::NotTaken {
                reason: CommandNotTakenReason::OlderRouter
            },
            "call {index}"
        );
        assert_eq!(scene.clock.now_unix_ms(), now);
        let seen = scene.router.snapshot();
        assert_eq!(seen.catalog_requests, 1);
        assert_eq!(seen.status_requests, 0);
        assert!(seen.calls.is_empty());
    }
}
