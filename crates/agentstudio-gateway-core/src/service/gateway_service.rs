use super::{
    DispatchContext, GatewayCallOutcome,
    approval_dispatch::answer_approval_tool,
    driving_dispatch::{SUBMIT_TOOL, driving_call},
    observation_stream::{ObservationLimits, encode_observation},
    observation_tap::tap_observation,
    session_control_dispatch::{answer_page, answer_search, answer_session_control},
    tool_json_encoding::{encode_source_error, encode_tool_response, encode_within, refusal},
    workspace_dispatch::answer_workspace_tool,
};
use crate::approvals::session_approval_source::SessionApprovalSource;
use crate::ports::diagnostic_sink::{DiagnosticSink, NoopDiagnosticSink};
use crate::remote::central_session_list::CentralSessionListSource;
use crate::session::{
    gateway_scope::GatewayScope,
    page_service::{PageService, ReadLimits},
    session_source::{SessionSource, SessionSourceError},
    session_workspace_ext::SessionWorkspaceExtSource,
};
use agentstudio_gateway_contract::{
    local_gateway_wire::{
        COMMAND_REQUEST_BYTES, COMMAND_RESPONSE_BYTES, EnvelopeCode, REQUEST_BYTES, RESPONSE_BYTES,
        RequestId,
    },
    session_contract::ObserveArguments,
    session_read_wire::GatewayStatsArguments,
};
use agentstudio_link_core::LinkClock;
use std::sync::Arc;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

pub struct ObservationOptions {
    pub waiting_details: bool,
    pub turn_events: bool,
}

pub struct GatewayToolCall {
    pub id: RequestId,
    pub tool_name: String,
    pub raw_arguments: Box<serde_json::value::RawValue>,
    pub accepts_event_stream: bool,
    /// Original envelope length supplied by the adapter, always at least the argument bytes.
    pub raw_request_bytes: usize,
}
pub const MAX_CONCURRENT_OBSERVATIONS: usize = 16;
pub struct GatewayService<Source> {
    pub(super) local_activity: bool,
    start_catalog: super::start_catalog::StartCatalog,
    clock: Arc<dyn LinkClock>,
    diagnostics: Arc<dyn DiagnosticSink>,
    observations: Arc<Semaphore>,
    source: Arc<Source>,
    pages: Arc<PageService<Source>>,
    scope: GatewayScope,
    /// Where `session_list` reads Central's list; without it the route is
    /// outside this gateway's scope.
    session_list: Option<Arc<dyn CentralSessionListSource>>,
    workspace_ext: Option<Arc<dyn SessionWorkspaceExtSource>>,
    approvals: Option<Arc<dyn SessionApprovalSource>>,
}

impl<Source: SessionSource + 'static> GatewayService<Source> {
    pub fn new(
        source: Source,
        scope: GatewayScope,
        read_limits: ReadLimits,
        clock: Arc<dyn LinkClock>,
    ) -> Self {
        let source = Arc::new(source);
        Self {
            local_activity: false,
            start_catalog: Default::default(),
            clock,
            diagnostics: Arc::new(NoopDiagnosticSink),
            observations: Arc::new(Semaphore::new(MAX_CONCURRENT_OBSERVATIONS)),
            pages: Arc::new(PageService::new(source.clone(), read_limits)),
            source,
            scope,
            session_list: None,
            workspace_ext: None,
            approvals: None,
        }
    }
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn LinkClock>) -> Self {
        self.clock = clock;
        self
    }
    #[must_use]
    pub fn with_local_activity(mut self) -> Self {
        self.local_activity = true;
        self
    }
    pub fn clock(&self) -> &Arc<dyn LinkClock> {
        &self.clock
    }
    #[must_use]
    pub fn with_diagnostics(mut self, sink: Arc<dyn DiagnosticSink>) -> Self {
        self.diagnostics = sink;
        self
    }
    /// Lists and answers approvals through `approvals`, never over the link (R51).
    #[must_use]
    pub fn with_approval_source(mut self, approvals: impl SessionApprovalSource + 'static) -> Self {
        self.approvals = Some(Arc::new(approvals));
        self
    }

    #[must_use]
    pub fn with_workspace_ext_source(
        mut self,
        source: impl SessionWorkspaceExtSource + 'static,
    ) -> Self {
        self.workspace_ext = Some(Arc::new(source));
        self
    }

    /// Answers `session_list` from Central's list, never over the link (R38).
    #[must_use]
    pub fn with_central_session_list(
        mut self,
        list: impl CentralSessionListSource + 'static,
    ) -> Self {
        self.session_list = Some(Arc::new(list));
        self
    }

    pub async fn dispatch_tool_call(
        &self,
        call: GatewayToolCall,
        cancellation: CancellationToken,
    ) -> GatewayCallOutcome {
        self.dispatch_with_extensions(call, cancellation, true, false)
            .await
    }
    pub async fn dispatch_with_extensions(
        &self,
        call: GatewayToolCall,
        cancellation: CancellationToken,
        directory: bool,
        waiting_details: bool,
    ) -> GatewayCallOutcome {
        self.dispatch_with_observation_options(
            call,
            cancellation,
            directory,
            ObservationOptions {
                waiting_details,
                turn_events: false,
            },
        )
        .await
    }

    pub async fn dispatch_with_observation_options(
        &self,
        call: GatewayToolCall,
        cancellation: CancellationToken,
        directory: bool,
        options: ObservationOptions,
    ) -> GatewayCallOutcome {
        let cancel_on_drop = cancellation.clone().drop_guard();
        let GatewayToolCall {
            id,
            tool_name,
            raw_arguments,
            accepts_event_stream,
            raw_request_bytes,
        } = call;
        let bytes = raw_request_bytes.max(raw_arguments.get().len());
        if bytes > COMMAND_REQUEST_BYTES
            || bytes > REQUEST_BYTES
                && tool_name != SUBMIT_TOOL
                && (tool_name
                    != agentstudio_gateway_contract::session_commands_ext_wire::ATTACHMENT_APPEND
                    || bytes > REQUEST_BYTES + 4096)
        {
            return refusal(EnvelopeCode::FrameTooLarge);
        }
        let context = DispatchContext {
            directory,
            id: id.clone(),
            diagnostics: self.diagnostics.as_ref(),
        };
        let scope = &self.scope;
        let pages = self.pages.as_ref();
        let source = self.source.as_ref();
        let session_list = self.session_list.as_deref();
        let approvals = self.approvals.as_deref();
        let workspace_ext = self.workspace_ext.as_deref();
        match tool_name.as_str() {
            "session_activity" => {
                context.record("session_activity", String::new());
                super::activity_dispatch::answer_activity(
                    source,
                    scope,
                    self.local_activity,
                    self.clock.as_ref(),
                    id,
                    raw_arguments.get(),
                    cancellation,
                )
                .await
            }
            "events_observe" => {
                use agentstudio_gateway_contract::{
                    session_read_wire::RecoveryObservation,
                    session_read_wire::{ORDINARY_PAGE_MESSAGE_LIMIT, PageSelector},
                };
                let (arguments, recovery) = if let Ok(args) =
                    serde_json::from_str::<ObserveArguments>(raw_arguments.get())
                {
                    (args, None)
                } else if let Ok(RecoveryObservation { observe, page }) =
                    serde_json::from_str(raw_arguments.get())
                {
                    if page.target != observe.target
                        || page.selector != PageSelector::Newest
                        || !(1..=ORDINARY_PAGE_MESSAGE_LIMIT).contains(&page.message_limit)
                        || page.max_bytes == 0
                    {
                        return refusal(EnvelopeCode::InvalidFrame);
                    }
                    (observe, Some(page))
                } else {
                    return refusal(EnvelopeCode::InvalidFrame);
                };
                if !arguments.target.is_valid() || !scope.allows(&arguments.target) {
                    return refusal(EnvelopeCode::ScopeDenied);
                }
                if arguments.timeout_seconds == 0
                    || !(1..=4096).contains(&arguments.max_events)
                    || !(1..=RESPONSE_BYTES).contains(&arguments.max_bytes)
                    || arguments.after_sequence.is_some()
                    || arguments.epoch.is_some()
                    || !accepts_event_stream
                {
                    return refusal(EnvelopeCode::InvalidFrame);
                }
                let Ok(permit) = self.observations.clone().try_acquire_owned() else {
                    return encode_source_error(id, SessionSourceError::Unavailable);
                };
                let limits = ObservationLimits {
                    waiting_details: options.waiting_details,
                    turn_events: options.turn_events,
                    max_events: arguments.max_events,
                    max_bytes: arguments.max_bytes,
                };
                let target = arguments.target.clone();
                context.record(&tool_name, String::new());
                let mut baseline = None;
                match source
                    .observe_with_page(
                        arguments,
                        cancellation.clone(),
                        recovery.as_ref().map(|_| &mut baseline),
                    )
                    .await
                {
                    Ok(observation) => {
                        use futures_util::StreamExt as _;
                        let tapped =
                            tap_observation(observation, pages.cache().clone(), target.clone());
                        let prefix = if let Some(page) = recovery {
                            let result = match pages
                                .read_with_baseline(page, cancellation.clone(), baseline)
                                .await
                            {
                                Ok(page) => page,
                                Err(error) => return encode_source_error(id, error),
                            };
                            let Some(prefix) = super::observation_stream::recovery_frames(&result)
                            else {
                                return refusal(EnvelopeCode::FrameTooLarge);
                            };
                            prefix
                        } else {
                            Vec::new()
                        };
                        cancel_on_drop.disarm();
                        // Keep the permit until the SSE body ends or the caller disconnects.
                        let held = futures_util::stream::unfold(
                            (tapped, permit),
                            |(mut stream, permit)| async move {
                                use futures_util::StreamExt as _;
                                stream.next().await.map(|frame| (frame, (stream, permit)))
                            },
                        );
                        let encoded = encode_observation(
                            Box::pin(held),
                            cancellation,
                            id,
                            target,
                            limits,
                            self.clock.clone(),
                            self.diagnostics.clone(),
                        );
                        GatewayCallOutcome::Observation(Box::pin(
                            futures_util::stream::iter(prefix).chain(encoded),
                        ))
                    }
                    Err(error) => encode_source_error(id, error),
                }
            }
            "session_read_page" => {
                answer_page(raw_arguments.get(), scope, pages, context, cancellation).await
            }
            tool @ ("session_focus" | "session_list" | "provider_session_inspect") => {
                answer_session_control(
                    tool,
                    raw_arguments.get(),
                    scope,
                    source,
                    session_list,
                    context,
                    cancellation,
                )
                .await
            }
            "session_search" => {
                answer_search(raw_arguments.get(), scope, pages, context, cancellation).await
            }
            tool @ ("session_capabilities"
            | "session_account_options"
            | "session_account_switch"
            | "session_start_options"
            | "session_side_question"
            | "session_side_question_cancel"
            | "session_side_question_status"
            | "session_side_fork"
            | "session_side_keep"
            | "session_side_dispose"
            | "session_settings_change"
            | "session_files_find"
            | "session_attachment_begin"
            | "session_attachment_append"
            | "session_attachment_cancel"
            | "session_attachment_finalize") => {
                context.record(tool, String::new());
                super::client_dispatch::dispatch(
                    source,
                    super::client_dispatch::ClientAccess {
                        scope,
                        extension: workspace_ext,
                        catalog: &self.start_catalog,
                    },
                    id,
                    tool,
                    raw_arguments.get(),
                    cancellation,
                )
                .await
            }
            tool @ "session_create" => {
                answer_workspace_tool(
                    tool,
                    raw_arguments.get(),
                    scope,
                    workspace_ext,
                    context,
                    cancellation,
                )
                .await
            }
            tool @ ("session_approvals_list" | "approval_decide") => {
                let arguments = raw_arguments.get();
                answer_approval_tool(tool, arguments, scope, approvals, context, cancellation).await
            }
            "gateway_stats" => {
                if serde_json::from_str::<GatewayStatsArguments>(raw_arguments.get()).is_err() {
                    return refusal(EnvelopeCode::InvalidFrame);
                }
                encode_tool_response(id, pages.counters(), false)
            }
            name => match driving_call(name, &raw_arguments, scope) {
                Some(Ok(call)) => {
                    context.record(&tool_name, String::new());
                    match source.drive(call).await {
                        Ok(result) => encode_within(id, result, false, COMMAND_RESPONSE_BYTES),
                        Err(error) => encode_source_error(id, error),
                    }
                }
                Some(Err(code)) => refusal(code),
                None => refusal(EnvelopeCode::ScopeDenied),
            },
        }
    }
}
