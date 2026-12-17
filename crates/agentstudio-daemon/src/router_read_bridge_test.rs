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

use std::convert::Infallible;

use agentstudio_link_wire::{RouterCallArguments, ScreenFocus, SwitchNumber};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::{Method, Request, Response};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

async fn next_seen(seen: &mut mpsc::UnboundedReceiver<(Method, String)>) -> (Method, String) {
    tokio::time::timeout(std::time::Duration::from_secs(5), seen.recv())
        .await
        .expect("timed out waiting for router request")
        .expect("router request channel closed")
}

fn pin_id(number: u64) -> String {
    format!("01890f2e-7b4c-7cc0-98c4-{number:012}")
}

async fn page_router() -> (RouterHttpClient, mpsc::UnboundedReceiver<(Method, String)>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = RouterHttpClient::new(listener.local_addr().unwrap());
    let (sent, seen) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let number = AtomicU64::new(1);
        while let Ok((stream, _)) = listener.accept().await {
            let service = service_fn(|request: Request<Incoming>| {
                let sent = &sent;
                let number = &number;
                async move {
                    let reader = request.headers()["mcp-session-id"]
                        .to_str()
                        .unwrap()
                        .to_owned();
                    let method = request.method().clone();
                    let bytes = request.into_body().collect().await.unwrap().to_bytes();
                    sent.send((method.clone(), reader)).unwrap();
                    let response = if method == Method::DELETE {
                        Response::builder()
                            .status(204)
                            .body(Full::new(Bytes::new()))
                            .unwrap()
                    } else {
                        let call: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                        let selector = &call["params"]["arguments"]["selector"];
                        let pin = if let Some(id) = selector["pinId"].as_str() {
                            id.to_owned()
                        } else {
                            pin_id(number.fetch_add(1, Ordering::Relaxed))
                        };
                        let answer = serde_json::json!({
                            "result": {"structuredContent": {"kind": "ok", "body": {
                                "items": [], "historyId": "history-page", "pinId": pin
                            }}}
                        });
                        Response::new(Full::new(Bytes::from(answer.to_string())))
                    };
                    Ok::<_, Infallible>(response)
                }
            });
            hyper::server::conn::http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(stream), service)
                .await
                .unwrap();
        }
    });
    (client, seen)
}

async fn read_page(bridge: &mut RouterReadBridge, number: u64, selector: serde_json::Value) {
    let read = ReadKey {
        link: LinkSerial(7),
        request: RequestId(number),
    };
    let arguments = serde_json::json!({"selector": selector, "limit": 20, "maxBytes": 10000});
    let request = PageRequest {
        request_id: read.request,
        session: session("session-a"),
        focus: ScreenFocus {
            session: session("session-a"),
            switch_number: SwitchNumber(1),
        },
        query: PageQuery::RouterCall {
            tool: RouterReadTool::Page,
            arguments: RouterCallArguments::new(arguments.to_string().into_bytes()).unwrap(),
        },
    };
    let ticket = WorkspaceTicketBytes::new(b"swt1.ticket-token".to_vec()).unwrap();
    assert!(
        bridge
            .read_page_on(read, &request, Some(&ticket))
            .raw_bytes_follow
    );
    while !bridge.reads[&read].is_finished() {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn ten_newest_pages_release_superseded_readers_and_continue_on_the_original_reader() {
    // Arrange
    let (client, mut seen) = page_router().await;
    let mut bridge = bridge();
    bridge.client = client;
    bridge.machine_id = "01890f2e-7b4c-7cc0-98c4-000000000001".to_owned();
    let reader = |number: u64| format!("agentstudio-daemon-link-7-p-{number}");

    // Act and assert each eviction before requesting the next page.
    for number in 1..=10 {
        read_page(&mut bridge, number, serde_json::json!({"kind": "newest"})).await;
        assert_eq!(next_seen(&mut seen).await, (Method::POST, reader(number)));
        if number > 2 {
            assert_eq!(
                next_seen(&mut seen).await,
                (Method::DELETE, reader(number - 2))
            );
        }
    }
    for pin in [10, 9, 8] {
        read_page(
            &mut bridge,
            21 - pin,
            serde_json::json!({
                "kind": "olderThan", "pinId": pin_id(pin), "before": "42",
            }),
        )
        .await;
        let expected = if pin == 8 {
            "agentstudio-daemon-link-7".to_owned()
        } else {
            reader(pin)
        };
        assert_eq!(next_seen(&mut seen).await, (Method::POST, expected));
    }

    bridge.connection_closed_on(LinkSerial(7));
    let mut closed = [next_seen(&mut seen).await, next_seen(&mut seen).await];
    closed.sort_by(|left, right| left.1.cmp(&right.1));
    assert_eq!(
        closed,
        [(Method::DELETE, reader(10)), (Method::DELETE, reader(9))]
    );
}
