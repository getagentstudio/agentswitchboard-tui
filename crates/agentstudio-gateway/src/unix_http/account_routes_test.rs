use super::*;
#[tokio::test]
async fn account_switch_validates_scope_and_intent_before_dispatch() {
    let ext = FixtureWorkspaceExt::new(
        Arc::new(FixtureSessionSource::default()),
        Arc::new(agentstudio_link_quiche::ManualLinkClock::at_unix_ms(0)),
    )
    .unwrap();
    let mut args = json!({"target":fixture_target(),"requestId":"01938a3e-7c2d-7a11-8b22-334455667743","targetProfileId":"demo","timing":"atTurnEnd"});
    let tool = "session_account_switch";
    let (status, body) = call(tool, args.clone(), Some(&ext), true).await;
    assert_eq!(status, 200);
    assert_eq!(body, json!({"kind":"olderRouter"}));
    for invalid in ["", " ", "bad\nname", &"x".repeat(129)] {
        let mut bad = args.clone();
        bad["targetProfileId"] = json!(invalid);
        assert_eq!(call(tool, bad, Some(&ext), true).await.0, 400);
    }
    args["requestId"] = json!("01938a3e-7c2d-4a11-8b22-334455667743");
    assert_eq!(call(tool, args.clone(), Some(&ext), true).await.0, 400);
    args["target"]["endpoint"]["endpointId"] = json!("other");
    assert_eq!(call(tool, args.clone(), Some(&ext), true).await.0, 403);
    assert_eq!(
        call(
            "session_account_options",
            json!({"target":args["target"]}),
            Some(&ext),
            true
        )
        .await
        .0,
        403
    );
}
