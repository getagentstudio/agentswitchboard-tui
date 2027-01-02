use super::{ClientTool, SessionCreateArguments, SessionCreateReply};
use serde_json::json;

#[test]
fn creation_wire_keeps_the_endpoint_separate_and_cannot_spell_full_access() {
    let endpoint =
        json!({"serviceId":"00000000-0000-4000-8000-000000000001","endpointId":"claude-local"});
    let mut args = json!({
        "endpoint":endpoint,"targetMachineId":"01938a3e-7c2d-7a11-8b22-334455667741",
        "operationId":"01938a3e-7c2d-7a11-8b22-334455667742",
        "agentProgram":"claude","workingDirectory":"/workspace/demo","access":"writeRestricted",
        "mode":"code","workRoots":[],"delegate":false
    });
    let decoded: SessionCreateArguments = serde_json::from_value(args.clone()).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), args);
    args["access"] = json!("fullAccess");
    assert!(serde_json::from_value::<SessionCreateArguments>(args).is_err());
    let created = json!({"status":"created","target":{"endpoint":endpoint,"sessionId":"child"},"centralSessionId":"01938a3e-7c2d-7a11-8b22-334455667743","providerEndpoint":endpoint});
    let reply: SessionCreateReply = serde_json::from_value(created.clone()).unwrap();
    assert_eq!(serde_json::to_value(reply).unwrap(), created);
}

#[test]
fn unknown_request_fields_and_mixed_outcomes_are_rejected() {
    let target = json!({"endpoint":{"serviceId":"00000000-0000-4000-8000-000000000001","endpointId":"claude-local"},"sessionId":"s"});
    assert!(
        serde_json::from_value::<ClientTool>(
            json!({"tool":"session_files_find","arguments":{"target":target,"kind":"any","limit":1,"query":"","source":"/local"}})
        )
        .is_err()
    );
    let refusal = json!({"status":"refused","reason":"operationConflict","detail":"conflict","target":target});
    assert!(serde_json::from_value::<SessionCreateReply>(refusal).is_err());
}

#[test]
fn every_client_tool_exports_its_request_and_routed_reply() {
    let frames: serde_json::Value =
        serde_json::from_str(include_str!("../contract/local-frames.json")).unwrap();
    let resolve = |node: &serde_json::Value| {
        let path = node["$ref"].as_str().unwrap().strip_prefix('#').unwrap();
        frames.pointer(path).unwrap()
    };
    let tools = resolve(&frames["properties"]["client_tool"]);
    let live = json!(schemars::schema_for!(ClientTool));
    assert_eq!(tools["oneOf"], live["oneOf"]);
    for request in live["oneOf"].as_array().unwrap() {
        let tool = request["properties"]["tool"]["const"].as_str().unwrap();
        let (key, payload) = match tool {
            "session_account_options" => (tool, "SessionAccountOptions"),
            "session_account_switch" => (tool, "SessionAccountSwitchOutcome"),
            "session_capabilities" => ("session_capabilities_reply", "SessionCapabilities"),
            "session_start_options" => (tool, "StartOptions"),
            "session_files_find" => (tool, "FileResults"),
            "session_settings_change" => (tool, "SettingsChange"),
            "session_attachment_begin"
            | "session_attachment_append"
            | "session_attachment_cancel" => ("session_attachment_stage", "StageResponse"),
            "session_attachment_finalize" => (tool, "CommandResponse"),
            "session_side_question" => (tool, "SideQuestionReply"),
            "session_side_question_cancel" => (tool, "SideQuestionReply"),
            "session_side_question_status" => (tool, "SideQuestionReply"),
            "session_side_fork" => (tool, "SideFork"),
            "session_side_keep" => (tool, "SideKeep"),
            "session_side_dispose" => (tool, "SideDispose"),
            _ => panic!("no reply contract for {tool}"),
        };
        let reply = &frames["properties"][key];
        assert!(reply.is_object(), "missing {key} for {tool}");
        let routes = &resolve(reply)["anyOf"];
        assert_eq!(routes[0]["$ref"], "#/$defs/Compatibility");
        let body = &routes[1];
        let expected = format!("#/$defs/{payload}");
        assert!(
            body["$ref"] == expected || resolve(body)["anyOf"][0]["$ref"] == expected,
            "{tool}"
        );
        assert!(frames["$defs"][payload].is_object(), "{tool}");
    }
}
