//! Keeping the gateway's workspace ticket fresh from Central (`sessions/DEL-23`): before the
//! ticket on the link expires, ask Central's Person-Link for a new one and present it on the
//! live connection (`RefreshWorkspaceTicket`), so reads never stop for an expiry. An asked-for
//! refresh (`SIGHUP`) does the same at once.
//!
//! The next ask is due `min(30 s, a quarter of what is left)` before the current ticket's
//! expiry, on the gateway's one injected clock; a fresh ticket that is already due waits
//! `RETRY_AFTER`. A refused or failed ask is told on stderr and tried again after `RETRY_AFTER`; the ticket on the link keeps its own expiry, after which
//! the daemon releases nothing more under it. Each line printed names the event, never the
//! ticket.

use std::sync::Arc;
use std::time::Duration;

use agentstudio_link_core::{LinkClock, instant_at_unix_ms};
use agentstudio_link_wire::WorkspaceTicketBytes;
use tokio::sync::mpsc;

use super::central_person_link::CentralPersonLinkClient;

/// The most a refresh is asked for before expiry.
pub const MAX_REFRESH_LEAD: Duration = Duration::from_secs(30);
/// How long after a failed ask the next one is made.
pub const RETRY_AFTER: Duration = Duration::from_secs(5);

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// When to ask for the ticket after one that expires at `expires_at_ms`: a quarter of what
/// is left before expiry, but never more than `MAX_REFRESH_LEAD`.
pub fn refresh_due_unix_ms(now_unix_ms: u64, expires_at_ms: u64) -> u64 {
    let remaining = expires_at_ms.saturating_sub(now_unix_ms);
    let lead = (remaining / 4).min(millis(MAX_REFRESH_LEAD));
    expires_at_ms.saturating_sub(lead)
}

/// When to ask again after Central issued a ticket that expires at `expires_at_ms`: its
/// refresh due time, or `RETRY_AFTER` from now when that is not in the future (a ticket that
/// expires at once, or this clock ahead of Central's), so an already-due ticket never makes
/// a hot loop.
pub fn next_refresh_due_unix_ms(now_unix_ms: u64, expires_at_ms: u64) -> u64 {
    let due_unix_ms = refresh_due_unix_ms(now_unix_ms, expires_at_ms);
    if due_unix_ms <= now_unix_ms {
        now_unix_ms.saturating_add(millis(RETRY_AFTER))
    } else {
        due_unix_ms
    }
}

/// What the gateway asks Central for each time: a ticket for this machine, for these
/// workspaces or, absent, every workspace the reader may read there.
#[derive(Clone, Debug)]
pub struct TicketScope {
    pub machine_id: workspace_ids::MachineId,
    pub workspace_ids: Option<Vec<workspace_ids::WorkspaceId>>,
}

/// Runs for the life of the gateway: asks Central for a fresh ticket when the current one's
/// refresh is due, or when `refresh_now` rings, and hands each to `present`.
pub async fn keep_ticket_fresh<T: crate::ports::central_endpoint::CentralEndpointTarget>(
    client: Arc<CentralPersonLinkClient<T>>,
    diagnostics: Arc<dyn crate::ports::diagnostic_sink::DiagnosticSink>,
    clock: Arc<dyn LinkClock>,
    scope: TicketScope,
    first_expires_at_ms: u64,
    mut refresh_now: mpsc::Receiver<()>,
    present: impl Fn(WorkspaceTicketBytes) + Send + 'static,
) {
    let mut due_unix_ms = refresh_due_unix_ms(clock.now_unix_ms(), first_expires_at_ms);
    let mut asked_for = true;
    loop {
        let due = clock.sleep_until(instant_at_unix_ms(clock.as_ref(), due_unix_ms));
        tokio::select! {
            () = due => {}
            rang = refresh_now.recv(), if asked_for => {
                if rang.is_none() {
                    // Nobody can ask any more; the clock alone drives refreshes from here.
                    asked_for = false;
                    continue;
                }
            }
        }
        match client
            .issue_machine_capability_ticket(scope.machine_id.clone(), scope.workspace_ids.clone())
            .await
        {
            Ok(issued) => {
                // Printed before the send, so the daemon's answer never precedes it.
                diagnostics.emit(crate::ports::diagnostic_sink::GatewayDiagnostic::RefreshSent);
                present(issued.ticket);
                due_unix_ms = next_refresh_due_unix_ms(clock.now_unix_ms(), issued.expires_at_ms);
            }
            Err(error) => {
                diagnostics.emit(
                    crate::ports::diagnostic_sink::GatewayDiagnostic::RefreshRefused(
                        error.to_string(),
                    ),
                );
                due_unix_ms = clock.now_unix_ms().saturating_add(millis(RETRY_AFTER));
            }
        }
    }
}
