//! The bridge's follow places: which page reads set where a follow starts,
//! and that a closed connection lets go of its places.

use crate::session_workspace_directory::FixedSessionWorkspaces;

use super::*;

fn session(name: &str) -> SessionRef {
    SessionRef {
        session_id: name.to_owned(),
        history: 1,
    }
}

fn bridge() -> RouterReadBridge {
    RouterReadBridge::new(
        Handle::current(),
        RouterHttpClient::new("127.0.0.1:9".parse().unwrap()),
        "machine".to_owned(),
        Arc::new(FixedSessionWorkspaces::default()),
        Arc::new(OnceLock::new()),
    )
}

const PAGE_REPLY: &str = r#"{"body":{"historyId":"history-page"}}"#;

#[test]
fn only_a_newest_page_is_a_new_baseline() {
    let newest = br#"{"selector":{"kind":"newest"},"limit":20}"#;
    let older = br#"{"selector":{"kind":"olderThan","pinId":"p","before":"3"},"limit":20}"#;
    let around = br#"{"selector":{"kind":"around","target":{}},"limit":5}"#;

    assert!(asks_newest(newest));
    assert!(!asks_newest(older));
    assert!(!asks_newest(around));
    assert!(!asks_newest(b"not json"));
}

#[test]
fn a_newest_page_names_its_history_for_the_follow_after_it() {
    // Arrange: the follow had reached an in-memory run.
    let places: Places = Arc::default();
    let key = (LinkSerial(1), session("s"));
    lock(&places).insert(
        key.clone(),
        KnownPlace::InMemoryRun {
            router_run_id: "run".to_owned(),
        },
    );

    // Act: a new baseline is read.
    remember_page_history(&places, LinkSerial(1), &session("s"), PAGE_REPLY);

    // Assert
    assert_eq!(
        lock(&places).get(&key),
        Some(&KnownPlace::PageHistory {
            history_id: "history-page".to_owned()
        })
    );
}

#[tokio::test]
async fn a_closed_connection_lets_go_of_its_places_and_no_other() {
    // Arrange: places on two connections.
    let mut bridge = bridge();
    for link in [1, 2] {
        remember_page_history(&bridge.places, LinkSerial(link), &session("s"), PAGE_REPLY);
    }

    // Act
    bridge.connection_closed_on(LinkSerial(1));

    // Assert
    let kept: Vec<LinkSerial> = lock(&bridge.places).keys().map(|(link, _)| *link).collect();
    assert_eq!(kept, vec![LinkSerial(2)]);
}
