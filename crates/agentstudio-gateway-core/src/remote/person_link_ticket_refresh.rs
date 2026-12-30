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

/// Only answers on a previously admitted connection belong to renewal.
/// The first ticket on a dial belongs to the launcher or reconnector.
pub enum RenewalEvent {
    Offline,
    Online,
    Answer(Result<(), agentstudio_link_wire::TicketRefusalReason>),
}

pub struct RenewalLink {
    pub reloads: Option<mpsc::Receiver<()>>,
    pub present: Box<dyn Fn(WorkspaceTicketBytes) + Send>,
    pub events: mpsc::UnboundedReceiver<RenewalEvent>,
}

struct Renewal {
    due: u64,
    issued: Option<super::central_person_link::IssuedWorkspaceTicket>,
    backoff: u64,
    online: bool,
    outstanding: usize,
    refused: bool,
}

impl Renewal {
    fn answer(&mut self, event: RenewalEvent, now: u64) {
        match event {
            RenewalEvent::Offline | RenewalEvent::Online => {
                self.online = matches!(event, RenewalEvent::Online);
                self.refused = false;
                self.outstanding = 0;
            }
            RenewalEvent::Answer(result) => {
                // Control replies are ordered. A forced renewal can overtake
                // an unanswered presentation. Only the latest decides its retry.
                if self.outstanding == 0 {
                    return;
                }
                self.outstanding -= 1;
                self.refused = result.is_err();
                if self.outstanding != 0 {
                    return;
                }
                if matches!(
                    result,
                    Err(agentstudio_link_wire::TicketRefusalReason::AuthorityUnavailable)
                ) {
                    self.due = now.saturating_add(self.backoff * 1000);
                    self.backoff = (self.backoff * 2).min(15);
                    return;
                }
                if let Some(ticket) = &self.issued {
                    self.due = next_refresh_due_unix_ms(now, ticket.expires_at_ms);
                }
            }
        }
        self.backoff = 1;
        self.issued = None;
    }
}

/// SIGHUP always asks Central. Only a transient refusal can reuse a ticket.
pub fn keep_ticket_fresh<T: crate::ports::central_endpoint::CentralEndpointTarget>(
    client: Arc<CentralPersonLinkClient<T>>,
    diagnostics: Arc<dyn crate::ports::diagnostic_sink::DiagnosticSink>,
    clock: Arc<dyn LinkClock>,
    scope: TicketScope,
    first_expires_at_ms: u64,
    mut refresh_now: mpsc::Receiver<()>,
    mut link: RenewalLink,
) -> impl std::future::Future<Output = ()> {
    use crate::ports::diagnostic_sink::GatewayDiagnostic;
    let mut renewal = Renewal {
        due: refresh_due_unix_ms(clock.now_unix_ms(), first_expires_at_ms),
        issued: None,
        backoff: 1,
        online: true,
        outstanding: 0,
        refused: false,
    };
    let mut asked_for = true;
    let mut recovered = client.recoveries();
    let mut next_recovery = clock.now();
    async move {
        loop {
            let due = clock.sleep_until(instant_at_unix_ms(clock.as_ref(), renewal.due));
            let forced = tokio::select! {
                biased;
                event=link.events.recv()=>{
                    let Some(event)=event else{return};
                    if let RenewalEvent::Answer(Err(reason)) = &event {
                        diagnostics.emit(GatewayDiagnostic::RefreshRefused(format!("{reason:?}")));
                    }
                    renewal.answer(event,clock.now_unix_ms());
                    continue;
                }
                result=async {
                    if clock.now()<next_recovery{clock.sleep_until(next_recovery).await;}
                    recovered.changed().await
                },if renewal.online=>{
                    if result.is_err(){return;}
                    next_recovery=clock.now().after(RETRY_AFTER);
                    if renewal.refused && renewal.backoff==1 {continue;}
                    true
                }
                Some(())=async { match link.reloads.as_mut(){Some(rx)=>rx.recv().await,None=>std::future::pending().await} },if renewal.online=>true,
                rang=refresh_now.recv(),if asked_for && renewal.online=>{
                    if rang.is_none(){asked_for=false;continue;}
                    // A denied read must not race a pending presentation, restart transient
                    // backoff, or turn a permanent refusal into a retry. SIGHUP is separate.
                    if renewal.outstanding>0 || renewal.refused {continue;}
                    true
                }
                ()=due,if renewal.online=>false,
            };
            let now = clock.now_unix_ms();
            if forced
                || renewal.outstanding > 0
                || renewal
                    .issued
                    .as_ref()
                    .is_none_or(|t| now >= t.expires_at_ms)
            {
                renewal.issued = None;
                match client
                    .issue_machine_capability_ticket(
                        scope.machine_id.clone(),
                        scope.workspace_ids.clone(),
                    )
                    .await
                {
                    Ok(ticket) if ticket.expires_at_ms > clock.now_unix_ms() => {
                        // If this call itself repaired the socket, this ticket is already fresh.
                        recovered.borrow_and_update();
                        renewal.issued = Some(ticket)
                    }
                    result => {
                        let reason = result.err().map_or_else(
                            || "ticket already expired".to_owned(),
                            |err| err.to_string(),
                        );
                        renewal.due = clock.now_unix_ms().saturating_add(millis(RETRY_AFTER));
                        diagnostics.emit(GatewayDiagnostic::RefreshRefused(reason));
                        continue;
                    }
                }
            }
            let Some(ticket) = &renewal.issued else {
                continue;
            };
            // A missing answer cannot suppress the next ordinary renewal.
            renewal.due = next_refresh_due_unix_ms(clock.now_unix_ms(), ticket.expires_at_ms);
            renewal.outstanding = renewal.outstanding.saturating_add(1);
            diagnostics.emit(GatewayDiagnostic::RefreshSent);
            (link.present)(ticket.ticket.clone());
        }
    }
}
