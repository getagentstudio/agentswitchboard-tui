use super::*;

async fn dispatch(name: &str, args: Value) -> GatewayResponse {
    answer_workspace_tool(
        name,
        &args.to_string(),
        &GatewayScope::Endpoint(fixture_target().endpoint),
        Some(&InvalidReply::ParentPath),
        true,
        RequestId::Integer(1),
        CancellationToken::new(),
    )
    .await
}

#[tokio::test]
async fn start_options_require_the_same_workspace_as_create() {
    let args = |id: &str| json!({"endpoint":fixture_target().endpoint,"workspaceId":id});
    assert_eq!(
        dispatch(
            "session_start_options",
            args("01938a3e-7c2d-7a11-8b22-334455667755")
        )
        .await
        .status(),
        200
    );
    assert_envelope(
        dispatch(
            "session_start_options",
            args("01938a3e-7c2d-7a11-8b22-334455667756"),
        )
        .await,
        403,
        EnvelopeCode::ScopeDenied,
    )
    .await;
}

#[tokio::test]
async fn attachment_manifest_is_checked_before_forwarding() {
    let max = 64_u64 * 1024 * 1024;
    let name = "session_attachment_begin";
    let valid = json!({"target":fixture_target(),"requestId":"01938a3e-7c2d-7a11-8b22-334455667742","encodedLen":max,"name":"é".repeat(100),"mediaType":"image/png","sha256Hex":"f".repeat(64),"expiresAtMs":60000});
    for media in [
        "image/png",
        "image/jpeg",
        "image/webp",
        "image/gif",
        "application/pdf",
    ] {
        let mut args = valid.clone();
        args["mediaType"] = json!(media);
        assert_eq!(dispatch(name, args).await.status(), 200);
    }
    for (key, value) in [
        ("name", json!("")),
        ("name", json!(".")),
        ("name", json!("..")),
        ("name", json!("a/b")),
        ("name", json!(r"a\b")),
        ("name", json!("a\n")),
        ("name", json!("é".repeat(101))),
        ("mediaType", json!("")),
        ("mediaType", json!("image/foo")),
        ("mediaType", json!("image/png\r")),
        ("mediaType", json!("x".repeat(101))),
        ("sha256Hex", json!("a".repeat(63))),
        ("sha256Hex", json!("A".repeat(64))),
        ("sha256Hex", json!("g".repeat(64))),
        ("encodedLen", json!(0)),
        ("encodedLen", json!(2)),
        ("encodedLen", json!(max + 4)),
        ("encodedLen", json!(u64::MAX - 3)),
    ] {
        let mut args = valid.clone();
        args[key] = value;
        assert_envelope(dispatch(name, args).await, 400, EnvelopeCode::InvalidFrame).await;
    }
}
