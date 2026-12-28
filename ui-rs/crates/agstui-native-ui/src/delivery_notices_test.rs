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
