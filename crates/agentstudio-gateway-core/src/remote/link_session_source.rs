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
use agentstudio_link_core::{GatewayCommand, GatewayOutput};
use agentstudio_link_wire::{
    CheckedPage, EventNumber, PageEnd, PageQuery, PageRequest, RequestId, ScreenFocus,
    SessionRef as LinkSessionRef, SwitchNumber,
};
use futures_util::{Stream, StreamExt, stream};
use tokio::sync::oneshot;

pub use super::follow_output_queue::FollowQueueLimits;
use super::follow_output_queue::{
    FollowDelivery, FollowQueueReceiver, FollowRoute, FollowStop, follow_queue,
};
use crate::ports::task_spawner::{SpawnedTask, TaskSpawner};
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

pub use crate::ports::link_dialer::LinkCommands;
/// How one page ask ended on the link.
enum PageAnswer {
    Published(CheckedPage),
    Ended(PageEnd),
    /// The link did not take the ask (too many in flight); nothing was asked of the daemon.
    NotTaken,
    /// The connection the ask was on was lost, or the link is gone.
    LinkLost,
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
    fn route(&mut self, output: GatewayOutput, commands: &LinkCommands) -> Vec<RequestId> {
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
            GatewayOutput::ConnectionLost { .. } => {
                let let_go = self.pages.keys().copied().collect();
                for (_, waiting) in self.pages.drain() {
                    let _ = waiting.send(PageAnswer::LinkLost);
                }
                self.stop_follow(FollowStop::Lost);
                return let_go;
            }
            GatewayOutput::PeerIdentityNotCurrent { .. } => self.stop_follow(FollowStop::Lost),
            GatewayOutput::WorkspaceTicketRefused {
                reason: agentstudio_link_wire::TicketRefusalReason::AuthorityUnavailable,
                ..
            } => {}
            GatewayOutput::WorkspaceTicketRefused { .. } => {
                self.stop_follow(FollowStop::NotAdmitted)
            }
            GatewayOutput::CommandReply { .. } | GatewayOutput::CommandStreamFailed { .. } => {}
            other => self.follow_output(other, commands),
        }
        Vec::new()
    }

    fn answer(&mut self, request: RequestId, answer: PageAnswer) {
        if let Some(waiting) = self.pages.remove(&request) {
            let _ = waiting.send(answer);
        }
    }

    fn stop_follow(&mut self, reason: FollowStop) {
        if let Some(route) = self.follow.take() {
            route.sink.stop(reason);
        }
    }

    fn follow_output(&mut self, output: GatewayOutput, commands: &LinkCommands) {
        let Some(route) = self.follow.as_mut() else {
            return;
        };
        if let Err(reason) = route.forward(output) {
            self.stop_follow(reason);
            // Order the close before any replacement open under the same routes lock.
            commands(GatewayCommand::CloseFollow);
        }
    }

    /// Makes `route` the one observation following; the one it replaces is told so.
    fn follow_with(&mut self, route: FollowRoute) {
        if let Some(replaced) = self.follow.replace(route) {
            replaced.sink.stop(FollowStop::Replaced);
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
pub struct LinkSessionSource<S: TaskSpawner> {
    pub(super) version: agentstudio_link_wire::WireVersion,
    pub(super) spawner: S,
    pub(super) commands: LinkCommands,
    pub(super) addresses: Arc<dyn LinkSessionAddresses>,
    /// The one command owner, once the source drives sessions (`link_session_driving`).
    pub(super) driving: Arc<OnceLock<Arc<LinkCommandOwner>>>,
    routes: Arc<Mutex<OutputRoutes>>,
    pages: PageClient,
    /// The screen's newest switch, once it made one. Only `switch_focus` moves it; every page
    /// ask and follow carries it, so a read of another tab never takes the screen (R10).
    next_follow: AtomicU64,
    follow_limits: FollowQueueLimits,
    _output_reader: SpawnedTask,
}
impl<S: TaskSpawner> LinkSessionSource<S> {
    pub fn new(
        commands: LinkCommands,
        outputs: impl Stream<Item = GatewayOutput> + Send + 'static,
        addresses: Arc<dyn LinkSessionAddresses>,
    ) -> Self
    where
        S: Default,
    {
        Self::with_spawner(commands, outputs, addresses, S::default())
    }
    pub fn with_spawner(
        commands: LinkCommands,
        outputs: impl Stream<Item = GatewayOutput> + Send + 'static,
        addresses: Arc<dyn LinkSessionAddresses>,
        spawner: S,
    ) -> Self {
        let routes = Arc::new(Mutex::new(OutputRoutes::default()));
        let driving = Arc::new(OnceLock::new());
        let output_reader = spawner.spawn(Box::pin(read_outputs(
            Box::pin(outputs),
            routes.clone(),
            commands.clone(),
            Arc::clone(&driving),
        )));
        Self {
            version: agentstudio_link_wire::CURRENT_WIRE_VERSION,
            pages: PageClient::new(commands.clone(), routes.clone()),
            commands,
            addresses,
            driving,
            routes,
            next_follow: AtomicU64::new(1),
            follow_limits: FollowQueueLimits::default(),
            _output_reader: output_reader,
            spawner,
        }
    }

    #[must_use]
    pub fn with_follow_queue_limits(mut self, limits: FollowQueueLimits) -> Self {
        self.follow_limits = limits;
        self
    }
}
mod client_tools;
mod queue_refresh;
use queue_refresh::PageClient;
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
        let let_go = lock(&routes).route(output, &commands);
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
    pages: PageClient,
    session: LinkSessionRef,
    outputs: FollowQueueReceiver,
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
                FollowDelivery::Output(output) => output,
                FollowDelivery::Stopped(reason) => {
                    return Some((reason.observation(follow.cursor.current()), None));
                }
                FollowDelivery::Closed => {
                    return Some((SessionObservation::Ended(EndReason::Lost), None));
                }
            };
            match follow_step(output, &mut follow.cursor) {
                FollowStep::Show(observation) => return Some((observation, Some(follow))),
                FollowStep::End(reason) => {
                    return Some((SessionObservation::Ended(reason), None));
                }
                FollowStep::RefreshQueue => match follow
                    .pages
                    .queue(follow.session.clone(), &follow.cancellation)
                    .await
                {
                    Ok(event) => {
                        let observation = follow.cursor.live(event);
                        return Some((observation, Some(follow)));
                    }
                    Err(reason) => return Some((SessionObservation::Ended(reason), None)),
                },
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

impl<S: TaskSpawner> SessionSource for LinkSessionSource<S> {
    async fn local_activity(
        &self,
        target: SessionRef,
        cancel: CancellationToken,
    ) -> agentstudio_gateway_contract::session_activity::Activity {
        self.read_local_activity(target, cancel).await
    }
    fn reachable(
        &self,
        endpoint: &agentstudio_gateway_contract::session_contract::EndpointRef,
    ) -> bool {
        let _ = endpoint;
        lock(&self.routes).serving == LinkServing::Serving
    }
    fn client_tools_available(&self) -> bool {
        true
    }
    async fn client_tool(
        &self,
        tool: agentstudio_gateway_contract::session_commands_ext_wire::ClientTool,
        cancel: CancellationToken,
    ) -> Result<serde_json::Value, SessionSourceError> {
        self.forward_tool(tool, cancel).await
    }
    /// One Router inspect call on the link for the target's session.
    async fn inspect(
        &self,
        request: InspectArguments,
    ) -> Result<InspectResult, SessionSourceError> {
        let session = self.addresses.resolve(&request.target)?;
        let answer = self
            .pages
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
        self.observe_with_page(request, cancellation, None).await
    }
    async fn observe_with_page(
        &self,
        request: ObserveArguments,
        cancellation: CancellationToken,
        baseline: Option<&mut Option<crate::session::session_source::SourcePage>>,
    ) -> Result<ObservationStream, SessionSourceError> {
        let session = self.addresses.resolve(&request.target)?;
        let newest = SourcePageRequest {
            target: request.target.clone(),
            selector: SourcePageSelector::Newest,
            item_limit: newest_page_items(request.max_events),
            max_bytes: u32::try_from(request.max_bytes).unwrap_or(u32::MAX),
        };
        let mut queue = super::link_page_calls::QueueCut::default();
        let outcome = self
            .pages
            .newest(session.clone(), &newest, &cancellation, &mut queue)
            .await
            .map_err(source_error)?;
        if baseline.is_some() && !matches!(outcome, SourcePageOutcome::Page(_)) {
            return Err(SessionSourceError::Unavailable);
        }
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
        let items = if let Some(slot) = baseline {
            *slot = Some(page);
            Vec::new()
        } else {
            page.items
        };
        let mut history = history_observations(items, queue.open_turn_id, &mut cursor);
        if !queue.entries.is_empty() || queue.unreadable.is_some() {
            history.push(cursor.live(super::link_follow_observations::queue_event(
                queue.entries,
                queue.unreadable,
            )));
        }
        let (sink, outputs) = follow_queue(self.follow_limits);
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
            let current = lock(&self.pages.current_focus);
            let focus = PageClient::stamped_focus(&current, &session);
            (self.commands)(GatewayCommand::OpenFollow {
                session: session.clone(),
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
            pages: self.pages.clone(),
            session,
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
        // A direct page read may beat publication of Central's first list. A
        // known session never waits, and the caller can abandon the read.
        while let Some(mut published) = self.addresses.pending_address(&request.target) {
            tokio::select! {
                biased;
                () = cancellation.cancelled() => return Err(SourceReadError::Cancelled),
                result = published.changed() => result.map_err(|_| unavailable())?,
            }
        }
        let session = self.addresses.resolve(&request.target)?;
        let query = page_query(&request).map_err(|_| unavailable())?;
        match self.pages.ask_page(session, query, &cancellation).await? {
            PageAnswer::Published(page) => page_outcome(page),
            PageAnswer::Ended(end) => Err(page_ending(end)),
            PageAnswer::NotTaken | PageAnswer::LinkLost => Err(unavailable()),
        }
    }

    fn supports_structured_staging(&self) -> bool {
        self.driving
            .get()
            .is_some_and(|owner| owner.supports_structured_staging())
    }

    async fn drive(&self, call: DrivingCall) -> Result<SessionCommandResult, SessionSourceError> {
        let parent = call.target().clone();
        let result = self.drive_on_link(call).await?;
        if matches!(
            result.outcome,
            agentstudio_gateway_contract::session_command_wire::SessionCommandOutcome::OnRecord { .. }
        ) && let Some(ending) = result.router_reply.as_ref().and_then(|r| r.get("ending"))
            && let Some(owner) = self.driving.get()
        {
            self.addresses
                .record_ending(&parent, ending, owner.clock().now_unix_ms());
        }
        Ok(result)
    }

    /// Takes the screen's switch when it is newer than the newest one taken, and tells the
    /// daemon at once, so it offers the new session first (R10). A late or repeated switch
    /// changes nothing and sends nothing.
    async fn switch_focus(
        &self,
        target: SessionRef,
        switch_number: u64,
    ) -> Result<SessionFocusResult, SessionSourceError> {
        let session = self.addresses.resolve(&target)?;
        let mut current = lock(&self.pages.current_focus);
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
        match self
            .pages
            .ask_page(carrier.clone(), query, &cancellation)
            .await?
        {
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
