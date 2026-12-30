use super::draft_failure_reason;

#[test]
fn only_draft_failures_translate_the_host_envelope() {
    let raw = r#"Error: UnexpectedStatus: 409: {"error":"Turn running"}"#;
    for title in [
        None,
        Some("Fork session"),
        Some("Failed to load messages"),
        Some("Failed to switch model"),
    ] {
        assert_eq!(draft_failure_reason(title, raw), None);
    }
    for title in [
        "Failed to send prompt",
        "Creating a session failed",
        "Failed to set up session",
    ] {
        for message in [
            raw,
            r#"Transport: declared error 400: {"error":{"message":"Turn running"}}"#,
        ] {
            assert_eq!(
                draft_failure_reason(Some(title), message).as_deref(),
                Some("Turn running")
            );
        }
    }
}

#[test]
fn a_draft_keeps_its_reason_but_never_displays_a_bare_status() {
    let title = Some("Failed to send prompt");
    for code in [
        "declared error 409",
        "Transport: declared error 403",
        "UnexpectedStatus: 502",
        "Transport: UnexpectedStatus: 502",
        "404",
        "UnexpectedStatus: 409: {",
    ] {
        assert_eq!(
            draft_failure_reason(title, code).as_deref(),
            Some(agstui_opencode_transport::REQUEST_FAILED)
        );
    }
    for reason in [
        "409 files changed",
        "The Mac went offline.",
        "The agent declined.",
        "200",
    ] {
        assert_eq!(draft_failure_reason(title, reason).as_deref(), Some(reason));
    }
}
