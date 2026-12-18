use super::*;
use crate::fixture::{
    fixture_session_source::{FixtureSessionSource, fixture_target},
    fixture_workspace_ext::FixtureWorkspaceExt,
    read_clock::ReadClock,
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Arc;

async fn call(
    tool: &str,
    args: Value,
    ext: Option<&dyn SessionWorkspaceExtSource>,
    structured: bool,
) -> (u16, Value) {
    let reply = answer_workspace_tool(
        tool,
        &args.to_string(),
        &GatewayScope::Endpoint(fixture_target().endpoint),
        ext,
        structured,
        RequestId::Integer(1),
        CancellationToken::new(),
    )
    .await;
    let status = reply.status().as_u16();
    let body = reply.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&body).unwrap();
    (status, body["result"]["structuredContent"].clone())
}

#[tokio::test]
async fn missing_extension_never_reports_support_or_local_files() {
    let (status, cap) = call(
        "session_capabilities",
        json!({"target":fixture_target()}),
        None,
        false,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(cap["status"], "unavailable");
    let (_, files) = call(
        "session_fs_find",
        json!({"target":fixture_target(),"query":"","limit":40}),
        None,
        false,
    )
    .await;
    assert_eq!(files["reason"], "capabilityUnavailable");
}

#[tokio::test]
async fn scope_and_driver_override_an_extensions_claim() {
    let fixture = FixtureWorkspaceExt::new(
        Arc::new(FixtureSessionSource::default()),
        ReadClock::Manual(Default::default()),
    )
    .unwrap();
    let mut target = fixture_target();
    for enabled in [false, true] {
        let (_, reply) = call(
            "session_capabilities",
            json!({"target":target}),
            Some(&fixture),
            enabled,
        )
        .await;
        assert_eq!(reply["capabilities"]["supportsStructuredStaging"], enabled);
    }
    target.endpoint.endpoint_id = "other".into();
    assert_eq!(
        call(
            "session_capabilities",
            json!({"target":target}),
            Some(&fixture),
            true
        )
        .await
        .0,
        403
    );
    assert_eq!(
        call(
            "session_fs_find",
            json!({"target":target,"limit":1,"query":""}),
            Some(&fixture),
            true
        )
        .await
        .0,
        403
    );
}

#[tokio::test]
async fn create_checks_identity_access_and_paths_before_dispatch() {
    let valid = json!({"operationId":"01938a3e-7c2d-7a11-8b22-334455667742","targetMachineId":"01938a3e-7c2d-7a11-8b22-334455667741",
    "endpoint":fixture_target().endpoint,"agentProgram":"claude","workingDirectory":"/workspace/demo","access":"writeRestricted","mode":"code","workRoots":[],"delegate":false});
    assert_eq!(
        call("session_create", valid.clone(), None, false).await.1["reason"],
        "capabilityUnavailable"
    );
    for (field, value) in [
        ("delegate", json!(true)),
        ("operationId", json!("01938A3E-7c2d-7a11-8b22-334455667742")),
        ("workspaceId", json!("01938a3e-7c2d-4a11-8b22-334455667742")),
        ("targetMachineId", json!("bad")),
        ("mode", json!(" BYPASS_PERMISSIONS ")),
        ("mode", json!("a".repeat(129))),
        ("workingDirectory", json!("relative")),
        ("workingDirectory", json!("/tmp/../etc")),
        ("workRoots", json!(["/x/../y"])),
        ("workRoots", json!(vec!["/x"; 65])),
        ("model", json!("\0")),
    ] {
        let mut args = valid.clone();
        args[field] = value;
        assert_eq!(
            call("session_create", args, None, false).await.1["reason"],
            "invalidArguments",
            "{field}"
        );
    }
    let mut other = valid;
    other["endpoint"]["endpointId"] = json!("other");
    assert_eq!(call("session_create", other, None, false).await.0, 403);
}

#[tokio::test]
async fn file_queries_count_bytes_and_bound_results() {
    for (query, limit, expected) in [
        ("é".repeat(128), 100, "capabilityUnavailable"),
        ("a".into(), 0, "invalidArguments"),
        ("a".into(), 101, "invalidArguments"),
        ("é".repeat(129), 1, "invalidArguments"),
        ("\0".into(), 1, "invalidArguments"),
    ] {
        let (_, answer) = call(
            "session_fs_find",
            json!({"target":fixture_target(),"query":query,"limit":limit}),
            None,
            false,
        )
        .await;
        assert_eq!(answer["reason"], expected);
    }
}

#[test]
fn file_results_are_strictly_relative() {
    for path in [
        "",
        "/outside",
        "../x",
        "src/../file",
        "src//file",
        "src/./file",
        "a\0b",
        "C:\\tmp",
        "file:///local",
    ] {
        assert!(!relative_entry(path), "{path}");
    }
    assert!(relative_entry("src/main.rs"));
}

#[tokio::test]
async fn creating_from_the_second_catalog_registers_a_searchable_session() {
    let fixture = FixtureWorkspaceExt::new(
        Arc::new(FixtureSessionSource::default()),
        ReadClock::Manual(Default::default()),
    )
    .unwrap();
    let mut target = fixture_target();
    target.session_id = "ses_fixture_second".into();
    let (_, catalog) = call(
        "session_capabilities",
        json!({"target":target}),
        Some(&fixture),
        true,
    )
    .await;
    let create = &catalog["capabilities"]["createTarget"];
    let arguments = json!({
        "operationId":"01938a3e-7c2d-7a11-8b22-334455667742",
        "targetMachineId":create["targetMachineId"],
        "workspaceId":create["workspaceId"],
        "endpoint":create["endpoint"],
        "agentProgram":create["agentProgram"],
        "workingDirectory":create["defaultWorkingDirectory"],
        "access":create["defaultAccess"],
        "mode":create["defaultMode"],
        "workRoots":[],
        "delegate":false,
    });
    let (status, created) = call("session_create", arguments, Some(&fixture), true).await;
    assert_eq!(status, 200);
    assert_eq!(created["status"], "created");
    let child = &created["target"];
    assert_ne!(child["sessionId"], target.session_id);
    let (_, child_catalog) = call(
        "session_capabilities",
        json!({"target":child}),
        Some(&fixture),
        true,
    )
    .await;
    assert_eq!(
        child_catalog["capabilities"]["createTarget"]["workspaceId"],
        "01938a3e-7c2d-7a11-8b22-334455667756"
    );
    let (_, answer) = call(
        "session_fs_find",
        json!({"target":child,"query":"main","limit":1}),
        Some(&fixture),
        true,
    )
    .await;
    assert_eq!(
        answer,
        json!({"status":"ready","entries":[{"path":"src/main.rs","entryType":"file"}],"truncated":false})
    );
}
