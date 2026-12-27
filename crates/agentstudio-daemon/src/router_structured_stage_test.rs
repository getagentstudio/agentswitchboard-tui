//! The real daemon bridge must preserve the gateway manifest and byte offsets at the Router.
use super::{
    CommandAnswer, CommandCallKind, StubAnswer, answered, call, harness, key, piece, stub_router,
    ticket,
};
use agentstudio_gateway::session::command_requests::{
    DrivingKind, read_command_request, stage_manifest,
};
use agentstudio_link_core::StagePiecePlan;
use agentstudio_link_quiche::ScriptedSource;
use serde_json::json;

#[tokio::test]
async fn structured_parts_arrive_as_utf8_appends_at_exact_byte_offsets() {
    let request = json!({
        "requestId": "01938a3e-7c2d-7a11-8b22-334455667742",
        "action": {
            "kind": "queuePrompt",
            "parts": [
                {"kind": "text", "text": "x".repeat(16384)},
                {"kind":"attachment","attachmentId":"01938a3e-7c2d-7a11-8b22-334455667743"},
                {"kind": "text", "text": "界".repeat(140_000)}
            ]
        }
    });
    let raw = request.as_object().unwrap();
    let DrivingKind::Prompt(prompt) = read_command_request(raw).unwrap().kind else {
        panic!("prompt")
    };
    let manifest = String::from_utf8(stage_manifest(raw, &prompt)).unwrap();
    let expected = "x".repeat(16384) + &"界".repeat(140_000);
    let staged = prompt.text.as_deref().unwrap();
    let plan = StagePiecePlan::for_text(staged);
    let staging = r#"{"kind":"pieceTaken"}"#;
    let mut router = stub_router(StubAnswer::Content(staging.into())).await;
    let mut harness = harness(router.address);
    let begin = call(CommandCallKind::StageBegin, &manifest);
    assert_eq!(
        harness
            .bridge
            .call_command_on(key(1), &begin, Some(&ticket())),
        CommandAnswer::Later
    );
    assert_eq!(harness.next_answer().await.1, answered(staging));
    let begin = router.seen.recv().await.unwrap();
    assert_eq!(begin.body["params"]["name"], "session_command_stage_begin");
    let args = &begin.body["params"]["arguments"];
    assert_eq!(args["mediaType"], "text/plain");
    assert_eq!(args["encodedLen"], expected.len());
    assert_eq!(args["isText"], true);
    let mut body = String::new();
    let mut seq = 0;
    let mut offset = 0;
    while let Some(len) = plan.piece_at(offset) {
        assert!((1..=16384).contains(&len));
        if seq == 0 {
            assert_eq!(len, 16384);
        }
        let bytes = &staged.as_bytes()[offset..offset + len];
        offset += len;
        let command = key(10 + u64::from(seq));
        assert_eq!(
            harness
                .bridge
                .append_stage_piece_on(command, &piece(seq, bytes), Some(&ticket())),
            CommandAnswer::Later
        );
        assert_eq!(harness.next_answer().await, (command, answered(staging)));
        let seen = router.seen.recv().await.unwrap();
        assert_eq!(seen.body["params"]["name"], "session_command_stage_append");
        let append = &seen.body["params"]["arguments"];
        assert_eq!(append["offset"], body.len());
        assert_eq!(append["stageId"], "stage-1");
        body.push_str(append["piece"].as_str().unwrap());
        assert_eq!(body.len(), offset);
        seq += 1;
    }
    assert_eq!(body, expected);
    assert_eq!(
        args["attachments"],
        json!(["01938a3e-7c2d-7a11-8b22-334455667743"])
    );
    let finalize = call(CommandCallKind::StageFinalize, r#"{"stageId":"stage-1"}"#);
    assert_eq!(
        harness
            .bridge
            .call_command_on(key(100), &finalize, Some(&ticket())),
        CommandAnswer::Later
    );
    harness.next_answer().await;
    let seen = router.seen.recv().await.unwrap();
    assert_eq!(
        seen.body["params"]["name"],
        "session_command_stage_finalize"
    );
    assert_eq!(seen.body["params"]["arguments"]["stageId"], "stage-1");
    assert!(
        harness
            .bridge
            .commands
            .progress
            .lock()
            .unwrap()
            .cursors
            .is_empty()
    );
}
