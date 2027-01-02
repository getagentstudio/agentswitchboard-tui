use super::*;

const MACHINE: &str = "01a22cde-9655-7901-9dfd-3bd58f3bab84";

fn session() -> SessionRef {
    SessionRef {
        session_id: "session-a".to_owned(),
        history: 3,
    }
}

fn arguments(json: &str) -> RouterCallArguments {
    RouterCallArguments::new(json.as_bytes().to_vec()).unwrap()
}

#[test]
fn a_page_call_gets_the_daemons_address_version_and_a_budget_that_fits_a_page_room() {
    let request = router_request(
        RouterReadTool::Page,
        &arguments(r#"{"selector":{"kind":"newest"},"limit":20,"maxBytes":9999999}"#),
        MACHINE,
        &session(),
    )
    .unwrap();

    assert_eq!(request["address"], read_address(MACHINE, &session()));
    assert_eq!(request["address"]["attachmentGeneration"], 3);
    assert_eq!(request["readVersion"], READ_CONTRACT_VERSION);
    assert_eq!(request["maxBytes"], ROUTER_PAGE_REPLY_BYTES);
}

#[test]
fn a_search_names_the_daemons_machine_not_a_session() {
    let request = router_request(
        RouterReadTool::Search,
        &arguments(r#"{"selector":{"kind":"words","words":"parser"},"limit":10}"#),
        MACHINE,
        &session(),
    )
    .unwrap();

    assert_eq!(request["machineId"], MACHINE);
    assert!(request.get("address").is_none());
}

#[test]
fn arguments_naming_an_owned_field_or_not_the_routers_request_never_reach_the_router() {
    let owned = router_request(
        RouterReadTool::Page,
        &arguments(r#"{"address":{},"selector":{"kind":"newest"},"limit":20,"maxBytes":1}"#),
        MACHINE,
        &session(),
    );
    let malformed = router_request(
        RouterReadTool::Page,
        &arguments(r#"{"selector":{"kind":"newest"},"limit":0,"maxBytes":1}"#),
        MACHINE,
        &session(),
    );
    let not_object = router_request(RouterReadTool::Page, &arguments("[1]"), MACHINE, &session());

    assert_eq!(owned, Err(CallRefusal::OwnedField));
    assert_eq!(malformed, Err(CallRefusal::NotTheRoutersRequest));
    assert_eq!(not_object, Err(CallRefusal::NotAnObject));
}

#[test]
fn a_page_reply_becomes_its_items_as_the_routers_bytes_then_the_reply_without_them() {
    // Arrange: two items with spacing and key order a re-encoding would change.
    let item_one = r#"{"id":"i1", "order":"1","body":{"z":1,"a":2}}"#;
    let item_two = r#"{"id":"i2","order":"2"}"#;
    let reply = format!(
        r#"{{"kind":"ok","address":{{"machineId":"m","sessionId":"s","attachmentGeneration":3}},"waitingPrompts":[],"body":{{"pinId":"p","historyId":"h","asOf":"9","items":[{item_one},{item_two}],"older":{{"kind":"exhausted"}},"newer":{{"kind":"exhausted"}}}}}}"#
    );

    // Act
    let answer = link_answer(&reply);

    // Assert
    let items: Vec<&[u8]> = answer.items.iter().map(RouterFrame::as_bytes).collect();
    assert_eq!(items, vec![item_one.as_bytes(), item_two.as_bytes()]);
    let PageEnd::Answered { item_count, reply } = answer.end else {
        panic!("an answered ending");
    };
    assert_eq!(item_count, 2);
    let kept: serde_json::Value = serde_json::from_slice(reply.as_bytes()).unwrap();
    assert_eq!(kept["kind"], "ok");
    assert_eq!(kept["body"]["pinId"], "p");
    assert_eq!(kept["body"]["asOf"], "9");
    assert!(
        kept["body"].get("items").is_none(),
        "items travel only as page items"
    );
}

#[test]
fn the_routers_refusal_becomes_not_admitted_with_nothing_added() {
    for reply in [
        r#"{"kind":"ending","ending":{"kind":"refused"}}"#,
        r#"{"kind":"preTargetEnding","ending":{"kind":"refused"}}"#,
    ] {
        let answer = link_answer(reply);

        assert!(answer.items.is_empty());
        assert_eq!(
            answer.end,
            PageEnd::Refused {
                reason: PageRefusalReason::NotAdmitted
            }
        );
    }
}

#[test]
fn an_authorized_ending_is_answered_and_a_garbled_reply_is_a_bad_frame() {
    let start_again = link_answer(
        r#"{"kind":"ending","ending":{"kind":"authorized","ending":{"kind":"startAgain","reason":"runRestarted"}}}"#,
    );
    let garbled = link_answer("not json");

    assert!(matches!(
        start_again.end,
        PageEnd::Answered { item_count: 0, .. }
    ));
    assert_eq!(
        garbled.end,
        PageEnd::Failed {
            reason: PageFailureReason::BadFrame
        }
    );
}

#[test]
fn client_reads_use_the_pinned_contract_and_only_session_reads_have_an_address() {
    for (tool, name, args) in [
        (
            RouterReadTool::AccountOptions,
            "session_account_options",
            serde_json::json!({}),
        ),
        (
            RouterReadTool::Capabilities,
            "session_capabilities",
            serde_json::json!({}),
        ),
        (
            RouterReadTool::StartOptions,
            "session_start_options",
            serde_json::json!({"workspaceId":MACHINE}),
        ),
        (
            RouterReadTool::FilesFind,
            "session_files_find",
            serde_json::json!({"query":"abc","kind":"any","limit":100}),
        ),
    ] {
        let body =
            router_request(tool, &arguments(&args.to_string()), MACHINE, &session()).unwrap();
        assert_eq!(body["readVersion"], 3);
        assert_eq!(http_tool(tool).name(), name);
        assert_eq!(
            body.get("address").is_some(),
            tool != RouterReadTool::StartOptions
        );
        assert_eq!(
            router_request(tool, &arguments(r#"{"address":{}}"#), MACHINE, &session()),
            Err(CallRefusal::OwnedField)
        );
    }
    for limit in [0, 101] {
        let args = serde_json::json!({"query":"","kind":"any","limit":limit});
        assert_eq!(
            router_request(
                RouterReadTool::FilesFind,
                &arguments(&args.to_string()),
                MACHINE,
                &session()
            ),
            Err(CallRefusal::NotTheRoutersRequest)
        );
    }
}
