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
