//! The daemon's live link to Central's ticket authority feed (`sessions/DEL-23`, R40, R58):
//! one Machine-Link WebSocket at a time, one sync session on it, every frame of that session
//! driven through `CentralAuthorityFeed` into the daemon's `DaemonAuthority`.
//!
//! Fail-closed throughout. The daemon admits nothing until a session is whole; the moment a
//! session ends (the socket closes or errs, Central goes silent past the heartbeat limit, or a
//! frame breaks the session's order) the daemon is fenced again, every admitted read is cut,
//! and it dials again after a backoff, opening a new session with a new sync id. Time is the
//! daemon's one injected clock: every wait (connect limit, heartbeat, silence, backoff) is a
//! `LinkClock` sleep.
//!
//! Nothing here prints or carries the machine token, a key or a ticket.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use agentstudio_link_quiche::{DaemonAuthority, LinkClock};
use central_link_protocol::ticket_authority_feed::SubscribeTicketAuthority;
use central_link_protocol::{
    DataFrame, FrameDirection, LinkFrame, ProtocolError, decode_text, encode_text,
};
use futures_util::{SinkExt as _, StreamExt as _};
use hyper::header::{AUTHORIZATION, HeaderValue};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use workspace_ids::TicketAuthoritySyncId;

use crate::central_authority_feed::{
    CentralAuthorityFeed, FeedOutcome, FeedViolation, fail_closed,
};
use crate::machine_link_settings::MachineLinkSettings;

/// The longest a dial and WebSocket handshake may take.
pub const CONNECT_LIMIT: Duration = Duration::from_secs(10);
/// How often the daemon sends Central's literal `ping`.
pub const HEARTBEAT: Duration = Duration::from_secs(20);
/// How long Central may say nothing before the link counts as lost.
pub const SILENCE_LIMIT: Duration = Duration::from_secs(60);
/// The first wait before dialling again; it doubles up to `MAX_BACKOFF`.
pub const FIRST_BACKOFF: Duration = Duration::from_secs(1);
pub const MAX_BACKOFF: Duration = Duration::from_secs(30);

type CentralSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Why one session ended. None carries the token or Central's text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkLoss {
    /// The URL could not be made into a WebSocket request.
    RequestRefused,
    /// No socket: DNS, TCP, TLS or the handshake failed.
    Unreachable,
    /// Central answered the upgrade with this HTTP status.
    UpgradeRefused { status: u16 },
    /// The dial took longer than `CONNECT_LIMIT`.
    ConnectTimedOut,
    /// Central closed the socket.
    Closed,
    /// The socket failed while open.
    Transport,
    /// Central said nothing for `SILENCE_LIMIT`.
    Silent,
    /// A frame broke the session's order.
    Violation(FeedViolation),
    /// A text frame did not decode as one of Central's frames for this direction.
    MalformedFrame,
}

impl fmt::Display for LinkLoss {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RequestRefused => formatter.write_str("request-refused"),
            Self::Unreachable => formatter.write_str("unreachable"),
            Self::UpgradeRefused { status } => write!(formatter, "upgrade-refused-{status}"),
            Self::ConnectTimedOut => formatter.write_str("connect-timed-out"),
            Self::Closed => formatter.write_str("closed"),
            Self::Transport => formatter.write_str("transport"),
            Self::Silent => formatter.write_str("silent"),
            Self::Violation(violation) => write!(formatter, "violation ({violation})"),
            Self::MalformedFrame => formatter.write_str("malformed-frame"),
        }
    }
}

/// What the daemon tells its operator about the feed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthorityLinkEvent {
    /// A session is whole: the daemon admits against Central's current authority.
    Ready { sync_id: TicketAuthoritySyncId },
    /// The session ended; the daemon is fenced until the next is whole.
    Lost { reason: LinkLoss },
}

impl fmt::Display for AuthorityLinkEvent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ready { sync_id } => {
                write!(formatter, "daemon-central-authority-ready sync={sync_id}")
            }
            Self::Lost { reason } => {
                write!(formatter, "daemon-central-authority-lost reason={reason}")
            }
        }
    }
}

/// A fresh UUIDv7 sync id, timed on the daemon's one clock.
fn fresh_sync_id(clock: &dyn LinkClock) -> Option<TicketAuthoritySyncId> {
    let millis = clock.now_unix_ms();
    let nanos = u32::try_from(millis % 1_000).unwrap_or_default() * 1_000_000;
    let timestamp = uuid::Timestamp::from_unix(uuid::NoContext, millis / 1_000, nanos);
    uuid::Uuid::new_v7(timestamp).to_string().parse().ok()
}

/// rustls needs one process-wide crypto provider; the workspace's is aws-lc-rs.
fn install_tls_provider() {
    let _already = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

async fn open_socket(settings: &MachineLinkSettings) -> Result<CentralSocket, LinkLoss> {
    install_tls_provider();
    let mut request = settings
        .url
        .as_str()
        .into_client_request()
        .map_err(|_| LinkLoss::RequestRefused)?;
    let mut bearer = HeaderValue::from_str(&format!("Bearer {}", settings.machine_token.expose()))
        .map_err(|_| LinkLoss::RequestRefused)?;
    bearer.set_sensitive(true);
    request.headers_mut().insert(AUTHORIZATION, bearer);
    match tokio_tungstenite::connect_async(request).await {
        Ok((socket, _response)) => Ok(socket),
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            Err(LinkLoss::UpgradeRefused {
                status: response.status().as_u16(),
            })
        }
        Err(_) => Err(LinkLoss::Unreachable),
    }
}

/// Runs the link for the life of the daemon: session after session, fenced between them.
pub async fn run_central_machine_link(
    settings: MachineLinkSettings,
    authority: DaemonAuthority,
    report: impl Fn(&AuthorityLinkEvent) + Send + Sync + 'static,
) {
    let (_sender, receiver) = watch::channel(settings);
    run_central_machine_link_with_updates(receiver, authority, report).await;
}

/// A new credential wakes a retry, but never interrupts a live authority feed.
pub async fn run_central_machine_link_with_updates(
    mut settings: watch::Receiver<MachineLinkSettings>,
    authority: DaemonAuthority,
    report: impl Fn(&AuthorityLinkEvent) + Send + Sync + 'static,
) {
    let clock = authority.clock().clone();
    let mut backoff = FIRST_BACKOFF;
    loop {
        let current = settings.borrow_and_update().clone();
        let (reached_ready, reason) = one_session(&current, &authority, &clock, &report).await;
        fail_closed(&authority);
        report(&AuthorityLinkEvent::Lost { reason });
        // Rotation may already have happened while the old upgrade was in flight.
        if settings.has_changed().unwrap_or(false) {
            backoff = FIRST_BACKOFF;
            continue;
        }
        if reached_ready {
            backoff = FIRST_BACKOFF;
        }
        let mut delay = clock.sleep_until(clock.now().after(backoff));
        tokio::select! {
            biased;
            changed = settings.changed() => {
                if changed.is_ok() {
                    backoff = FIRST_BACKOFF;
                    continue;
                }
                // No more updates. Keep the original deadline even if the sender left late.
                delay.await;
            }
            () = &mut delay => {}
        }
        backoff = backoff.saturating_mul(2).min(MAX_BACKOFF);
    }
}

/// One socket and one sync session on it. Returns whether the session became whole, and why
/// it ended.
async fn one_session(
    settings: &MachineLinkSettings,
    authority: &DaemonAuthority,
    clock: &Arc<dyn LinkClock>,
    report: &(impl Fn(&AuthorityLinkEvent) + Send + Sync),
) -> (bool, LinkLoss) {
    let connect_limit = clock.sleep_until(clock.now().after(CONNECT_LIMIT));
    // Boxed: the TLS and WebSocket handshake state is large.
    let opened = tokio::select! {
        opened = Box::pin(open_socket(settings)) => opened,
        () = connect_limit => Err(LinkLoss::ConnectTimedOut),
    };
    let socket = match opened {
        Ok(socket) => socket,
        Err(loss) => return (false, loss),
    };
    let (mut outgoing, mut incoming) = socket.split();
    let Some(sync_id) = fresh_sync_id(clock.as_ref()) else {
        return (false, LinkLoss::RequestRefused);
    };
    let subscribe = LinkFrame::Data(DataFrame::SubscribeTicketAuthority(
        SubscribeTicketAuthority {
            sync_id: sync_id.clone(),
            target_machine_id: settings.target_machine_id.clone(),
        },
    ));
    let Ok(subscribe) = encode_text(&subscribe, FrameDirection::ToCentral) else {
        return (false, LinkLoss::RequestRefused);
    };
    if outgoing.send(Message::text(subscribe)).await.is_err() {
        return (false, LinkLoss::Transport);
    }
    let mut feed = CentralAuthorityFeed::subscribed(sync_id);
    let mut reached_ready = false;
    let mut last_heard = clock.now();
    let mut next_ping = clock.now().after(HEARTBEAT);
    loop {
        let silent_at = last_heard.after(SILENCE_LIMIT);
        let wake = clock.sleep_until(next_ping.min(silent_at));
        tokio::select! {
            message = incoming.next() => {
                let text = match message {
                    None | Some(Ok(Message::Close(_))) => return (reached_ready, LinkLoss::Closed),
                    Some(Err(_)) => return (reached_ready, LinkLoss::Transport),
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(Message::Pong(_))) => {
                        last_heard = clock.now();
                        continue;
                    }
                    // Not Central speaking: nothing it says counts as heard.
                    Some(Ok(_)) => continue,
                };
                match take_text(&mut feed, text.as_str(), authority) {
                    Ok(became_ready) => {
                        // Only a frame that decoded counts as Central heard.
                        last_heard = clock.now();
                        if became_ready && !reached_ready {
                            reached_ready = true;
                            report(&AuthorityLinkEvent::Ready { sync_id: feed.sync_id().clone() });
                        }
                    }
                    Err(loss) => {
                        let _closing = outgoing.close().await;
                        return (reached_ready, loss);
                    }
                }
            }
            () = wake => {
                if clock.now().has_reached(silent_at) {
                    let _closing = outgoing.close().await;
                    return (reached_ready, LinkLoss::Silent);
                }
                if outgoing.send(Message::text("ping")).await.is_err() {
                    return (reached_ready, LinkLoss::Transport);
                }
                next_ping = clock.now().after(HEARTBEAT);
            }
        }
    }
}

/// Takes one text frame. A valid frame that is not part of the feed (Central's `pong`, its
/// `welcome`, a well-formed call this daemon does not handle) changes nothing. Anything that
/// does not decode (corrupt JSON, a frame or authority change of a kind this daemon does not
/// know, a frame for the other direction) may have carried a revocation, so it fences the
/// daemon at once and ends the session. Returns whether the session became whole with this
/// frame.
fn take_text(
    feed: &mut CentralAuthorityFeed,
    text: &str,
    authority: &DaemonAuthority,
) -> Result<bool, LinkLoss> {
    let data = match decode_text(text, FrameDirection::ToRouter) {
        Ok(LinkFrame::Data(data)) => data,
        Ok(LinkFrame::Pong) | Err(ProtocolError::UnknownTypedCall { .. }) => return Ok(false),
        Ok(LinkFrame::Ping) | Err(_) => {
            fail_closed(authority);
            return Err(LinkLoss::MalformedFrame);
        }
    };
    let Ok(frame) = data.into_ticket_authority_frame() else {
        return Ok(false);
    };
    match feed.apply(frame) {
        FeedOutcome::Pending => Ok(false),
        FeedOutcome::Publish {
            authority: published,
            became_ready,
        } => {
            published.install_into(authority);
            Ok(became_ready)
        }
        FeedOutcome::FailClosed(violation) => {
            fail_closed(authority);
            Err(LinkLoss::Violation(violation))
        }
    }
}

#[cfg(test)]
#[path = "central_machine_link_test.rs"]
mod tests;
