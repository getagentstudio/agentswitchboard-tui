use std::{future::Future, pin::Pin};

use agentstudio_gateway_contract::{
    observation_records::{RawRouterItem, SessionObservation},
    session_command_wire::SessionCommandResult,
    session_contract::{
        EndpointRef, InspectArguments, InspectResult, ObserveArguments, SessionRef,
    },
    session_focus_wire::SessionFocusResult,
    session_read_wire::{
        DecimalPosition, HitMatch, PageEdge, SearchHit, SearchHitRef, SearchWords, SessionPosition,
        StartAgainReason,
    },
};
use futures_util::Stream;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

#[derive(Debug, thiserror::Error)]
pub enum SessionSourceError {
    #[error("Session is outside the Gateway scope")]
    Denied,
    #[error("Session source is unavailable")]
    Unavailable,
    #[error("Router unreachable")]
    RouterUnreachable,
}

/// How a page read or search ended without an answer. Only these reads can be cancelled by
/// their reader; inspect and observe end through `SessionSourceError` alone.
#[derive(Debug, thiserror::Error)]
pub enum SourceReadError {
    #[error(transparent)]
    Source(#[from] SessionSourceError),
    #[error("Session source read was cancelled")]
    Cancelled,
}

pub type ObservationStream = Pin<Box<dyn Stream<Item = SessionObservation> + Send>>;

/// Which slice of saved items to read from the source (adopted `PageSelector`).
/// `Newest` and `Around` take a fresh pin; `OlderThan` continues one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SourcePageSelector {
    Newest,
    OlderThan {
        pin_id: String,
        before: DecimalPosition,
    },
    Around {
        hit: SearchHitRef,
    },
}

/// One source page request in items (adopted `PageRequest`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourcePageRequest {
    pub target: SessionRef,
    pub selector: SourcePageSelector,
    /// The most items the page may hold.
    pub item_limit: u32,
    /// The most item bytes the page may hold.
    pub max_bytes: u32,
}

/// One page of saved items read as of one pinned event (adopted `PageBody`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourcePage {
    pub pin_id: String,
    pub as_of: SessionPosition,
    /// Items oldest first, each the latest saved body at or before `as_of`.
    pub items: Vec<RawRouterItem>,
    pub older: PageEdge,
    pub newer: PageEdge,
    pub hit: Option<HitMatch>,
}

/// How an authorized source page read ended (adopted `PageResponse` with its target errors).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SourcePageOutcome {
    Page(SourcePage),
    /// The first item the page must hold does not fit the byte budget.
    ItemTooLarge {
        needed_bytes: u64,
    },
    HitExpired,
    StartAgain(StartAgainReason),
}

/// A search over every session of one endpoint the caller may read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceSearchRequest {
    pub endpoint: EndpointRef,
    pub words: SearchWords,
    pub limit: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceSearchResult {
    pub hits: Vec<SearchHit>,
    pub truncated: bool,
}

/// One call of the driving tools (M4), as the screen made it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DrivingCall {
    /// `session_command_submit`: the Router's command request without what the daemon owns.
    Submit {
        target: SessionRef,
        request: Map<String, Value>,
    },
    /// `session_command_interrupt`: a stop for the named turn, first in line (R49).
    Interrupt {
        target: SessionRef,
        request: Map<String, Value>,
    },
    /// `session_command_status`: what happened to a command whose fate is unknown (R43).
    Status {
        target: SessionRef,
        command_id: String,
    },
    /// `session_command_body_range`: a read of part of a large body.
    BodyRange {
        target: SessionRef,
        command_id: String,
        request: Map<String, Value>,
    },
}

impl DrivingCall {
    /// The session the call drives or reads.
    pub fn target(&self) -> &SessionRef {
        match self {
            Self::Submit { target, .. }
            | Self::Interrupt { target, .. }
            | Self::Status { target, .. }
            | Self::BodyRange { target, .. } => target,
        }
    }
}

pub trait SessionSource: Send + Sync {
    /// Local link only. Never fall through to directory, workspace or Central calls.
    fn local_activity(
        &self,
        _target: SessionRef,
        _cancel: CancellationToken,
    ) -> impl Future<Output = agentstudio_gateway_contract::session_activity::Activity> + Send {
        async { agentstudio_gateway_contract::session_activity::Activity::Unknown }
    }
    fn reachable(&self, _endpoint: &EndpointRef) -> bool {
        false
    }
    fn client_tools_available(&self) -> bool {
        false
    }
    fn client_tool(
        &self,
        _tool: agentstudio_gateway_contract::session_commands_ext_wire::ClientTool,
        _cancel: CancellationToken,
    ) -> impl Future<Output = Result<Value, SessionSourceError>> + Send {
        async { Err(SessionSourceError::Unavailable) }
    }
    fn inspect(
        &self,
        request: InspectArguments,
    ) -> impl Future<Output = Result<InspectResult, SessionSourceError>> + Send;
    fn observe(
        &self,
        request: ObserveArguments,
        cancellation: CancellationToken,
    ) -> impl Future<Output = Result<ObservationStream, SessionSourceError>> + Send;
    /// Transfer the pinned source page to the local assembler when the caller
    /// requests a reconnect baseline. Sources without a page still emit their cut.
    fn observe_with_page(
        &self,
        request: ObserveArguments,
        cancellation: CancellationToken,
        _baseline: Option<&mut Option<SourcePage>>,
    ) -> impl Future<Output = Result<ObservationStream, SessionSourceError>> + Send {
        self.observe(request, cancellation)
    }

    /// Read one page of saved items. A cancelled read ends with `Cancelled` and never
    /// returns a page.
    fn read_page(
        &self,
        _request: SourcePageRequest,
        _cancellation: CancellationToken,
    ) -> impl Future<Output = Result<SourcePageOutcome, SourceReadError>> + Send {
        async { Err(SessionSourceError::Unavailable.into()) }
    }
    /// Search the sessions of one endpoint. A cancelled search ends with `Cancelled`.
    fn search(
        &self,
        _request: SourceSearchRequest,
        _cancellation: CancellationToken,
    ) -> impl Future<Output = Result<SourceSearchResult, SourceReadError>> + Send {
        async { Err(SessionSourceError::Unavailable.into()) }
    }
    /// Only the session source that accepts the command can advertise structured bodies.
    fn supports_structured_staging(&self) -> bool {
        false
    }

    /// One driving call (M4): answers within the call bound with where the command stands. A
    /// source that cannot drive sessions is unavailable for every driving call.
    fn drive(
        &self,
        _call: DrivingCall,
    ) -> impl Future<Output = Result<SessionCommandResult, SessionSourceError>> + Send {
        async { Err(SessionSourceError::Unavailable) }
    }
    /// The screen now shows `target`; `switch_number` is the screen's switch count, 1 or more
    /// (R10). A source that ranks what it sends follows only a newer switch and answers a late
    /// or repeated one as not accepted. A source with nothing to rank, such as one on this Mac,
    /// serves every session as it is asked, so it takes each switch as it comes.
    fn switch_focus(
        &self,
        _target: SessionRef,
        switch_number: u64,
    ) -> impl Future<Output = Result<SessionFocusResult, SessionSourceError>> + Send {
        async move {
            Ok(SessionFocusResult {
                accepted: true,
                current_switch_number: switch_number,
            })
        }
    }
}

impl<S: SessionSource> SessionSource for std::sync::Arc<S> {
    async fn local_activity(
        &self,
        target: SessionRef,
        cancel: CancellationToken,
    ) -> agentstudio_gateway_contract::session_activity::Activity {
        self.as_ref().local_activity(target, cancel).await
    }
    fn reachable(
        &self,
        endpoint: &agentstudio_gateway_contract::session_contract::EndpointRef,
    ) -> bool {
        self.as_ref().reachable(endpoint)
    }
    fn client_tools_available(&self) -> bool {
        self.as_ref().client_tools_available()
    }
    async fn client_tool(
        &self,
        tool: agentstudio_gateway_contract::session_commands_ext_wire::ClientTool,
        cancel: CancellationToken,
    ) -> Result<serde_json::Value, SessionSourceError> {
        self.as_ref().client_tool(tool, cancel).await
    }
    async fn inspect(
        &self,
        request: InspectArguments,
    ) -> Result<InspectResult, SessionSourceError> {
        self.as_ref().inspect(request).await
    }
    async fn observe(
        &self,
        request: ObserveArguments,
        cancellation: CancellationToken,
    ) -> Result<ObservationStream, SessionSourceError> {
        self.as_ref().observe(request, cancellation).await
    }
    async fn observe_with_page(
        &self,
        request: ObserveArguments,
        cancellation: CancellationToken,
        baseline: Option<&mut Option<crate::session::session_source::SourcePage>>,
    ) -> Result<ObservationStream, SessionSourceError> {
        self.as_ref()
            .observe_with_page(request, cancellation, baseline)
            .await
    }
    async fn read_page(
        &self,
        request: SourcePageRequest,
        cancellation: CancellationToken,
    ) -> Result<SourcePageOutcome, SourceReadError> {
        self.as_ref().read_page(request, cancellation).await
    }
    async fn search(
        &self,
        request: SourceSearchRequest,
        cancellation: CancellationToken,
    ) -> Result<SourceSearchResult, SourceReadError> {
        self.as_ref().search(request, cancellation).await
    }
    fn supports_structured_staging(&self) -> bool {
        self.as_ref().supports_structured_staging()
    }
    async fn drive(
        &self,
        request: DrivingCall,
    ) -> Result<SessionCommandResult, SessionSourceError> {
        self.as_ref().drive(request).await
    }
    async fn switch_focus(
        &self,
        request: SessionRef,
        switch_number: u64,
    ) -> Result<SessionFocusResult, SessionSourceError> {
        self.as_ref().switch_focus(request, switch_number).await
    }
}
