//! Opening a search hit in the transcript. The messages on screen stay until the hit's page
//! has arrived, so a refused hit leaves them as they are.
use crate::{
    SwitchboardTransport,
    attached_session::Attachment,
    page_in_flight::PagePurpose,
    page_steps::{PageJob, PageRefusal, PageStep},
};
use agentstudio_gateway_contract::{
    session_contract::SessionRef,
    session_read_wire::{ReadPageReply, SearchHitRef},
};
use agstui_driving_core::BackendError;
use agstui_projection::{PageTicket, ProjectionNotice};

pub enum SearchJump {
    Around(SearchHitRef),
    NewestThroughHit(SearchHitRef),
}

/// Why a search hit is not shown in the transcript.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum JumpRefusal {
    #[error("This match is too deep to open in the transcript (over {limit} messages back)")]
    TooDeep { limit: u32 },
    #[error("This match is no longer in the session. Search again")]
    Expired,
    #[error("This match could not be opened")]
    Unavailable,
    #[error(
        "{}",
        agstui_projection::router_reason_words::ARCHIVED_HISTORY_UNAVAILABLE
    )]
    ArchivedHistoryUnavailable,
    /// The reader moved on before the page arrived, so there is nothing to tell.
    #[error("The reader moved on")]
    MovedOn,
}

struct SettledJump {
    opened: Result<(), JumpRefusal>,
    /// Brings in messages saved while a refused hit was on its way.
    missed: Option<(PageJob, PageStep)>,
}

impl From<PageRefusal> for JumpRefusal {
    fn from(refusal: PageRefusal) -> Self {
        match refusal {
            PageRefusal::Superseded => Self::MovedOn,
            PageRefusal::Notice(ProjectionNotice::HitTooDeep { limit }) => Self::TooDeep { limit },
            PageRefusal::Notice(ProjectionNotice::HitExpired) => Self::Expired,
            PageRefusal::Invalid | PageRefusal::Notice(_) => Self::Unavailable,
        }
    }
}

impl Attachment {
    /// Takes the page of a search hit, for the store's next request to carry.
    fn publish_jump(
        &mut self,
        ticket: &PageTicket,
        reply: ReadPageReply,
    ) -> Result<(), JumpRefusal> {
        self.publish_page(ticket, reply)?;
        self.remember_displayed_page();
        // Edges of the replaced window lead nowhere in this one.
        self.cursors.clear();
        self.record_older_edge(ticket);
        self.started_live_messages.clear();
        self.jump_published = true;
        Ok(())
    }
}

impl SearchJump {
    /// Reads the page that holds a search hit. Once it returns, the next request for the
    /// newest page answers with that page.
    pub async fn open(
        self,
        transport: &SwitchboardTransport,
        target: &SessionRef,
    ) -> Result<(), JumpRefusal> {
        let request = {
            let mut state = transport.lock();
            let a = state
                .attachment
                .as_mut()
                .filter(|a| &a.target == target && !a.projection.revoked())
                .ok_or(JumpRefusal::MovedOn)?;
            let request = match self {
                SearchJump::Around(hit) => a.projection.request_around(hit),
                SearchJump::NewestThroughHit(hit) => a.projection.request_newest_through_hit(hit),
            };
            a.send_page(request, PagePurpose::Jump)
        };
        let (pending, answer) = transport
            .exchange_page(request)
            .await
            .ok_or(JumpRefusal::MovedOn)?;
        let SettledJump { opened, missed } =
            SettledJump::settle(transport, target, &pending.ticket, answer)?;
        drop(pending);
        if let Some((job, step)) = missed {
            // The transcript stays as it is when this read fails too. The next page heals it.
            let _ = job.finish(transport, step).await;
        }
        transport.notify_change();
        opened
    }
}

impl SettledJump {
    /// Publishes the hit's page, or settles its refusal.
    fn settle(
        transport: &SwitchboardTransport,
        target: &SessionRef,
        ticket: &PageTicket,
        answer: Result<ReadPageReply, BackendError>,
    ) -> Result<Self, JumpRefusal> {
        let mut state = transport.lock();
        if state.generation != ticket.open_id {
            return Err(JumpRefusal::MovedOn);
        }
        let archived = state.is_archived(target);
        let a = state
            .attachment
            .as_mut()
            .filter(|a| &a.target == target && !a.projection.revoked())
            .ok_or(JumpRefusal::MovedOn)?;
        let needed_fresh_cut = a.projection.needs_fresh_cut();
        let opened = match answer {
            Ok(reply) => a.publish_jump(ticket, reply),
            Err(error) => {
                a.projection
                    .fail_in_flight(ticket.clone(), error.to_string());
                Err(if archived {
                    JumpRefusal::ArchivedHistoryUnavailable
                } else {
                    JumpRefusal::Unavailable
                })
            }
        };
        if !archived && needed_fresh_cut && !a.projection.needs_fresh_cut() {
            transport
                .attached
                .send_replace(Some((ticket.open_id, target.clone())));
        }
        let mut job = PageJob::missed_messages();
        let missed = if opened.is_err() && a.projection.needs_fresh_cut() {
            job.next_step(a).ok()
        } else {
            None
        };
        Ok(Self {
            opened,
            missed: missed.map(|step| (job, step)),
        })
    }
}
