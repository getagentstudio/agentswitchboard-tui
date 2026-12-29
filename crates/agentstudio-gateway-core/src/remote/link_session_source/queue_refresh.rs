use super::{
    Arc, AtomicU64, CancellationToken, CheckedPage, EndReason, GatewayCommand, LinkCommands,
    LinkServing, LinkSessionRef, Mutex, Ordering, OutputRoutes, PageAnswer, PageEnd, PageQuery,
    PageRequest, RequestId, ScreenFocus, SessionSourceError, SourcePageOutcome, SourcePageRequest,
    SourceReadError, SwitchNumber, inspect_query, lock, oneshot, page_ending, page_query,
    unavailable,
};
use agentstudio_gateway_contract::observation_records::TranscriptEvent;
use switchboard_session_calls as router;

// Page requests from the foreground and from a follow share the same request
// sequence, cancellation leases and screen focus.
#[derive(Clone)]
pub(super) struct PageClient {
    commands: LinkCommands,
    routes: Arc<Mutex<OutputRoutes>>,
    next_request: Arc<AtomicU64>,
    pub(super) current_focus: Arc<Mutex<Option<ScreenFocus>>>,
}
impl PageClient {
    pub(super) fn new(commands: LinkCommands, routes: Arc<Mutex<OutputRoutes>>) -> Self {
        Self {
            commands,
            routes,
            next_request: Arc::new(AtomicU64::new(1)),
            current_focus: Arc::default(),
        }
    }
    pub(super) async fn newest(
        &self,
        session: LinkSessionRef,
        request: &SourcePageRequest,
        cancellation: &CancellationToken,
        queue: &mut super::super::link_page_calls::QueueCut,
    ) -> Result<SourcePageOutcome, SourceReadError> {
        let query = page_query(request).map_err(|_| unavailable())?;
        match self.ask_page(session, query, cancellation).await? {
            PageAnswer::Published(page) => {
                super::super::link_page_calls::page_with_queue(page, queue)
            }
            PageAnswer::Ended(end) => Err(page_ending(end)),
            PageAnswer::NotTaken | PageAnswer::LinkLost => Err(unavailable()),
        }
    }
    pub(super) async fn queue(
        &self,
        session: LinkSessionRef,
        cancellation: &CancellationToken,
    ) -> Result<TranscriptEvent, EndReason> {
        let query = inspect_query().map_err(|_| EndReason::Lost)?;
        let answer = self
            .ask_page(session, query, cancellation)
            .await
            .map_err(|_| EndReason::Cancelled)?;
        let reply = match answer {
            PageAnswer::Published(CheckedPage {
                items,
                end:
                    PageEnd::Answered {
                        item_count: 0,
                        reply,
                    },
            }) if items.is_empty() => reply,
            PageAnswer::Ended(end)
                if matches!(
                    page_ending(end.clone()),
                    SourceReadError::Source(SessionSourceError::Denied)
                ) =>
            {
                return Err(EndReason::NotAdmitted);
            }
            _ => return Err(EndReason::Lost),
        };
        match serde_json::from_slice::<router::InspectResponse>(reply.as_bytes()) {
            Ok(router::SessionCallResponse::Ok {
                waiting_prompts,
                unreadable_waiting,
                ..
            }) => Ok(super::super::link_follow_observations::queue_event(
                waiting_prompts,
                unreadable_waiting,
            )),
            Ok(
                router::SessionCallResponse::Ending {
                    ending: router::SessionReadEnding::Refused,
                }
                | router::SessionCallResponse::PreTargetEnding {
                    ending: router::MachineReadEnding::Refused,
                },
            ) => Err(EndReason::NotAdmitted),
            _ => Err(EndReason::StartAgain),
        }
    }
    pub(super) fn stamped_focus(
        current: &Option<ScreenFocus>,
        session: &LinkSessionRef,
    ) -> ScreenFocus {
        current.clone().unwrap_or_else(|| ScreenFocus {
            switch_number: SwitchNumber(0),
            session: session.clone(),
        })
    }

    /// Asks the link for one page and waits for its answer, or for `cancellation`.
    pub(super) async fn ask_page(
        &self,
        session: LinkSessionRef,
        query: PageQuery,
        cancellation: &CancellationToken,
    ) -> Result<PageAnswer, SourceReadError> {
        self.ask(Some(session), query, cancellation).await
    }
    pub(super) async fn ask(
        &self,
        session: Option<LinkSessionRef>,
        query: PageQuery,
        cancellation: &CancellationToken,
    ) -> Result<PageAnswer, SourceReadError> {
        let request = RequestId(self.next_request.fetch_add(1, Ordering::SeqCst));
        let (answer, answered) = oneshot::channel();
        {
            // Checked and registered under one lock, so a loss either finds this ask waiting
            // and answers it, or came first and the ask is never sent.
            let mut routes = lock(&self.routes);
            if routes.serving != LinkServing::Serving {
                return Ok(PageAnswer::LinkLost);
            }
            routes.pages.insert(request, answer);
        }
        let ask = PageAsk {
            request,
            routes: self.routes.clone(),
            commands: self.commands.clone(),
        };
        {
            // Stamped and sent under the focus lock, so the link sees asks and switches in the
            // order the focus moved.
            let current = lock(&self.current_focus);
            if let Some(session) = session {
                let focus = Self::stamped_focus(&current, &session);
                (self.commands)(GatewayCommand::RequestPage(PageRequest {
                    request_id: request,
                    session,
                    query,
                    focus,
                }));
            } else if let PageQuery::RouterCall {
                tool: agentstudio_link_wire::RouterReadTool::StartOptions,
                arguments,
            } = query
            {
                (self.commands)(GatewayCommand::RequestStartOptions {
                    request_id: request,
                    arguments,
                });
            } else {
                return Err(unavailable());
            }
        }
        let outcome = tokio::select! {
            answer = answered => answer.map_err(|_| unavailable()),
            () = cancellation.cancelled() => Err(SourceReadError::Cancelled),
        };
        drop(ask);
        outcome
    }
}

/// One page ask in flight. Letting go of it before the link answered cancels the page on the
/// link, so the daemon stops its Router read (R9).
struct PageAsk {
    request: RequestId,
    routes: Arc<Mutex<OutputRoutes>>,
    commands: LinkCommands,
}

impl Drop for PageAsk {
    fn drop(&mut self) {
        let still_waiting = lock(&self.routes).pages.remove(&self.request).is_some();
        if still_waiting {
            (self.commands)(GatewayCommand::CancelPage(self.request));
        }
    }
}

#[cfg(test)]
#[path = "queue_refresh_test.rs"]
mod tests;
