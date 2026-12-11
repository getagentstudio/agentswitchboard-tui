//! The gateway's session source over the link (M10; R5, R6, R7, R9, R15, R54): every page
//! read is one Router page call on the link, and an observation is the newest page followed
//! by the live follow after its cut.
//!
//! One task reads the link's outputs and hands each to whoever waits for it: a page's ending
//! to its read, a follow's outputs to the observation following. A read its caller stops,
//! by cancelling or by letting go of it, cancels its page on the link at once (R9).
//!
//! Inspect and search are each one Router call on the link too (`link_inspect_search`). Dialling
//! again after a lost link belongs to whoever holds Central's introduction and the workspace
//! ticket; this source tells the screen `lost` and leaves the dial to them. Until a newer
//! connection admits reads, every read, inspect and search fails at once as unavailable
//! (`link_serving_state`).

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use agentstudio_gateway_contract::{
    observation_records::{EndReason, GapReason, SessionObservation},
    session_command_wire::SessionCommandResult,
    session_contract::{InspectArguments, InspectResult, ObserveArguments, SessionRef},
    session_focus_wire::SessionFocusResult,
    session_read_wire::ORDINARY_PAGE_MESSAGE_LIMIT,
};
use agentstudio_link_core::FollowEffect;
use agentstudio_link_quiche::{GatewayCommand, GatewayHandle, GatewayOutput, GatewayOutputs};
use agentstudio_link_wire::{
    CheckedPage, EventNumber, FollowStart, PageEnd, PageQuery, PageRequest, RequestId, ScreenFocus,
    SessionRef as LinkSessionRef, SwitchNumber,
};
use futures_util::{Stream, StreamExt, stream};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::link_command_owner::LinkCommandOwner;
use super::link_follow_observations::{
    FollowStep, ObservationCursor, follow_step, history_observations,
};
use super::link_inspect_search::{inspect_outcome, inspect_query, search_outcome, search_query};
use super::link_page_calls::{page_ending, page_outcome, page_query};
use super::link_serving_state::LinkServing;
use super::link_session_addresses::LinkSessionAddresses;
use crate::session::session_source::{
    DrivingCall, ObservationStream, SessionSource, SessionSourceError, SourcePageOutcome,
    SourcePageRequest, SourcePageSelector, SourceReadError, SourceSearchRequest,
    SourceSearchResult,
};

/// How the source tells the link what to do (in production, `GatewayHandle::send`).
pub type LinkCommands = Arc<dyn Fn(GatewayCommand) + Send + Sync>;

/// How one page ask ended on the link.
enum PageAnswer {
    Published(CheckedPage),
    Ended(PageEnd),
    /// The link did not take the ask (too many in flight); nothing was asked of the daemon.
    NotTaken,
    /// The connection the ask was on was lost, or the link is gone.
    LinkLost,
}

/// What reaches the observation following a session.
enum FollowFeed {
    Output(GatewayOutput),
    /// A newer observation took the link's one live follow: this one is closed.
    Replaced,
}

/// The observation following a session: where its outputs go, and, until the link opened
/// this follow, the cut it opens after. Outputs before that belong to the follow it replaced.
struct FollowRoute {
    id: u64,
    opening_after: Option<EventNumber>,
    sink: mpsc::UnboundedSender<FollowFeed>,
}

#[derive(Default)]
struct OutputRoutes {
    pages: HashMap<RequestId, oneshot::Sender<PageAnswer>>,
    follow: Option<FollowRoute>,
    serving: LinkServing,
}

impl OutputRoutes {
    /// Hands one output to whoever waits for it. Returns the page asks a lost connection let
    /// go of, for the link to cancel.
    fn route(&mut self, output: GatewayOutput) -> Vec<RequestId> {
        self.serving = self.serving.after(&output);
        match output {
            GatewayOutput::PagePublished { request, page, .. } => {
                self.answer(request, PageAnswer::Published(page));
            }
            GatewayOutput::PageEnded { request, end } => {
                self.answer(request, PageAnswer::Ended(end));
            }
            GatewayOutput::PageAskRefused { request, .. } => {
                self.answer(request, PageAnswer::NotTaken);
            }
            lost @ GatewayOutput::ConnectionLost { .. } => {
                let let_go = self.pages.keys().copied().collect();
                for (_, waiting) in self.pages.drain() {
                    let _ = waiting.send(PageAnswer::LinkLost);
                }
                self.follow_output(lost);
                return let_go;
            }
            other => self.follow_output(other),
        }
        Vec::new()
    }

    fn answer(&mut self, request: RequestId, answer: PageAnswer) {
        if let Some(waiting) = self.pages.remove(&request) {
            let _ = waiting.send(answer);
        }
    }

    fn follow_output(&mut self, output: GatewayOutput) {
        let Some(route) = self.follow.as_mut() else {
            return;
        };
        if let Some(after) = route.opening_after {
            let opened = matches!(
                output,
                GatewayOutput::Follow(FollowEffect::OpenAttempt(FollowStart::After { position }))
                    if position == after
            );
            if opened {
                route.opening_after = None;
                return;
            }
            // Until this follow opens, only what ends the whole link reaches it.
            let whole_link = matches!(
                output,
                GatewayOutput::ConnectionLost { .. }
                    | GatewayOutput::PeerIdentityNotCurrent { .. }
                    | GatewayOutput::WorkspaceTicketRefused { .. }
            );
            if !whole_link {
                return;
            }
        }
        // An observation no longer read keeps its route until its lease lets go of it, so
        // the lease, not this, closes the follow on the link (R6).
        let _ = route.sink.send(FollowFeed::Output(output));
    }

    /// Makes `route` the one observation following; the one it replaces is told so.
    fn follow_with(&mut self, route: FollowRoute) {
        if let Some(replaced) = self.follow.replace(route) {
            let _ = replaced.sink.send(FollowFeed::Replaced);
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn unavailable() -> SourceReadError {
    SessionSourceError::Unavailable.into()
}

/// The source behind the gateway when its sessions live on another Mac.
pub struct LinkSessionSource {
    pub(super) commands: LinkCommands,
    pub(super) addresses: Arc<dyn LinkSessionAddresses>,
    /// The one command owner, once the source drives sessions (`link_session_driving`).
    pub(super) driving: Arc<OnceLock<Arc<LinkCommandOwner>>>,
    routes: Arc<Mutex<OutputRoutes>>,
    next_request: AtomicU64,
    /// The screen's newest switch, once it made one. Only `switch_focus` moves it; every page
    /// ask and follow carries it, so a read of another tab never takes the screen (R10).
    current_focus: Mutex<Option<ScreenFocus>>,
    next_follow: AtomicU64,
    output_reader: JoinHandle<()>,
}

impl Drop for LinkSessionSource {
    fn drop(&mut self) {
        self.output_reader.abort();
    }
}

impl LinkSessionSource {
    /// A source that sends `commands` to the link and reads its `outputs`. Call inside a
    /// Tokio runtime: it starts the task that reads the outputs.
    pub fn new(
        commands: LinkCommands,
        outputs: impl Stream<Item = GatewayOutput> + Send + 'static,
        addresses: Arc<dyn LinkSessionAddresses>,
    ) -> Self {
        let routes = Arc::new(Mutex::new(OutputRoutes::default()));
        let driving = Arc::new(OnceLock::new());
        let output_reader = tokio::spawn(read_outputs(
            Box::pin(outputs),
            routes.clone(),
            commands.clone(),
            Arc::clone(&driving),
        ));
        Self {
            commands,
            addresses,
            driving,
            routes,
            next_request: AtomicU64::new(1),
            current_focus: Mutex::new(None),
            next_follow: AtomicU64::new(1),
            output_reader,
        }
    }

    /// A source over the gateway end of the link and the queue to the screen it hands on.
    pub fn over_gateway(
        handle: GatewayHandle,
        outputs: GatewayOutputs,
        addresses: Arc<dyn LinkSessionAddresses>,
    ) -> Self {
        let outputs = stream::unfold(outputs, |mut outputs| async move {
            outputs.recv().await.map(|output| (output, outputs))
        });
        Self::new(
            Arc::new(move |command| handle.send(command)),
            outputs,
            addresses,
        )
    }

    /// The focus a request carries: the screen's newest switch, or, before the screen made
    /// any, switch 0 naming the session asked for, which any real switch replaces.
    fn stamped_focus(current: &Option<ScreenFocus>, session: &LinkSessionRef) -> ScreenFocus {
        current.clone().unwrap_or_else(|| ScreenFocus {
            switch_number: SwitchNumber(0),
            session: session.clone(),
        })
    }

    /// Asks the link for one page and waits for its answer, or for `cancellation`.
    async fn ask_page(
        &self,
        session: LinkSessionRef,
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
            let focus = Self::stamped_focus(&current, &session);
            (self.commands)(GatewayCommand::RequestPage(PageRequest {
                request_id: request,
                session,
                query,
                focus,
            }));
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

/// Reads the link's outputs until the link is gone, handing each on.
async fn read_outputs(
    mut outputs: Pin<Box<dyn Stream<Item = GatewayOutput> + Send>>,
    routes: Arc<Mutex<OutputRoutes>>,
    commands: LinkCommands,
    driving: Arc<OnceLock<Arc<LinkCommandOwner>>>,
) {
    while let Some(output) = outputs.next().await {
        if let Some(owner) = driving.get() {
            owner.on_output(&output);
        }
        let let_go = lock(&routes).route(output);
        for request in let_go {
            commands(GatewayCommand::CancelPage(request));
        }
    }
    // The link is gone: every page waiting hears it, every later ask fails at once, and the
    // follow's sink closes, which ends its observation as lost.
    let mut routes = lock(&routes);
    routes.serving = LinkServing::Gone;
    for (_, waiting) in routes.pages.drain() {
        let _ = waiting.send(PageAnswer::LinkLost);
    }
    routes.follow = None;
}

/// Lets go of the follow route when its observation ends, is cancelled or is dropped, and
/// closes the follow on the link so the daemon stops its upstream follow (R6), unless a newer
/// observation took the route. The close is sent under the routes lock, as `observe` sends
/// its `OpenFollow`, so a close never reaches the link after a newer follow's open.
struct FollowRouteLease {
    id: u64,
    routes: Arc<Mutex<OutputRoutes>>,
    commands: LinkCommands,
}

impl Drop for FollowRouteLease {
    fn drop(&mut self) {
        let mut routes = lock(&self.routes);
        if routes
            .follow
            .as_ref()
            .is_some_and(|route| route.id == self.id)
        {
            routes.follow = None;
            (self.commands)(GatewayCommand::CloseFollow);
        }
    }
}

struct LiveFollow {
    outputs: mpsc::UnboundedReceiver<FollowFeed>,
    cursor: ObservationCursor,
    cancellation: CancellationToken,
    _lease: FollowRouteLease,
}

/// The follow's outputs as observations, until its first ending.
fn live_observations(follow: LiveFollow) -> impl Stream<Item = SessionObservation> + Send {
    stream::unfold(Some(follow), |follow| async move {
        let mut follow = follow?;
        loop {
            let output = tokio::select! {
                () = follow.cancellation.cancelled() => {
                    return Some((SessionObservation::Ended(EndReason::Cancelled), None));
                }
                output = follow.outputs.recv() => output,
            };
            let output = match output {
                Some(FollowFeed::Output(output)) => output,
                Some(FollowFeed::Replaced) => {
                    return Some((SessionObservation::Ended(EndReason::Closed), None));
                }
                // The task reading the link is gone: nothing more will come.
                None => return Some((SessionObservation::Ended(EndReason::Lost), None)),
            };
            match follow_step(output, &mut follow.cursor) {
                FollowStep::Show(observation) => return Some((observation, Some(follow))),
                FollowStep::End(reason) => {
                    return Some((SessionObservation::Ended(reason), None));
                }
                FollowStep::Nothing => {}
            }
        }
    })
}

fn ended(reason: EndReason) -> ObservationStream {
    Box::pin(stream::iter([SessionObservation::Ended(reason)]))
}

/// The most items the observation's first page asks for.
fn newest_page_items(max_events: usize) -> u32 {
    u32::try_from(max_events)
        .unwrap_or(u32::MAX)
        .clamp(1, ORDINARY_PAGE_MESSAGE_LIMIT)
}

impl SessionSource for LinkSessionSource {
    /// One Router inspect call on the link for the target's session.
    async fn inspect(
        &self,
        request: InspectArguments,
    ) -> Result<InspectResult, SessionSourceError> {
        let session = self
            .addresses
            .link_session(&request.target)
            .ok_or(SessionSourceError::Denied)?;
        let answer = self
            .ask_page(session, inspect_query()?, &CancellationToken::new())
            .await
            .map_err(source_error)?;
        match answer {
            PageAnswer::Published(page) => inspect_outcome(request.target, &page),
            PageAnswer::Ended(end) => Err(source_error(page_ending(end))),
            PageAnswer::NotTaken | PageAnswer::LinkLost => Err(SessionSourceError::Unavailable),
        }
    }

    async fn observe(
        &self,
        request: ObserveArguments,
        cancellation: CancellationToken,
    ) -> Result<ObservationStream, SessionSourceError> {
        let session = self
            .addresses
            .link_session(&request.target)
            .ok_or(SessionSourceError::Denied)?;
        let newest = SourcePageRequest {
            target: request.target.clone(),
            selector: SourcePageSelector::Newest,
            item_limit: newest_page_items(request.max_events),
            max_bytes: u32::try_from(request.max_bytes).unwrap_or(u32::MAX),
        };
        let outcome = self
            .read_page(newest, cancellation.clone())
            .await
            .map_err(|error| match error {
                SourceReadError::Source(error) => error,
                SourceReadError::Cancelled => SessionSourceError::Unavailable,
            })?;
        let mut cursor = ObservationCursor::new(session.history);
        let page = match outcome {
            SourcePageOutcome::Page(page) => page,
            // The newest item does not fit what the screen asked for: nothing of it is sent.
            SourcePageOutcome::ItemTooLarge { .. } => {
                return Ok(Box::pin(stream::iter([SessionObservation::Gap {
                    cursor: cursor.current(),
                    reason: GapReason::EventTooLarge,
                }])));
            }
            SourcePageOutcome::StartAgain(_) => return Ok(ended(EndReason::StartAgain)),
            SourcePageOutcome::HitExpired => return Err(SessionSourceError::Unavailable),
        };
        let after = EventNumber(page.as_of.event().0);
        let history = history_observations(page.items, &mut cursor);
        let (sink, outputs) = mpsc::unbounded_channel();
        let id = self.next_follow.fetch_add(1, Ordering::SeqCst);
        // The follow after the cut, carrying the screen's switch as it stands: observing a
        // session never switches the screen to it (`switch_focus` does). The open is sent under
        // the routes lock, so it is ordered against any lease's close.
        {
            let mut routes = lock(&self.routes);
            // A loss between the page and here would never reach this follow.
            if routes.serving != LinkServing::Serving {
                return Err(SessionSourceError::Unavailable);
            }
            routes.follow_with(FollowRoute {
                id,
                opening_after: Some(after),
                sink,
            });
            let current = lock(&self.current_focus);
            let focus = Self::stamped_focus(&current, &session);
            (self.commands)(GatewayCommand::OpenFollow {
                session,
                after,
                focus,
            });
        }
        let lease = FollowRouteLease {
            id,
            routes: self.routes.clone(),
            commands: self.commands.clone(),
        };
        let live = live_observations(LiveFollow {
            outputs,
            cursor,
            cancellation,
            _lease: lease,
        });
        Ok(Box::pin(stream::iter(history).chain(live)))
    }

    async fn read_page(
        &self,
        request: SourcePageRequest,
        cancellation: CancellationToken,
    ) -> Result<SourcePageOutcome, SourceReadError> {
        let session = self
            .addresses
            .link_session(&request.target)
            .ok_or(SessionSourceError::Denied)?;
        let query = page_query(&request).map_err(|_| unavailable())?;
        match self.ask_page(session, query, &cancellation).await? {
            PageAnswer::Published(page) => page_outcome(page),
            PageAnswer::Ended(end) => Err(page_ending(end)),
            PageAnswer::NotTaken | PageAnswer::LinkLost => Err(unavailable()),
        }
    }

    async fn drive(&self, call: DrivingCall) -> Result<SessionCommandResult, SessionSourceError> {
        self.drive_on_link(call).await
    }

    /// Takes the screen's switch when it is newer than the newest one taken, and tells the
    /// daemon at once, so it offers the new session first (R10). A late or repeated switch
    /// changes nothing and sends nothing.
    async fn switch_focus(
        &self,
        target: SessionRef,
        switch_number: u64,
    ) -> Result<SessionFocusResult, SessionSourceError> {
        let session = self
            .addresses
            .link_session(&target)
            .ok_or(SessionSourceError::Denied)?;
        let mut current = lock(&self.current_focus);
        let current_switch_number = current.as_ref().map_or(0, |focus| focus.switch_number.0);
        if switch_number <= current_switch_number {
            return Ok(SessionFocusResult {
                accepted: false,
                current_switch_number,
            });
        }
        let focus = ScreenFocus {
            switch_number: SwitchNumber(switch_number),
            session,
        };
        *current = Some(focus.clone());
        (self.commands)(GatewayCommand::Switch(focus));
        Ok(SessionFocusResult {
            accepted: true,
            current_switch_number: switch_number,
        })
    }

    /// One Router search call on the link, kept to the sessions of `request.endpoint` this
    /// gateway may read. With none to read, nothing is asked and nothing is found.
    async fn search(
        &self,
        request: SourceSearchRequest,
        cancellation: CancellationToken,
    ) -> Result<SourceSearchResult, SourceReadError> {
        let readable: Vec<(SessionRef, LinkSessionRef)> = self
            .addresses
            .readable_sessions()
            .into_iter()
            .filter(|(target, _)| target.endpoint == request.endpoint)
            .collect();
        // A search names no session; the ask is carried on one the caller may read.
        let Some((_, carrier)) = readable.first() else {
            return Ok(SourceSearchResult {
                hits: Vec::new(),
                truncated: false,
            });
        };
        let query = search_query(&request.words, request.limit)?;
        match self.ask_page(carrier.clone(), query, &cancellation).await? {
            PageAnswer::Published(page) => search_outcome(&page, &readable),
            PageAnswer::Ended(end) => Err(page_ending(end)),
            PageAnswer::NotTaken | PageAnswer::LinkLost => Err(unavailable()),
        }
    }
}

/// An inspect has no reader to cancel it, so a read ending of any other kind is unavailable.
fn source_error(error: SourceReadError) -> SessionSourceError {
    match error {
        SourceReadError::Source(error) => error,
        SourceReadError::Cancelled => SessionSourceError::Unavailable,
    }
}

#[cfg(test)]
#[path = "link_session_source_test.rs"]
mod tests;

#[cfg(test)]
#[path = "link_session_focus_test.rs"]
mod focus_tests;

#[cfg(test)]
#[path = "link_session_inspect_search_test.rs"]
mod inspect_search_tests;

#[cfg(test)]
#[path = "link_session_lost_test.rs"]
mod lost_tests;
