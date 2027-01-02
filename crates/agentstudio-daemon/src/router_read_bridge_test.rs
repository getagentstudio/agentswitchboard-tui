#![expect(clippy::disallowed_methods, reason = "T-0368")]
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
        Arc::new(agentstudio_test_support::ManualLinkClock::new()),
    )
}

#[tokio::test]
async fn removing_a_live_binding_ends_the_active_follow_as_not_admitted() {
    binding_change(None).await;
}

#[tokio::test]
async fn a_binding_outage_ends_the_old_follow_and_requires_a_complete_snapshot() {
    for delay in [500, 40_000] {
        for moved in [false, true] {
            binding_change(Some((delay, moved))).await;
        }
    }
}

async fn binding_change(outage: Option<(u64, bool)>) {
    use crate::router_workspace_binding::RouterWorkspaceBindingClient;
    use agentstudio_link_quiche::ManualLinkClock;
    use agentstudio_router_broker::{
        MAX_BROKER_FEED_FRAME_BYTES,
        broker_wire::{
            Binding, BrokerOpeningRequest, WorkspaceBindingBrokerEvent, read_control, write_frame,
        },
        fresh_id,
        peer_transport::{BrokerEndpoint, FixtureUidAuthenticator},
    };
    use std::os::unix::fs::PermissionsExt;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::UnixListener,
    };

    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = root.path().canonicalize().unwrap().join("s");
    let broker = UnixListener::bind(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let endpoint = BrokerEndpoint {
        path,
        authenticator: Arc::new(FixtureUidAuthenticator),
    };
    let machine = fresh_id(1000);
    let broker_epoch = fresh_id(1001);
    let workspace = fresh_id(1002);
    let binding = Binding {
        service_id: machine.to_string(),
        endpoint_id: "codex-local".into(),
        session_id: "active".into(),
        attachment_generation: 1,
        workspace_id: Some(workspace),
    };
    let directory = Arc::new(RouterWorkspaceBindingClient::default());
    let mut changes = directory.subscribe_changes().unwrap();
    let client = directory.clone();
    let clock = Arc::new(ManualLinkClock::at_unix_ms(1000));
    let endpoint = Arc::new(endpoint);
    let subscribe = || {
        let clock = clock.clone();
        let client = client.clone();
        let endpoint = endpoint.clone();
        tokio::spawn(async move {
            client
                .subscribe_once(&endpoint, machine, clock.as_ref())
                .await
        })
    };
    let subscription = subscribe();
    let (mut feed, _) = broker.accept().await.unwrap();
    assert!(matches!(read_control(&mut feed).await.unwrap(),
        BrokerOpeningRequest::SubscribeSessionWorkspaceBindings { machine_id, protocol_version: 1 } if machine_id == machine));
    let snapshot = WorkspaceBindingBrokerEvent::SnapshotChunk {
        broker_epoch,
        revision: 1,
        chunk_index: 0,
        last: true,
        bindings: vec![binding.clone()],
    };
    write_frame(&mut feed, &snapshot, MAX_BROKER_FEED_FRAME_BYTES)
        .await
        .unwrap();
    let key = FollowKey {
        link: LinkSerial(1),
        stream_id: 4,
        session: session("active"),
    };
    while directory.workspace_of(&key.session).is_none() {
        changes.changed().await.unwrap();
    }
    let admitted = directory.workspace_of(&key.session).unwrap();
    assert_eq!(admitted.as_bytes(), workspace.as_bytes());

    let router = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut bridge = bridge();
    bridge.directory = directory.clone();
    bridge.client = RouterHttpClient::new(router.local_addr().unwrap());
    let ticket = WorkspaceTicketBytes::new(b"swt1.ticket-token".to_vec()).unwrap();
    remember_page_history(&bridge.places, key.link, &key.session, PAGE_REPLY);
    bridge.follow_in_workspace(&key, EventNumber(0), Some(&ticket), Some(admitted));
    let task = bridge.follows.remove(&key).unwrap();
    let (mut probe, _) = router.accept().await.unwrap();
    let mut buf = Vec::new();
    while !buf.ends_with(b"\r\n\r\n") {
        buf.push(probe.read_u8().await.unwrap());
    }
    let n = String::from_utf8(buf)
        .unwrap()
        .to_lowercase()
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .unwrap()
        .parse::<usize>()
        .unwrap();
    let mut body = vec![0; n];
    probe.read_exact(&mut body).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).unwrap()["method"],
        "tools/list"
    );
    let listing =
        br#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"session_capabilities"}]}}"#;
    probe
        .write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                listing.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    probe.write_all(listing).await.unwrap();
    let (mut stream, _) = router.accept().await.unwrap();
    let mut headers = Vec::new();
    while !headers.ends_with(b"\r\n\r\n") {
        headers.push(stream.read_u8().await.unwrap());
    }
    assert!(headers.starts_with(b"POST /mcp/session HTTP/1.1"));
    stream
        .write_all(
            concat!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                "data: {\"method\":\"notifications/switchboard/session_follow_frame\",",
                "\"params\":{\"frame\":{\"kind\":\"event\",\"position\":",
                "{\"kind\":\"savedHistory\",\"historyId\":\"live\",\"event\":\"1\"}}}}\n\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();

    // Wait for the bridge to consume a real SSE frame. Keep both sockets open
    // so neither an upstream disconnect nor a broker EOF can end the follow.
    let place = (key.link, key.session.clone());
    let live = KnownPlace::SavedHistory {
        history_id: "live".into(),
    };
    while lock(&bridge.places).get(&place) != Some(&live) {
        assert!(!task.is_finished(), "follow stopped before its first event");
        tokio::task::yield_now().await;
    }
    if let Some((delay, moved)) = outage {
        drop(feed);
        assert!(subscription.await.unwrap().is_err());
        assert_eq!(task.await.unwrap(), FollowEnd::Stop);
        clock.advance(std::time::Duration::from_millis(delay));
        assert_eq!(
            bridge.follow_binding(&key.session),
            WorkspaceBinding::Unavailable
        );
        let replacement = subscribe();
        let (mut feed, _) = broker.accept().await.unwrap();
        assert!(
            matches!(read_control(&mut feed).await.unwrap(), BrokerOpeningRequest::SubscribeSessionWorkspaceBindings { machine_id, protocol_version: 1 } if machine_id == machine)
        );
        let next = if moved { fresh_id(1010) } else { workspace };
        let snapshot = WorkspaceBindingBrokerEvent::SnapshotChunk {
            broker_epoch: fresh_id(1020),
            revision: 1,
            chunk_index: 0,
            last: true,
            bindings: vec![Binding {
                workspace_id: Some(next),
                ..binding
            }],
        };
        write_frame(&mut feed, &snapshot, MAX_BROKER_FEED_FRAME_BYTES)
            .await
            .unwrap();
        while directory.workspace_of(&key.session).is_none() {
            changes.changed().await.unwrap();
        }
        assert_eq!(
            directory.workspace_of(&key.session).unwrap().as_bytes(),
            next.as_bytes()
        );
        if moved {
            bridge.follow_in_workspace(&key, EventNumber(1), Some(&ticket), Some(admitted));
            assert_eq!(
                bridge.follows.remove(&key).unwrap().await.unwrap(),
                FollowEnd::NotAdmitted
            );
        }
        drop(feed);
        assert!(replacement.await.unwrap().is_err());
        return;
    }
    let removal = WorkspaceBindingBrokerEvent::BindingChanged {
        broker_epoch,
        revision: 2,
        binding: Binding {
            workspace_id: None,
            ..binding
        },
    };
    write_frame(&mut feed, &removal, MAX_BROKER_FEED_FRAME_BYTES)
        .await
        .unwrap();
    assert_eq!(task.await.unwrap(), FollowEnd::NotAdmitted);
    assert!(!subscription.is_finished());
    assert_eq!(directory.workspace_of(&key.session), None);
    drop(feed);
    assert!(subscription.await.unwrap().is_err());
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
    page_router_with_replays(None).await
}
#[derive(Clone)]
struct ReplayControl {
    position: Arc<AtomicU64>,
    requests: mpsc::UnboundedSender<tokio::sync::oneshot::Sender<bool>>,
}
async fn page_router_with_replays(
    control: Option<ReplayControl>,
) -> (RouterHttpClient, mpsc::UnboundedReceiver<(Method, String)>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = RouterHttpClient::new(listener.local_addr().unwrap());
    let (sent, seen) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let number = Arc::new(AtomicU64::new(1));
        while let Ok((stream, _)) = listener.accept().await {
            let (sent, number, control) = (sent.clone(), number.clone(), control.clone());
            let service = service_fn(move |request: Request<Incoming>| {
                let (sent, number, control) = (sent.clone(), number.clone(), control.clone());
                async move {
                    let reader = request.headers()["mcp-session-id"]
                        .to_str()
                        .unwrap()
                        .to_owned();
                    let method = request.method().clone();
                    let bytes = request.into_body().collect().await.unwrap().to_bytes();
                    if method == Method::POST
                        && serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["method"]
                            == "tools/list"
                    {
                        return Ok::<_,Infallible>(Response::new(Full::new(Bytes::from_static(br#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"session_capabilities"}]}}"#))));
                    }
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
                        let args = &call["params"]["arguments"];
                        let answer = if args["address"]["sessionId"] == "denied" {
                            serde_json::json!({"result":{"structuredContent":{"kind":"ending","ending":{"kind":"refused"}}}})
                        } else if args["limit"] == 1 || args.get("pinId").is_some() {
                            assert_eq!(args["readVersion"], 2);
                            let position = control
                                .as_ref()
                                .map_or(5, |c| c.position.load(Ordering::SeqCst));
                            let body = if let Some(pin) = args.get("pinId") {
                                if let Some(c) = control {
                                    let (release, wait) = tokio::sync::oneshot::channel();
                                    c.requests.send(release).unwrap();
                                    if !wait.await.unwrap_or(false) {
                                        return Ok(Response::builder()
                                            .status(503)
                                            .body(Full::new(Bytes::new()))
                                            .unwrap());
                                    }
                                }
                                serde_json::json!({"pinId":pin,"historyId":pin_id(80),"asOf":position.to_string(),"observed":[{"openedAt":"3","request":{"kind":"redacted"}}],"authority":{"kind":"unavailable"}})
                            } else {
                                serde_json::json!({"pinId":pin,"historyId":pin_id(80),"asOf":position.max(1).to_string(),"items":[],"openTurnId":(position!=0).then(||pin_id(81)),"older":{"kind":"exhausted"},"newer":{"kind":"exhausted"}})
                            };
                            serde_json::json!({"result":{"structuredContent":{"kind":"ok","address":args["address"],"waitingPrompts":[],"body":body}}})
                        } else {
                            serde_json::json!({
                                "result": {"structuredContent": {"kind": "ok", "body": {
                                    "items": [], "historyId": "history-page", "pinId": pin
                                }}}
                            })
                        };
                        Response::new(Full::new(Bytes::from(answer.to_string())))
                    };
                    Ok::<_, Infallible>(response)
                }
            });
            tokio::spawn(async move {
                let _ = hyper::server::conn::http1::Builder::new()
                    .keep_alive(false)
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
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

#[tokio::test]
async fn activity_replays_a_quiet_position_once_and_drops_every_private_reader() {
    let (client, mut seen) = page_router().await;
    let mut bridge = bridge();
    bridge.client = client;
    bridge.machine_id = pin_id(20);
    let link = LinkSerial(7);
    let ticket = WorkspaceTicketBytes::new(b"swt1.ticket-token".to_vec()).unwrap();
    for n in 1..=2 {
        read_page(&mut bridge, n, serde_json::json!({"kind":"newest"})).await;
        assert_eq!(next_seen(&mut seen).await.0, Method::POST);
    }
    for n in 3..=5 {
        let read = ReadKey {
            link,
            request: RequestId(n),
        };
        assert!(
            bridge
                .start_activity(read, session("session-a"), Some(&ticket))
                .raw_bytes_follow
        );
        let reader = format!("agentstudio-daemon-link-7-p-{n}");
        assert_eq!(next_seen(&mut seen).await, (Method::POST, reader.clone()));
        if n == 4 {
            assert_eq!(next_seen(&mut seen).await, (Method::POST, reader.clone()));
        }
        assert_eq!(next_seen(&mut seen).await, (Method::DELETE, reader));
    }
    for n in 1..=2 {
        assert!(
            bridge
                .pin_readers
                .lookup(link, &session("session-a"), &pin_id(n))
                .is_some()
        );
    }
    let cache = bridge.activity.get(&(link, session("session-a"))).unwrap();
    assert_eq!(
        lock(cache).as_ref().unwrap().answer().unwrap()["waiting"],
        1
    );
}
#[tokio::test]
async fn activity_cancellation_and_link_loss_release_the_pending_pin() {
    for lost in [false, true] {
        let (client, mut seen) = page_router().await;
        let mut bridge = bridge();
        bridge.client = client;
        bridge.machine_id = pin_id(20);
        let read = ReadKey {
            link: LinkSerial(7),
            request: RequestId(1),
        };
        let ticket = WorkspaceTicketBytes::new(b"swt1.ticket-token".to_vec()).unwrap();
        assert!(
            bridge
                .start_activity(read, session("session-a"), Some(&ticket))
                .raw_bytes_follow
        );
        if lost {
            bridge.connection_closed_on(read.link);
        } else {
            bridge.cancel_read_on(read);
        }
        assert_eq!(
            next_seen(&mut seen).await,
            (Method::DELETE, "agentstudio-daemon-link-7-p-1".into())
        );
    }
}

#[tokio::test]
async fn activity_refusal_returns_the_reader_and_leaves_no_follow_place() {
    let (client, mut seen) = page_router().await;
    let mut bridge = bridge();
    bridge.client = client;
    bridge.machine_id = pin_id(20);
    let read = ReadKey {
        link: LinkSerial(7),
        request: RequestId(1),
    };
    let ticket = WorkspaceTicketBytes::new(b"swt1.ticket-token".to_vec()).unwrap();
    assert!(
        bridge
            .start_activity(read, session("denied"), Some(&ticket))
            .raw_bytes_follow
    );
    let (method, reader) = next_seen(&mut seen).await;
    assert_eq!(method, Method::POST);
    assert_eq!(next_seen(&mut seen).await, (Method::DELETE, reader));
    assert!(lock(&bridge.places).is_empty());
    assert!(lock(&bridge.activity[&(read.link, session("denied"))]).is_none());
}

#[path = "activity_replay_test.rs"]
mod activity_replay;
