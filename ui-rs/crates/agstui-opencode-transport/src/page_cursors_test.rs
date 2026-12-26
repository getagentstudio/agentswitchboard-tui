use super::{PageCursors, PageEdge, PageQuery};
use agentstudio_gateway_contract::session_read_wire::DecimalPosition;
use url::Url;

/// Catches an order the store asks for and the transport ignores, and a limit past the
/// page the gateway allows.
#[test]
fn a_request_names_its_order_cursor_and_limit() {
    let token = || "1-1-1".to_owned();
    for (query, expected) in [
        ("", PageQuery::Newest),
        ("?limit=60&order=desc", PageQuery::Newest),
        ("?limit=60&order=asc", PageQuery::Oldest { limit: 60 }),
        ("?order=asc", PageQuery::Oldest { limit: 200 }),
        ("?limit=0&order=asc", PageQuery::Oldest { limit: 1 }),
        ("?limit=900&order=asc", PageQuery::Oldest { limit: 200 }),
        (
            "?cursor=1-1-1&limit=60",
            PageQuery::Cursor {
                token: token(),
                limit: 60,
            },
        ),
        (
            "?cursor=1-1-1&limit=many",
            PageQuery::Cursor {
                token: token(),
                limit: 200,
            },
        ),
    ] {
        let url = Url::parse(&format!("http://switchboard.invalid/api/x{query}")).unwrap();
        assert_eq!(PageQuery::from_url(&url), expected, "{query}");
    }
}

/// Catches a boundary the store holds pushed out by pages it never received.
#[test]
fn only_edges_the_store_received_take_a_place() {
    let mut cursors = PageCursors::default();
    cursors.set_next(Some(("held".into(), DecimalPosition(900))));
    assert_eq!(cursors.issue_next().as_deref(), Some("held"));
    for unseen in 0..100 {
        cursors.set_next(Some((format!("unseen-{unseen}"), DecimalPosition(unseen))));
    }
    for _ in 0..100 {
        assert_eq!(cursors.issue_next().as_deref(), Some("unseen-99"));
    }
    let held = PageEdge::OlderThan(DecimalPosition(900));
    assert_eq!(cursors.edge("held"), Some(held));
    assert_eq!(cursors.edge("unseen-1"), None);
}
