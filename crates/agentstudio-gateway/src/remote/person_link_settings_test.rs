//! The Person-Link URL and bearer are checked where they enter, the way Central's link gate
//! reads them, and the bearer never shows in a log line.

use super::*;

const ORG: &str = "01938a3e-7c2d-7a11-8b22-334455667731";

#[test]
fn only_a_ws_url_on_centrals_command_line_path_is_taken_and_it_names_its_organization() {
    // Arrange
    let taken = format!("wss://central.example/v1/organizations/{ORG}/ws/cli");
    let local = format!("ws://127.0.0.1:9000/v1/organizations/{ORG}/ws/cli");
    assert_eq!(
        PersonLinkUrl::parse(&local).is_ok(),
        cfg!(feature = "staged-authority")
    );
    let refused = [
        format!("{taken}#fragment"),
        format!("ws://central.example/v1/organizations/{ORG}/ws/cli"),
        format!("wss://user@central.example/v1/organizations/{ORG}/ws/cli"),
        format!("https://central.example/v1/organizations/{ORG}/ws/cli"),
        format!("wss://central.example/v1/organizations/{ORG}/link"),
        format!("wss://central.example/v1/organizations/{ORG}/ws/web"),
        format!("wss://central.example/v1/organizations/{ORG}/ws/cli?bearer=x"),
        "wss://central.example/v1/organizations//ws/cli".to_owned(),
    ];

    // Act
    let url = PersonLinkUrl::parse(&taken).unwrap();

    // Assert
    assert_eq!(url.as_str(), taken);
    assert_eq!(url.organization().as_str(), ORG);
    for text in &refused {
        assert_eq!(
            PersonLinkUrl::parse(text),
            Err(PersonLinkSettingError::UrlNotPersonLink),
            "{text}"
        );
    }
}

#[test]
fn a_bearer_the_gate_would_not_read_is_refused_and_a_taken_one_never_prints() {
    // Act
    let taken = PersonBearerToken::parse("eyJhbGciOi.eyJzdWIi.c2ln-_").unwrap();
    let refused: Vec<_> = ["", "has space", "a,b", "slash/no", "plus+no"]
        .iter()
        .map(|text| PersonBearerToken::parse(text))
        .collect();

    // Assert
    assert_eq!(format!("{taken:?}"), "<26 bytes>");
    let header = taken.protocol_header().unwrap();
    assert!(header.is_sensitive());
    assert_eq!(header, "switchboard.v1, bearer.eyJhbGciOi.eyJzdWIi.c2ln-_");
    assert!(
        refused
            .iter()
            .all(|refusal| matches!(refusal, Err(PersonLinkSettingError::BearerNotJwt)))
    );
}

#[test]
fn cancellation_spends_the_last_4096_but_eviction_is_fifo() {
    let url = PersonLinkUrl::parse(&format!(
        "wss://central.example/v1/organizations/{ORG}/ws/cli"
    ))
    .unwrap();
    let mut ledger = SpentBearerLedger::default();
    let mut reserve = |id: u32| {
        ledger.reserve_for_dial(PersonUpgradeCredential::new(
            url.clone(),
            PersonBearerToken::parse(&id.to_string()).unwrap(),
        ))
    };
    for id in 0..4096 {
        drop(reserve(id).unwrap());
    }
    assert!(matches!(
        reserve(0),
        Err(CredentialAcquisitionError::AlreadySpent)
    ));
    drop(reserve(4096).unwrap());
    assert!(matches!(
        reserve(1),
        Err(CredentialAcquisitionError::AlreadySpent)
    ));
    drop(reserve(0).unwrap());
}
