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

pub use crate::central_authority_session::{CONNECT_LIMIT, HEARTBEAT, LinkLoss, SILENCE_LIMIT};
use crate::central_authority_session::{
    CentralSocket, FeedScopeExpectation, SessionProgress, install_tls_provider, run_session,
    socket_config,
};
use agentstudio_link_quiche::{DaemonAuthority, LinkClock};
use hyper::header::{AUTHORIZATION, HeaderValue};
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;

use workspace_ids::TicketAuthoritySyncId;

use crate::central_authority_feed::fail_closed;
use crate::machine_link_settings::MachineLinkSettings;
/// The first wait before dialling again; it doubles up to `MAX_BACKOFF`.
pub const FIRST_BACKOFF: Duration = Duration::from_secs(1);
pub const MAX_BACKOFF: Duration = Duration::from_secs(30);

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
    match tokio_tungstenite::connect_async_tls_with_config(
        request,
        Some(socket_config()),
        false,
        Some(crate::central_tls::central_tls_connector().map_err(|_| LinkLoss::Unreachable)?),
    )
    .await
    {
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
    let mut ready = false;
    let result = run_session(
        socket,
        &settings.target_machine_id,
        authority,
        FeedScopeExpectation::AnyMachineMember,
        |progress| {
            if let SessionProgress::Ready(sync_id) = progress {
                ready = true;
                report(&AuthorityLinkEvent::Ready {
                    sync_id: sync_id.clone(),
                });
            }
            None
        },
    )
    .await;
    (ready, result.err().unwrap_or(LinkLoss::Closed))
}

#[cfg(test)]
#[cfg(feature = "staged-authority")]
#[path = "central_machine_link_test.rs"]
mod tests;
