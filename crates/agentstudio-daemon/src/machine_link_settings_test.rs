//! The Machine-Link URL and token are checked where they enter, the way Central's link gate
//! reads them, and the token never shows in a log line.

use super::*;

const ORG: &str = "01938a3e-7c2d-7a11-8b22-334455667788";

#[test]
fn only_a_ws_url_on_central_machine_link_path_is_taken() {
    // Arrange
    let taken = [
        #[cfg(feature = "staged-authority")]
        format!("ws://127.0.0.1:9000/v1/organizations/{ORG}/link"),
        format!("wss://central.example/v1/organizations/{ORG}/link"),
    ];
    let refused = [
        #[cfg(not(feature = "staged-authority"))]
        format!("ws://127.0.0.1:9000/v1/organizations/{ORG}/link"),
        format!("ws://central.example/v1/organizations/{ORG}/link"),
        format!("https://central.example/v1/organizations/{ORG}/link"),
        format!("wss://central.example/v1/organizations/{ORG}/ws/cli"),
        "wss://central.example/v1/organizations//link".to_owned(),
        format!("wss://central.example/v1/organizations/{ORG}/x/link"),
        format!("wss://central.example/v1/organizations/{ORG}/link?token=1"),
        "not a url".to_owned(),
    ];

    // Act + Assert
    for url in &taken {
        assert_eq!(MachineLinkUrl::parse(url).unwrap().as_str(), url);
    }
    for url in &refused {
        assert_eq!(
            MachineLinkUrl::parse(url),
            Err(MachineLinkSettingError::UrlNotMachineLink),
            "{url}"
        );
    }
}

#[test]
fn a_token_central_would_not_read_as_one_bearer_is_refused_and_a_taken_one_never_prints() {
    // Act
    let taken = MachineBearerToken::parse("abc.DEF-123_~").unwrap();
    let refused: Vec<_> = ["", "two words", "a,b", "tab\tin", "é"]
        .iter()
        .map(|text| MachineBearerToken::parse(text))
        .collect();

    // Assert
    assert_eq!(taken.expose(), "abc.DEF-123_~");
    assert_eq!(format!("{taken:?}"), "MachineBearerToken(<13 bytes>)");
    assert!(
        refused
            .iter()
            .all(|refusal| *refusal == Err(MachineLinkSettingError::TokenNotBearer))
    );
}
