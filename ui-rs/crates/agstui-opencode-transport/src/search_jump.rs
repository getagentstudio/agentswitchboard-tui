//! Opening a search hit in the transcript. The messages on screen stay until the hit's page
//! has arrived, so a refused hit leaves them as they are.
use crate::{
    SwitchboardTransport,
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

impl SwitchboardTransport {
    /// Reads the page that holds a search hit. Once it returns, the next request for the
    /// newest page answers with that page.
    pub async fn open_hit(&self, target: &SessionRef, jump: SearchJump) -> Result<(), JumpRefusal> {
        let request = {
            let mut state = self.lock();
            let a = state
                .attachment
                .as_mut()
                .filter(|a| &a.target == target && !a.projection.revoked())
                .ok_or(JumpRefusal::MovedOn)?;
            let request = match jump {
                SearchJump::Around(hit) => a.projection.request_around(hit),
                SearchJump::NewestThroughHit(hit) => a.projection.request_newest_through_hit(hit),
            };
            a.send_page(request, PagePurpose::Jump)
        };
        let (pending, answer) = self
            .exchange_page(request)
            .await
            .ok_or(JumpRefusal::MovedOn)?;
        let SettledJump { opened, missed } = self.settle_jump(target, &pending.ticket, answer)?;
        drop(pending);
        if let Some((job, step)) = missed {
            // The transcript stays as it is when this read fails too. The next page heals it.
            let _ = self.finish_page(job, step).await;
        }
        self.notify_change();
        opened
    }

    /// Publishes the hit's page, or settles its refusal.
    fn settle_jump(
        &self,
        target: &SessionRef,
        ticket: &PageTicket,
        answer: Result<ReadPageReply, BackendError>,
    ) -> Result<SettledJump, JumpRefusal> {
        let mut state = self.lock();
        if state.generation != ticket.open_id {
            return Err(JumpRefusal::MovedOn);
        }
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
                Err(JumpRefusal::Unavailable)
            }
        };
        if needed_fresh_cut && !a.projection.needs_fresh_cut() {
            self.attached
                .send_replace(Some((ticket.open_id, target.clone())));
        }
        let mut job = PageJob::missed_messages();
        let missed = if opened.is_err() && a.projection.needs_fresh_cut() {
            a.next_step(&mut job).ok()
        } else {
            None
        };
        Ok(SettledJump {
            opened,
            missed: missed.map(|step| (job, step)),
        })
    }
}
