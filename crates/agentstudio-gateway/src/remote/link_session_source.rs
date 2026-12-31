//! Bind the portable session source to Tokio and the desktop QUIC queue.
use super::link_session_addresses::LinkSessionAddresses;
use crate::session::session_source::{
    DrivingCall, ObservationStream, SessionSource, SessionSourceError, SourcePageOutcome,
    SourcePageRequest, SourceReadError, SourceSearchRequest, SourceSearchResult,
};
use agentstudio_gateway_contract::{
    session_command_wire::SessionCommandResult,
    session_contract::{InspectArguments, InspectResult, ObserveArguments, SessionRef},
    session_focus_wire::SessionFocusResult,
};
use agentstudio_gateway_core::remote::link_session_source::LinkSessionSource as PortableSource;
pub use agentstudio_gateway_core::remote::link_session_source::{FollowQueueLimits, LinkCommands};
use agentstudio_link_core::{GatewayOutput, LinkClock};
use agentstudio_link_quiche::{GatewayHandle, GatewayOutputs};
use agentstudio_link_wire::ConnectionNumber;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
type DesktopSource = PortableSource<crate::desktop_clock::TokioTaskSpawner>;
pub(crate) struct ObservationLink {
    pub source: LinkSessionSource,
    pub lifetime: Box<dyn Send>,
}
type OpenLink = dyn Fn() -> futures_util::future::BoxFuture<'static, Result<ObservationLink, SessionSourceError>>
    + Send
    + Sync;
pub struct LinkSessionSource(
    DesktopSource,
    Arc<tokio::sync::Semaphore>,
    Option<Arc<OpenLink>>,
);
impl LinkSessionSource {
    pub fn new(
        commands: LinkCommands,
        outputs: impl futures_util::Stream<Item = GatewayOutput> + Send + 'static,
        addresses: Arc<dyn LinkSessionAddresses>,
    ) -> Self {
        Self(
            PortableSource::with_spawner(
                commands,
                outputs,
                addresses,
                crate::desktop_clock::TokioTaskSpawner,
            ),
            Arc::new(tokio::sync::Semaphore::new(1)),
            None,
        )
    }
    pub(crate) fn with_observation_links(mut self, open: Arc<OpenLink>) -> Self {
        self.2 = Some(open);
        self
    }
    pub fn over_gateway(
        handle: GatewayHandle,
        outputs: GatewayOutputs,
        addresses: Arc<dyn LinkSessionAddresses>,
    ) -> Self {
        let outputs = futures_util::stream::unfold(outputs, |mut outputs| async move {
            outputs.recv().await.map(|output| (output, outputs))
        });
        Self::new(
            Arc::new(move |command| handle.send(command)),
            outputs,
            addresses,
        )
    }
    #[must_use]
    pub fn with_wire_version(self, version: agentstudio_link_wire::WireVersion) -> Self {
        Self(self.0.with_wire_version(version), self.1, self.2)
    }
    #[must_use]
    pub fn with_follow_queue_limits(self, limits: FollowQueueLimits) -> Self {
        Self(self.0.with_follow_queue_limits(limits), self.1, self.2)
    }
    #[must_use]
    pub fn with_command_driving(
        self,
        clock: Arc<dyn LinkClock>,
        connection: Option<ConnectionNumber>,
    ) -> Self {
        Self(
            self.0.with_command_driving(clock, connection),
            self.1,
            self.2,
        )
    }
}
impl SessionSource for LinkSessionSource {
    async fn local_activity(
        &self,
        target: SessionRef,
        cancel: CancellationToken,
    ) -> agentstudio_gateway_contract::session_activity::Activity {
        self.0.local_activity(target, cancel).await
    }
    fn reachable(
        &self,
        endpoint: &agentstudio_gateway_contract::session_contract::EndpointRef,
    ) -> bool {
        self.0.reachable(endpoint)
    }
    fn client_tools_available(&self) -> bool {
        true
    }
    async fn client_tool(
        &self,
        tool: agentstudio_gateway_contract::session_commands_ext_wire::ClientTool,
        cancel: CancellationToken,
    ) -> Result<serde_json::Value, SessionSourceError> {
        self.0.client_tool(tool, cancel).await
    }
    async fn inspect(
        &self,
        request: InspectArguments,
    ) -> Result<InspectResult, SessionSourceError> {
        self.0.inspect(request).await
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
        use futures_util::StreamExt;
        // A standalone source represents a single screen. Its next watch
        // explicitly replaces its previous watch (R6).
        let Some(open) = &self.2 else {
            return self
                .0
                .observe_with_page(request, cancellation, baseline)
                .await;
        };
        if let Ok(permit) = self.1.clone().try_acquire_owned() {
            let stream = self
                .0
                .observe_with_page(request, cancellation, baseline)
                .await?;
            return Ok(Box::pin(stream.map(move |event| {
                let _keep = &permit;
                event
            })));
        }
        let link = tokio::select! {
            biased;
            ()=cancellation.cancelled()=>return Err(SessionSourceError::Unavailable),
            result=open()=>result?,
        };
        let stream = link
            .source
            .0
            .observe_with_page(request, cancellation, baseline)
            .await?;
        Ok(Box::pin(stream.map(move |event| {
            let _keep = (&link.source, &link.lifetime);
            event
        })))
    }
    async fn read_page(
        &self,
        request: SourcePageRequest,
        cancellation: CancellationToken,
    ) -> Result<SourcePageOutcome, SourceReadError> {
        self.0.read_page(request, cancellation).await
    }
    async fn search(
        &self,
        request: SourceSearchRequest,
        cancellation: CancellationToken,
    ) -> Result<SourceSearchResult, SourceReadError> {
        self.0.search(request, cancellation).await
    }
    fn supports_structured_staging(&self) -> bool {
        self.0.supports_structured_staging()
    }
    async fn drive(
        &self,
        request: DrivingCall,
    ) -> Result<SessionCommandResult, SessionSourceError> {
        self.0.drive(request).await
    }
    async fn switch_focus(
        &self,
        request: SessionRef,
        switch_number: u64,
    ) -> Result<SessionFocusResult, SessionSourceError> {
        self.0.switch_focus(request, switch_number).await
    }
}
