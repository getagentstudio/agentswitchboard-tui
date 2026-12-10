//! The Machine-Link driver against a real WebSocket on loopback that speaks Central's frames:
//! the upgrade carries the machine's bearer and no `Origin`, the daemon admits only once the
//! session is whole, a push lands at once, and a lost socket fences the daemon until a new
//! session (with a new sync id) is whole. Only the daemon's manual clock moves its backoff;
//! the guard clock only bounds a wait so a hang fails.

use std::sync::Arc;

use agentstudio_link_core::{AuthorityFeedEpoch, AuthorityFenceState};
use agentstudio_link_quiche::{ManualLinkClock, TokioLinkClock, UNREAD_UNIX_ORIGIN_MS};
use central_link_protocol::ticket_authority_feed::{AuthorityDelta, TicketAuthorityFeedFrame};
use hyper::header::ORIGIN;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use uuid::Uuid;
use workspace_capability_ticket::{MachineId, OrganizationId, ValidatedTicketKeySet};
use workspace_ids::TicketAuthoritySyncId;

use super::*;
use crate::central_authority_feed::tests::{membership, ready, v7_text, whole_snapshot};
use crate::machine_link_settings::{MachineBearerToken, MachineLinkUrl};

const TOKEN: &str = "machine-token.abc-123";
const WAIT: Duration = Duration::from_secs(10);

/// What Central saw on one upgrade.
struct Upgrade {
    path: String,
    authorization: Option<String>,
    origin: bool,
}

struct FakeCentral {
    listener: TcpListener,
}

impl FakeCentral {
    async fn start() -> Self {
        Self {
            listener: TcpListener::bind("127.0.0.1:0").await.unwrap(),
        }
    }

    fn url(&self) -> MachineLinkUrl {
        let address = self.listener.local_addr().unwrap();
        MachineLinkUrl::parse(&format!(
            "ws://{address}/v1/organizations/{}/link",
            v7_text(0x31, 0)
        ))
        .unwrap()
    }

    /// Accepts one upgrade and reads the subscription it opens.
    async fn accept(&self) -> (WebSocketStream<TcpStream>, Upgrade, TicketAuthoritySyncId) {
        let (stream, _) = self.listener.accept().await.unwrap();
        let mut seen = None;
        #[expect(
            clippy::result_large_err,
            reason = "tungstenite's handshake callback fixes this signature"
        )]
        let callback = |request: &Request, response: Response| {
            seen = Some(Upgrade {
                path: request.uri().path().to_owned(),
                authorization: request
                    .headers()
                    .get(AUTHORIZATION)
                    .map(|value| value.to_str().unwrap().to_owned()),
                origin: request.headers().contains_key(ORIGIN),
            });
            Ok(response)
        };
        let mut socket = tokio_tungstenite::accept_hdr_async(stream, callback)
            .await
            .unwrap();
        let first = socket.next().await.unwrap().unwrap();
        let frame = decode_text(first.to_text().unwrap(), FrameDirection::ToCentral).unwrap();
        let LinkFrame::Data(DataFrame::SubscribeTicketAuthority(subscribe)) = frame else {
            panic!("the first frame is not a subscription: {frame:?}");
        };
        assert_eq!(subscribe.target_machine_id.as_str(), v7_text(0x41, 0));
        (socket, seen.unwrap(), subscribe.sync_id)
    }
}

async fn send(socket: &mut WebSocketStream<TcpStream>, frame: TicketAuthorityFeedFrame) {
    let text = encode_text(
        &LinkFrame::Data(DataFrame::from(frame)),
        FrameDirection::ToRouter,
    )
    .unwrap();
    socket.send(Message::text(text)).await.unwrap();
}

fn fenced_authority(clock: &ManualLinkClock) -> DaemonAuthority {
    let bytes = |tag| *Uuid::parse_str(&v7_text(tag, 0)).unwrap().as_bytes();
    DaemonAuthority::new(
        Arc::new(clock.clone()),
        MachineId::from_bytes(bytes(0x41)).unwrap(),
        OrganizationId::from_bytes(bytes(0x31)).unwrap(),
        ValidatedTicketKeySet::try_new(0, []).unwrap(),
        AuthorityFenceState {
            daemon_identity_generation: 1,
            ..AuthorityFenceState::default()
        },
    )
}

struct Guard(TokioLinkClock);

impl Guard {
    async fn bounded<T>(&self, what: &str, work: impl Future<Output = T>) -> T {
        let limit = self.0.sleep_until(self.0.now().after(WAIT));
        tokio::select! {
            done = work => done,
            () = limit => panic!("no answer: {what}"),
        }
    }
}

fn epoch_of(sync: &TicketAuthoritySyncId) -> AuthorityFeedEpoch {
    AuthorityFeedEpoch::new(Uuid::parse_str(sync.as_str()).unwrap()).unwrap()
}

#[tokio::test]
async fn a_whole_session_opens_the_daemon_a_push_lands_and_a_lost_socket_fences_it_until_the_next()
{
    // Arrange
    let guard = Guard(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS));
    let clock = ManualLinkClock::at_unix_ms(1_796_691_000_000);
    let authority = fenced_authority(&clock);
    let central = FakeCentral::start().await;
    let settings = MachineLinkSettings {
        url: central.url(),
        machine_token: MachineBearerToken::parse(TOKEN).unwrap(),
        target_machine_id: v7_text(0x41, 0).parse().unwrap(),
    };
    let (events, mut heard) = mpsc::unbounded_channel();
    let link = tokio::spawn(run_central_machine_link(
        settings,
        authority.clone(),
        move |event: &AuthorityLinkEvent| {
            let _ = events.send(event.clone());
        },
    ));

    // Act 1: the daemon dials; Central sends its snapshot, then Ready.
    let (mut socket, upgrade, first_sync) = guard.bounded("the first dial", central.accept()).await;
    send(
        &mut socket,
        TicketAuthorityFeedFrame::SyncChunk(whole_snapshot(&first_sync)),
    )
    .await;
    send(&mut socket, ready(&first_sync, 0)).await;
    let first_event = guard.bounded("ready", heard.recv()).await.unwrap();
    let opened = authority.fence();

    // Act 2: a live push withdraws the person's membership of the workspace.
    let mut wake = authority.subscribe();
    wake.borrow_and_update();
    send(
        &mut socket,
        crate::central_authority_feed::tests::push(
            &first_sync,
            1,
            AuthorityDelta::Floor {
                floor: membership(2, false),
            },
        ),
    )
    .await;
    guard
        .bounded("the push's wake", wake.changed())
        .await
        .unwrap();
    let after_push = authority.fence();

    // Act 3: Central closes the socket; after the backoff on the daemon's clock it dials again.
    socket.close(None).await.unwrap();
    let lost = guard.bounded("lost", heard.recv()).await.unwrap();
    let fenced_after_loss = authority.fence().feed_epoch;
    clock.advance(FIRST_BACKOFF);
    let (_second, _, second_sync) = guard.bounded("the second dial", central.accept()).await;
    link.abort();

    // Assert: the upgrade is the Machine-Link's, with the bearer and no Origin.
    assert_eq!(
        upgrade.path,
        format!("/v1/organizations/{}/link", v7_text(0x31, 0))
    );
    assert_eq!(
        upgrade.authorization.as_deref(),
        Some("Bearer machine-token.abc-123")
    );
    assert!(!upgrade.origin);
    // Ready opens the daemon under the session's own epoch (that nothing opens before Ready
    // is the feed's own unit test).
    assert_eq!(
        first_event,
        AuthorityLinkEvent::Ready {
            sync_id: first_sync.clone()
        }
    );
    assert_eq!(opened.feed_epoch, Some(epoch_of(&first_sync)));
    assert_eq!(opened.daemon_identity_generation, 1);
    let person = crate::central_authority_feed::tests::person();
    let workspace = crate::central_authority_feed::tests::workspace();
    assert_eq!(
        opened.workspace_auth_epochs.get(&(person, workspace)),
        Some(&1)
    );
    // The push landed at once.
    assert_eq!(
        after_push.workspace_auth_epochs.get(&(person, workspace)),
        None
    );
    // A lost socket fences at once; the next session is a new one.
    assert_eq!(
        lost,
        AuthorityLinkEvent::Lost {
            reason: LinkLoss::Closed
        }
    );
    assert_eq!(fenced_after_loss, None);
    assert_ne!(second_sync, first_sync);
}

#[tokio::test]
async fn a_frame_from_another_session_fences_the_daemon_and_ends_the_socket() {
    // Arrange: a ready session.
    let guard = Guard(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS));
    let clock = ManualLinkClock::at_unix_ms(1_796_691_000_000);
    let authority = fenced_authority(&clock);
    let central = FakeCentral::start().await;
    let settings = MachineLinkSettings {
        url: central.url(),
        machine_token: MachineBearerToken::parse(TOKEN).unwrap(),
        target_machine_id: v7_text(0x41, 0).parse().unwrap(),
    };
    let (events, mut heard) = mpsc::unbounded_channel();
    let link = tokio::spawn(run_central_machine_link(
        settings,
        authority.clone(),
        move |event: &AuthorityLinkEvent| {
            let _ = events.send(event.clone());
        },
    ));
    let (mut socket, _, sync) = guard.bounded("the dial", central.accept()).await;
    send(
        &mut socket,
        TicketAuthorityFeedFrame::SyncChunk(whole_snapshot(&sync)),
    )
    .await;
    send(&mut socket, ready(&sync, 0)).await;
    guard.bounded("ready", heard.recv()).await.unwrap();

    // Act: a push naming another sync session.
    let stranger: TicketAuthoritySyncId = v7_text(0x73, 9).parse().unwrap();
    send(
        &mut socket,
        crate::central_authority_feed::tests::push(
            &stranger,
            1,
            AuthorityDelta::Floor {
                floor: membership(2, true),
            },
        ),
    )
    .await;
    let lost = guard.bounded("lost", heard.recv()).await.unwrap();
    let closed = guard.bounded("the socket's end", socket.next()).await;
    link.abort();

    // Assert
    assert_eq!(
        lost,
        AuthorityLinkEvent::Lost {
            reason: LinkLoss::Violation(FeedViolation::SyncIdMismatch)
        }
    );
    assert_eq!(authority.fence().feed_epoch, None);
    assert!(
        matches!(closed, None | Some(Ok(Message::Close(_))) | Some(Err(_))),
        "{closed:?}"
    );
}

/// Brings one dialled session to Ready; returns its socket and sync id.
async fn ready_session(
    guard: &Guard,
    central: &FakeCentral,
    heard: &mut mpsc::UnboundedReceiver<AuthorityLinkEvent>,
) -> (WebSocketStream<TcpStream>, TicketAuthoritySyncId) {
    let (mut socket, _, sync) = guard.bounded("the dial", central.accept()).await;
    send(
        &mut socket,
        TicketAuthorityFeedFrame::SyncChunk(whole_snapshot(&sync)),
    )
    .await;
    send(&mut socket, ready(&sync, 0)).await;
    let event = guard.bounded("ready", heard.recv()).await.unwrap();
    assert!(
        matches!(event, AuthorityLinkEvent::Ready { .. }),
        "{event:?}"
    );
    (socket, sync)
}

#[tokio::test]
async fn a_frame_that_does_not_decode_fences_the_daemon_at_once_and_the_next_session_is_new() {
    // Arrange: a ready session.
    let guard = Guard(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS));
    let clock = ManualLinkClock::at_unix_ms(1_796_691_000_000);
    let authority = fenced_authority(&clock);
    let central = FakeCentral::start().await;
    let settings = MachineLinkSettings {
        url: central.url(),
        machine_token: MachineBearerToken::parse(TOKEN).unwrap(),
        target_machine_id: v7_text(0x41, 0).parse().unwrap(),
    };
    let (events, mut heard) = mpsc::unbounded_channel();
    let link = tokio::spawn(run_central_machine_link(
        settings,
        authority.clone(),
        move |event: &AuthorityLinkEvent| {
            let _ = events.send(event.clone());
        },
    ));
    let (mut first, first_sync) = ready_session(&guard, &central, &mut heard).await;
    let opened = authority.fence().feed_epoch;

    // Act 1: a push carrying an authority change of a kind this daemon does not know (a
    // revocation it cannot read must not be passed over).
    let unknown_change = serde_json::json!({
        "kind": "revocationPush",
        "syncId": first_sync.as_str(),
        "streamSeq": 1,
        "delta": { "kind": "ticketKeyQuarantined", "kid": v7_text(0x61, 0) },
    });
    first
        .send(Message::text(unknown_change.to_string()))
        .await
        .unwrap();
    let first_loss = guard.bounded("the first loss", heard.recv()).await.unwrap();
    let fenced_after_unknown = authority.fence().feed_epoch;
    let first_end = guard.bounded("the first socket's end", first.next()).await;

    // Act 2: after the backoff on the daemon's clock, a new session; then corrupt JSON.
    clock.advance(FIRST_BACKOFF);
    let (mut second, second_sync) = ready_session(&guard, &central, &mut heard).await;
    second.send(Message::text("{not json")).await.unwrap();
    let second_loss = guard
        .bounded("the second loss", heard.recv())
        .await
        .unwrap();
    let fenced_after_corrupt = authority.fence().feed_epoch;
    link.abort();

    // Assert: each frame fenced the daemon at once, ended its socket, and the daemon came
    // back only through a whole new session.
    assert!(opened.is_some());
    let malformed = AuthorityLinkEvent::Lost {
        reason: LinkLoss::MalformedFrame,
    };
    assert_eq!(first_loss, malformed);
    assert_eq!(fenced_after_unknown, None);
    assert!(
        matches!(first_end, None | Some(Ok(Message::Close(_))) | Some(Err(_))),
        "{first_end:?}"
    );
    assert_ne!(second_sync, first_sync);
    assert_eq!(second_loss, malformed);
    assert_eq!(fenced_after_corrupt, None);
}
