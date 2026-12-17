//! One subscribed WebSocket. The scope and sync budget are checked before publication.
use crate::central_authority_feed::{
    CentralAuthorityFeed, FeedOutcome, FeedViolation, fail_closed,
};
use agentstudio_link_quiche::{DaemonAuthority, LinkClock};
use central_link_protocol::ticket_authority_feed::{
    AuthorityDelta, AuthorityFloor, MAX_PUBLISHED_TICKET_KEYS, SubscribeTicketAuthority,
    TicketAuthorityFeedFrame,
};
use central_link_protocol::{
    DataFrame, FrameDirection, LINK_MAX_TEXT_BYTES, LinkFrame, PersonLinkCloseCode, ProtocolError,
    decode_text, encode_text,
};
use futures_util::{SinkExt as _, StreamExt as _};
use std::fmt;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use workspace_capability_ticket::PersonId;
use workspace_ids::TicketAuthoritySyncId;

/// The longest a dial and WebSocket handshake may take.
pub const CONNECT_LIMIT: Duration = Duration::from_secs(10);
/// How often the daemon sends Central's literal `ping`.
pub const HEARTBEAT: Duration = Duration::from_secs(20);
/// How long Central may say nothing before the link counts as lost.
pub const SILENCE_LIMIT: Duration = Duration::from_secs(60);

pub(crate) const PERSON_RECONNECT_CLOSE_CODE: u16 = PersonLinkCloseCode::Reconnect.code();
pub(crate) type CentralSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Why one session ended. None carries the token or Central's text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkLoss {
    /// The URL could not be made into a WebSocket request.
    RequestRefused,
    /// No socket: DNS, TCP, TLS or the handshake failed.
    Unreachable,
    /// Central answered the upgrade with this HTTP status.
    UpgradeRefused {
        status: u16,
    },
    /// The dial took longer than `CONNECT_LIMIT`.
    ConnectTimedOut,
    /// Central closed the socket.
    Closed,
    CloseCode(u16),
    ScopePersonMismatch,
    SyncLimit,
    SyncTimedOut,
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
            Self::CloseCode(code) => write!(formatter, "closed-{code}"),
            Self::ScopePersonMismatch => formatter.write_str("scope-person-mismatch"),
            Self::SyncLimit => formatter.write_str("sync-limit"),
            Self::SyncTimedOut => formatter.write_str("sync-timeout"),
            Self::Closed => formatter.write_str("closed"),
            Self::Transport => formatter.write_str("transport"),
            Self::Silent => formatter.write_str("silent"),
            Self::Violation(violation) => write!(formatter, "violation ({violation})"),
            Self::MalformedFrame => formatter.write_str("malformed-frame"),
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
pub(crate) fn install_tls_provider() {
    let _already = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

pub(crate) fn socket_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(LINK_MAX_TEXT_BYTES))
        .max_frame_size(Some(LINK_MAX_TEXT_BYTES))
}

pub(crate) fn random_seed() -> Option<u64> {
    use aws_lc_rs::rand::{SecureRandom as _, SystemRandom};
    let mut bytes = [0; 8];
    SystemRandom::new().fill(&mut bytes).ok()?;
    Some(u64::from_ne_bytes(bytes))
}

const MAX_SYNC_TOTAL_BYTES: usize = 16 * 1024 * 1024;
const MAX_SYNC_TOTAL_FLOORS: usize = 65_536;
const MAX_CATCHUP_EVENTS: usize = 16_384;
const MAX_SYNC_DURATION: Duration = Duration::from_secs(30);

#[derive(Clone, Copy)]
pub(crate) enum FeedScopeExpectation {
    AnyMachineMember,
    SinglePerson(PersonId),
}

impl FeedScopeExpectation {
    fn check(self, floor: &AuthorityFloor) -> Result<(), LinkLoss> {
        if let Self::SinglePerson(expected) = self
            && let AuthorityFloor::Person { person_id, .. }
            | AuthorityFloor::Membership { person_id, .. } = floor
            && person_id.as_str().parse::<PersonId>().ok() != Some(expected)
        {
            return Err(LinkLoss::ScopePersonMismatch);
        }
        Ok(())
    }
}

#[derive(Default)]
struct SyncBudget {
    bytes: usize,
    floors: usize,
    events: usize,
    keys: usize,
}
impl SyncBudget {
    fn account_bytes(&mut self, n: usize) -> Result<(), LinkLoss> {
        self.bytes = self.bytes.saturating_add(n);
        if self.bytes > MAX_SYNC_TOTAL_BYTES {
            return Err(LinkLoss::SyncLimit);
        }
        Ok(())
    }
    fn account(
        &mut self,
        frame: &TicketAuthorityFeedFrame,
        scope: FeedScopeExpectation,
        syncing: bool,
    ) -> Result<(), LinkLoss> {
        match frame {
            TicketAuthorityFeedFrame::SyncChunk(chunk) => {
                for floor in &chunk.floors {
                    scope.check(floor)?;
                }
                self.floors += chunk.floors.len();
                self.keys += chunk.ticket_keys.len();
            }
            TicketAuthorityFeedFrame::Push(push) => {
                if let AuthorityDelta::Floor { floor } = &push.delta {
                    scope.check(floor)?;
                    if syncing {
                        self.floors += 1
                    }
                }
                if syncing {
                    self.events += 1;
                    if matches!(push.delta, AuthorityDelta::TicketKeyStaged { .. }) {
                        self.keys += 1
                    }
                }
            }
            TicketAuthorityFeedFrame::Ready(_) | TicketAuthorityFeedFrame::Refused(_) => {}
        }
        if self.floors > MAX_SYNC_TOTAL_FLOORS
            || self.events > MAX_CATCHUP_EVENTS
            || self.keys > MAX_PUBLISHED_TICKET_KEYS
        {
            return Err(LinkLoss::SyncLimit);
        }
        Ok(())
    }
}

struct SessionFence<'a>(&'a DaemonAuthority);
impl Drop for SessionFence<'_> {
    fn drop(&mut self) {
        fail_closed(self.0)
    }
}

pub(crate) enum SessionProgress<'a> {
    Ready(&'a TicketAuthoritySyncId),
    Stable(u64),
}

/// The callback may arm one epoch-bound stability timer when Ready is published.
pub(crate) async fn run_session<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    mut socket: WebSocketStream<S>,
    target: &workspace_ids::MachineId,
    authority: &DaemonAuthority,
    scope: FeedScopeExpectation,
    mut progress: impl FnMut(SessionProgress<'_>) -> Option<(u64, u64)>,
) -> Result<(), LinkLoss> {
    let _fence = SessionFence(authority);
    let clock = authority.clock();
    let mut last_heard = clock.now();
    let sync_deadline = last_heard.after(MAX_SYNC_DURATION);
    let sync_id = fresh_sync_id(clock.as_ref()).ok_or(LinkLoss::RequestRefused)?;
    let subscribe = LinkFrame::Data(DataFrame::SubscribeTicketAuthority(
        SubscribeTicketAuthority {
            sync_id: sync_id.clone(),
            target_machine_id: target.clone(),
        },
    ));
    let text =
        encode_text(&subscribe, FrameDirection::ToCentral).map_err(|_| LinkLoss::RequestRefused)?;
    tokio::select! {
        biased;
        () = clock.sleep_until(sync_deadline) => return Err(LinkLoss::SyncTimedOut),
        sent = socket.send(Message::text(text)) => sent.map_err(|_| LinkLoss::Transport)?,
    }
    let mut feed = CentralAuthorityFeed::subscribed(sync_id);
    let mut budget = SyncBudget::default();
    let phase = random_seed().ok_or(LinkLoss::RequestRefused)? % 20_000 + 1;
    let mut next_ping = last_heard.after(Duration::from_millis(phase));
    let mut stability = None;
    loop {
        let now = clock.now();
        let silent_at = last_heard.after(SILENCE_LIMIT);
        let deadline = if feed.is_ready() {
            silent_at
        } else {
            sync_deadline.min(silent_at)
        };
        if !feed.is_ready() && now.has_reached(sync_deadline) {
            return Err(LinkLoss::SyncTimedOut);
        }
        if now.has_reached(silent_at) {
            return Err(LinkLoss::Silent);
        }
        if let Some((at, epoch)) = stability
            && now.has_reached(at)
        {
            progress(SessionProgress::Stable(epoch));
            stability = None;
        }
        if now.has_reached(next_ping) {
            tokio::select! {
                biased;
                () = clock.sleep_until(deadline) => continue,
                sent = socket.send(Message::text("ping")) => sent.map_err(|_| LinkLoss::Transport)?,
            }
            next_ping = clock.now().after(HEARTBEAT);
        }
        let mut wake = next_ping.min(deadline);
        if let Some((at, _)) = stability {
            wake = wake.min(at)
        }
        let message = tokio::select! {
            biased;
            () = clock.sleep_until(wake) => continue,
            message = socket.next() => message,
        };
        let text = match message {
            Some(Ok(Message::Close(Some(frame))))
                if matches!(scope, FeedScopeExpectation::SinglePerson(_)) =>
            {
                return Err(match u16::from(frame.code) {
                    code @ (1011 | 1008 | PERSON_RECONNECT_CLOSE_CODE) => LinkLoss::CloseCode(code),
                    _ => LinkLoss::Closed,
                });
            }
            None | Some(Ok(Message::Close(_))) => return Err(LinkLoss::Closed),
            Some(Err(_)) => return Err(LinkLoss::Transport),
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Pong(_))) => {
                last_heard = clock.now();
                continue;
            }
            Some(Ok(Message::Ping(_))) => continue,
            Some(Ok(_)) => return Err(LinkLoss::MalformedFrame),
        };
        last_heard = clock.now();
        if !feed.is_ready() {
            if last_heard.has_reached(sync_deadline) {
                return Err(LinkLoss::SyncTimedOut);
            }
            budget.account_bytes(text.len())?;
        }
        let data = match decode_text(&text, FrameDirection::ToRouter) {
            Ok(LinkFrame::Data(data)) => data,
            Ok(LinkFrame::Pong) | Err(ProtocolError::UnknownTypedCall { .. }) => continue,
            Ok(LinkFrame::Ping) | Err(_) => return Err(LinkLoss::MalformedFrame),
        };
        let Ok(frame) = data.into_ticket_authority_frame() else {
            continue;
        };
        let syncing = !feed.is_ready();
        budget.account(&frame, scope, syncing)?;
        match feed.apply(frame) {
            FeedOutcome::Pending => {}
            FeedOutcome::FailClosed(reason) => return Err(LinkLoss::Violation(reason)),
            FeedOutcome::Publish {
                authority: published,
                became_ready,
            } => {
                if syncing && clock.now().has_reached(sync_deadline) {
                    return Err(LinkLoss::SyncTimedOut);
                }
                published.install_into(authority);
                if became_ready
                    && let Some((epoch, delay)) = progress(SessionProgress::Ready(feed.sync_id()))
                {
                    stability = Some((clock.now().after(Duration::from_millis(delay)), epoch));
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "central_authority_session_test.rs"]
mod tests;
