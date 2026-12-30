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

struct RestartingCatalog(std::sync::atomic::AtomicBool);
impl SessionWorkspaceExtSource for RestartingCatalog {
    fn start_machine(&self) -> Option<workspace_ids::MachineId> {
        InvalidReply::ParentPath.start_machine()
    }
    fn admits_workspace(&self, machine: &workspace_ids::MachineId, id: &str) -> bool {
        InvalidReply::ParentPath.admits_workspace(machine, id)
    }
    fn create_session(
        &self,
        _: SessionCreateArguments,
        _: CancellationToken,
    ) -> BoxFuture<'_, SessionCreateReply> {
        panic!("loading choices must never start a session")
    }
    fn client_tool(
        &self,
        tool: ClientTool,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<Value, SessionSourceError>> {
        assert!(matches!(tool, ClientTool::SessionStartOptions { .. }));
        let cold = self.0.swap(true, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move {
            let mut agent = json!({"agentProgram":"claude","endpoint":{"serviceId":"current","endpointId":"claude-local"},"models":[],"modes":[],"catalogue":"none"});
            if !cold {
                agent["models"] = json!([{"id":"h","name":"Haiku","efforts":["high"]}]);
                agent["modes"] = json!([{"id":"default","name":"Manual"}]);
                agent["catalogue"] = json!("lastSeen");
            }
            Ok(
                json!({"agents":[agent],"folders":[if cold{"/new"}else{"/old"}],"foldersTruncated":false}),
            )
        })
    }
}

#[tokio::test]
async fn one_gateway_remembers_the_catalog_across_a_router_restart() {
    let service = GatewayService::new(
        CapabilitySource { structured: true },
        GatewayScope::Endpoint(fixture_target().endpoint),
        ReadLimits::CANDIDATE,
        Arc::new(agentstudio_link_quiche::ManualLinkClock::at_unix_ms(0)),
    )
    .with_workspace_ext_source(RestartingCatalog(Default::default()));
    for (id, folder) in [(1, "/old"), (2, "/new")] {
        let args=json!({"endpoint":fixture_target().endpoint,"workspaceId":"01938a3e-7c2d-7a11-8b22-334455667755"}).to_string();
        let call = GatewayToolCall {
            id: RequestId::Integer(id),
            tool_name: "session_start_options".into(),
            raw_request_bytes: args.len(),
            raw_arguments: serde_json::value::RawValue::from_string(args).unwrap(),
            accepts_event_stream: false,
        };
        let response = into_http(
            service
                .dispatch_tool_call(call, CancellationToken::new())
                .await,
        );
        assert_eq!(response.status(), 200);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let reply: Value = serde_json::from_slice(&body).unwrap();
        let data = &reply["result"]["structuredContent"];
        assert_eq!(data["folders"], json!([folder]));
        assert_eq!(data["agents"][0]["models"][0]["name"], "Haiku");
        assert_eq!(data["agents"][0]["modes"][0]["name"], "Manual");
        assert_eq!(data["agents"][0]["catalogue"], "lastSeen");
    }
}

#[tokio::test]
async fn side_tools_require_scoped_targets_and_dispatch_over_the_gateway() {
    let fixture = FixtureWorkspaceExt::new(
        Arc::default(),
        Arc::new(agentstudio_link_quiche::ManualLinkClock::at_unix_ms(0)),
    )
    .unwrap();
    let call_side = |name: &'static str, args| call(name, args, Some(&fixture), true);
    let request =
        json!({"target":fixture_target(),"requestId":"01938a3e-7c2d-7a11-8b22-334455667742"});
    let mut ask = request.clone();
    ask["question"] = json!("Explain the diff");
    let mut wrong = ask.clone();
    wrong["target"]["endpoint"]["endpointId"] = json!("unlisted");
    assert_envelope(
        dispatch("session_side_question", wrong).await,
        403,
        EnvelopeCode::ScopeDenied,
    )
    .await;
    let mut blank = ask.clone();
    blank["question"] = json!("   ");
    assert_envelope(
        dispatch("session_side_question", blank).await,
        400,
        EnvelopeCode::InvalidFrame,
    )
    .await;
    assert_eq!(
        call_side("session_side_question", ask).await.1["outcome"],
        "running"
    );
    assert_eq!(
        call_side("session_side_question_cancel", request.clone())
            .await
            .1["reason"],
        "cancelled"
    );
    assert_eq!(
        call_side("session_side_question_status", request.clone())
            .await
            .1["reason"],
        "cancelled"
    );
    let fork = call_side("session_side_fork", request.clone()).await.1;
    let child = json!({"target":fork["child"],"requestId":"01938a3e-7c2d-7a11-8b22-334455667743","leaseId":fork["leaseId"]});
    assert_eq!(
        call_side("session_side_keep", child.clone()).await.1["kept"]["session"],
        fork["child"]
    );
    assert_eq!(
        call_side("session_side_dispose", child).await.1["kind"],
        "refused"
    );
}
