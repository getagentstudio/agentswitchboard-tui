use central_link_protocol::person_link_rpc::PersonSessionSummary;
use serde_json::json;

fn summary(index: usize, machine: &str, id: &str) -> PersonSessionSummary {
    serde_json::from_value(json!({
        "centralSessionId": format!("01938a3e-7c2d-7a11-8b22-33445566{index:04x}"),
        "readAddress": { "machineId": machine, "sessionId": id },
        "attachmentGeneration": index,
        "workspaceId": "01938a3e-7c2d-7a11-8b22-334455667755",
        "agentProgram": "claude", "title": format!("parser {index}"),
        "sessionState": "active", "registeredAt": "2026-12-10T00:00:00.000Z",
        "settledAt": null,
    }))
    .unwrap()
}

#[test]
fn machine_list_has_no_guessed_endpoint_without_staged_authority() {
    use crate::session::gateway_scope::{GatewayScope, SessionRoutes};
    let routes = SessionRoutes {
        scope: GatewayScope::machine(
            "01900000-0000-7000-8000-000000000050".into(),
            ["claude-local".into()].into(),
        )
        .unwrap(),
    };
    let row = super::PersonLinkSessionList::<crate::remote::person_link_settings::PersonLinkUrl>::listed_session(
        &routes,
        &summary(1, "01938a3e-7c2d-7a11-8b22-334455667741", "a"),
    );
    assert_eq!(row.session_id, "a");
    assert_eq!(row.endpoint, None);
    assert_eq!(
        row.workspace_id.as_deref(),
        Some("01938a3e-7c2d-7a11-8b22-334455667755")
    );
}
