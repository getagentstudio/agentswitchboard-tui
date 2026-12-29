#[test]
fn unmapped_status_codes_never_replace_a_reported_reason() {
    for code in [
        "declared error 409",
        "Transport: declared error 403",
        "UnexpectedStatus: 502",
        "Transport: UnexpectedStatus: 502",
        "404",
    ] {
        assert!(super::unmapped_status(code), "{code}");
    }
    for reason in [
        "409 files changed",
        "The Mac went offline.",
        "The agent declined.",
        "200",
    ] {
        assert!(!super::unmapped_status(reason), "{reason}");
    }
}

#[test]
fn a_route_refusal_keeps_its_words_without_the_status_envelope() {
    for message in [
        r#"Error: UnexpectedStatus: 409: {"error":"Turn running"}"#,
        r#"Transport: declared error 400: {"error":{"message":"Turn running"}}"#,
    ] {
        assert!(super::unmapped_status(message));
        assert_eq!(
            agstui_opencode_transport::request_reason(message),
            "Turn running"
        );
    }
    assert_eq!(
        agstui_opencode_transport::request_reason("UnexpectedStatus: 409: {"),
        agstui_opencode_transport::REQUEST_FAILED
    );
}
