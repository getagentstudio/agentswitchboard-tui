use agentstudio_gateway_contract::local_approval_wire::{
    ApprovalDecideArguments, ApprovalDecideReply, SessionApprovalsArguments, SessionApprovalsReply,
};
use agentstudio_gateway_contract::session_activity::{
    Activity, ActivityQuery, ActivityReply, ActivityRow,
};
use agentstudio_gateway_contract::session_command_wire::{
    SessionBodyRangeArguments, SessionCommandArguments, SessionCommandOutcome,
    SessionCommandResult, SessionCommandStatusArguments,
};
use agentstudio_gateway_contract::session_commands_ext_wire::{
    SessionCapabilities, SessionCapabilitiesArguments, SessionCreateArguments, SessionCreateReply,
};
use agentstudio_gateway_contract::session_contract::SessionRef;
use agentstudio_gateway_contract::session_focus_wire::{SessionFocusArguments, SessionFocusResult};
use agentstudio_gateway_contract::session_list_wire::{
    ListedSession, SessionListArguments, SessionListReply,
};
use agentstudio_gateway_contract::session_read_wire::{
    ReadPageArguments, ReadPageReply, SearchArguments, SearchReply,
};

use agentstudio_gateway_contract::observation_records::{
    Cursor, OrderedRecord, SessionObservation, TranscriptEvent,
};
use agstui_driving_core::{BackendError, GatewayBackendPort, ObservationStream};
use futures_util::{StreamExt, future::BoxFuture, stream};
use serde_json::json;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
#[derive(Default)]
pub struct Backend {
    pub account_options: Mutex<Option<serde_json::Value>>,
    pub status_calls: Mutex<Vec<String>>,
    pub samples: Mutex<Vec<Vec<SessionRef>>>,
    pub activity_answers: Mutex<std::collections::VecDeque<Option<Vec<Activity>>>>,
    pub block_activity: AtomicBool,
    pub release_activity: tokio::sync::Notify,
    /// Answers page reads for `ses_demo` from one numbered history.
    pub scripted_pages: Option<crate::scripted_pages::ScriptedPages>,
    pub newest_order: AtomicUsize,
    pub expire_pin: AtomicBool,
    pub page_unavailable: AtomicBool,
    pub oversized_newest: AtomicBool,
    pub large_assistant: bool,
    pub capability_ending: Option<&'static str>,
    pub page_calls: AtomicUsize,
    pub hold_page: AtomicBool,
    pub router_run: Mutex<Option<String>>,
    pub fail_dial: AtomicBool,
    pub hold_dial: AtomicBool,
    pub first_approval_release: Option<tokio::sync::Notify>,
    pub approval_calls: AtomicUsize,
    pub hold_next_list: Mutex<Option<std::sync::Arc<tokio::sync::Notify>>>,
    pub approval_replies: Mutex<std::collections::VecDeque<Option<SessionApprovalsReply>>>,
    pub hold_options: Mutex<Option<std::sync::Arc<tokio::sync::Notify>>>,
    pub settings_gate: Option<tokio::sync::Notify>,
    pub settings_reply: Mutex<Option<serde_json::Value>>,
    pub start_options: Option<serde_json::Value>,
    pub endpoint_id: Option<&'static str>,
    pub directory_reads: AtomicUsize,
    pub catalog_reads: AtomicUsize,
    pub stall_catalog: AtomicBool,
    pub catalog_override: Mutex<Option<SessionCapabilities>>,
    pub catalog: Option<SessionCapabilities>,
    #[cfg(unix)]
    pub upload_socket: Mutex<Option<std::os::unix::net::UnixStream>>,
    pub upload_replies: Mutex<std::collections::VecDeque<Option<serde_json::Value>>>,
    pub tools: Mutex<Vec<agentstudio_gateway_contract::session_commands_ext_wire::ClientTool>>,
    pub starts: Mutex<Vec<SessionCreateArguments>>,
    pub directory: Option<SessionListReply>,
    pub extra_sessions: usize,
    pub create_child: bool,
    /// Listed after the demo sessions, such as the same ID on another Mac.
    pub listed_elsewhere: Vec<ListedSession>,
    pub focus_calls: AtomicUsize,
    pub focus_numbers: Mutex<Vec<u64>>,
    pub gateway_switch: std::sync::atomic::AtomicU64,
    pub reject_focus: AtomicBool,
    pub fail_focus: AtomicBool,
    pub release_command: Option<tokio::sync::Notify>,
    pub release_focus: Option<tokio::sync::Notify>,
    pub stall_focus: AtomicBool,
    pub observation: Mutex<Option<ObservationStream>>,
    pub fail: AtomicBool,
    pub stall: AtomicBool,
    pub expected_action: Option<&'static str>,
    pub next_prompt_action: Mutex<Option<&'static str>>,
    /// Confirm each rename with the title it asked for.
    pub echo_rename: bool,
    pub status_reply: Mutex<Option<SessionCommandResult>>,
    pub command_reply: Option<(SessionCommandOutcome, Option<serde_json::Value>)>,
    pub command_outcomes: Mutex<std::collections::VecDeque<SessionCommandOutcome>>,
    pub decision_reply: Option<ApprovalDecideReply>,
    pub answers: Mutex<Vec<ApprovalDecideArguments>>,
    pub commands: Mutex<Vec<SessionCommandArguments>>,
}
fn offline() -> BackendError {
    BackendError::Transport {
        message: "offline".into(),
    }
}
impl Backend {
    fn record_command(
        &self,
        args: SessionCommandArguments,
        kind: &str,
    ) -> Result<SessionCommandResult, BackendError> {
        if args
            .request
            .get("action")
            .and_then(|a| a.get("kind"))
            .and_then(serde_json::Value::as_str)
            != Some(kind)
        {
            return Err(offline());
        }
        let id = args
            .request
            .get("requestId")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(offline)?
            .to_owned();
        let echoed = self
            .echo_rename
            .then(|| args.request["action"]["title"].clone());
        self.commands.lock().map_err(|_| offline())?.push(args);
        if self.fail.load(Ordering::SeqCst) {
            return Err(offline());
        }
        let (outcome, mut router_reply) = self
            .command_outcomes
            .lock()
            .map_err(|_| offline())?
            .pop_front()
            .map(|outcome| (outcome, None))
            .or_else(|| self.command_reply.clone())
            .unwrap_or((SessionCommandOutcome::OnRecord { receipt: 1 }, None));
        if let Some(title) = echoed {
            router_reply =
                Some(json!({"kind":"answered","ending":{"kind":"renamed","title":title}}));
        }
        Ok(SessionCommandResult {
            command_id: id,
            outcome,
            returned_text: None,
            router_reply,
        })
    }
}
impl GatewayBackendPort for Backend {
    fn list_sessions(
        &self,
        _args: SessionListArguments,
    ) -> BoxFuture<'_, Result<SessionListReply, BackendError>> {
        Box::pin(async move {
            self.directory_reads.fetch_add(1, Ordering::SeqCst);
            if let Some(directory) = &self.directory {
                return Ok(directory.clone());
            }
            let session = json!({
                "sessionId":"ses_demo", "machineId":"m", "title":"Demo",
                "endpoint":{"serviceId":"00000000-0000-0000-0000-000000000001","endpointId":self.endpoint_id.unwrap_or("codex-local")}
            });
            let mut demo: ListedSession = serde_json::from_value(session).unwrap();
            if self.catalog.is_some() {
                demo.workspace_id = Some("01938a3e-7c2d-7a11-8b22-334455667741".into());
            }
            let mut sessions = vec![demo.clone()];
            let count = if self.create_child && !self.starts.lock().unwrap().is_empty() {
                1
            } else {
                self.extra_sessions
            };
            sessions.extend((1..=count).map(|index| ListedSession {
                session_id: format!("ses_{index}"),
                ..demo.clone()
            }));
            sessions.extend(self.listed_elsewhere.iter().cloned());
            Ok(SessionListReply {
                machines: None,
                workspaces: None,
                partial: true,
                workspace_filter_applied: None,
                sessions,
            })
        })
    }
    fn read_page(
        &self,
        args: ReadPageArguments,
    ) -> BoxFuture<'_, Result<ReadPageReply, BackendError>> {
        Box::pin(async move {
            self.page_calls.fetch_add(1, Ordering::SeqCst);
            if self.hold_page.load(Ordering::SeqCst) {
                return std::future::pending().await;
            }
            if let Some(pages) = &self.scripted_pages
                && args.target.session_id == "ses_demo"
            {
                return Ok(pages.read(args).await);
            }
            if self.oversized_newest.load(Ordering::SeqCst) {
                return Ok(ReadPageReply::MessageTooLarge {
                    target: args.target,
                    needed_bytes: 1_500_000,
                    limit_bytes: args.max_bytes,
                });
            }
            if self.page_unavailable.load(Ordering::SeqCst) {
                return Err(BackendError::Transport {
                    message: "notFound".into(),
                });
            }
            let mut page = json!({
                "messages":[],"older":{"kind":"exhausted"},"newer":{"kind":"exhausted"},
                "pinId":"test","asOf":{"kind":"savedHistory","historyId":"h","event":"0"}
            });
            if let Some(run) = self.router_run.lock().unwrap().as_ref() {
                page["asOf"] = json!({"kind":"inMemoryRun","routerRunId":run,"event":"0"});
            }
            if self.large_assistant {
                let items=(1..=30).map(|order|json!({
                    "id":format!("a{order}"),"order":order.to_string(),"firstSeenAtMs":10,
                    "body":{"kind":"assistant","group":{"id":"answer","order":"1"},
                    "body":{"kind":"message","text":{"text":"x".repeat(30*1024),"cut":false}}}
                })).collect::<Vec<_>>();
                let bytes = serde_json::to_vec(&items).unwrap().len();
                if bytes > usize::try_from(args.max_bytes).unwrap() {
                    return Ok(ReadPageReply::MessageTooLarge {
                        target: args.target,
                        needed_bytes: bytes.try_into().unwrap(),
                        limit_bytes: args.max_bytes,
                    });
                }
                page["messages"] = json!([{"items":items}]);
            }
            let newest = self.newest_order.load(Ordering::SeqCst);
            if newest > 0 {
                use agentstudio_gateway_contract::session_read_wire::{
                    PageSelector, StartAgainReason,
                };
                let end = match args.selector {
                    PageSelector::OlderThan { before, .. } => {
                        if self.expire_pin.load(Ordering::SeqCst) {
                            return Ok(ReadPageReply::StartAgain {
                                target: args.target,
                                reason: StartAgainReason::PinExpired,
                            });
                        }
                        usize::try_from(before.0).unwrap() - 1
                    }
                    PageSelector::Around { .. } => {
                        page["newer"] = json!({"kind":"more","from":newest.to_string()});
                        newest
                    }
                    PageSelector::Newest | PageSelector::NewestThroughHit { .. } => newest,
                };
                let start = end.saturating_sub(1).max(1);
                page["messages"] = (start..=end)
                    .map(|order| {
                        json!({"items":[{
                            "id":format!("m{order}"), "order":order.to_string(), "firstSeenAtMs":10,
                            "body":{"kind":"user","body":{"kind":"message","sender":"reader",
                                "text":{"text":"row","cut":false}}}
                        }]})
                    })
                    .collect();
                if start > 1 {
                    page["older"] = json!({"kind":"more","from":start.to_string()});
                }
            }
            Ok(ReadPageReply::Ok {
                target: args.target,
                page: serde_json::from_value(page).unwrap(),
            })
        })
    }
    fn search(&self, _args: SearchArguments) -> BoxFuture<'_, Result<SearchReply, BackendError>> {
        Box::pin(async move { Err(offline()) })
    }
    fn focus_session(
        &self,
        args: SessionFocusArguments,
    ) -> BoxFuture<'_, Result<SessionFocusResult, BackendError>> {
        self.focus_calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            self.focus_numbers.lock().unwrap().push(args.switch_number);
            if self.fail_focus.load(Ordering::SeqCst) {
                return Err(offline());
            }
            if let Some(signal) = &self.release_focus {
                signal.notified().await;
            }
            if self.stall_focus.load(Ordering::SeqCst) {
                return std::future::pending().await;
            }
            let prior = self
                .gateway_switch
                .fetch_max(args.switch_number, Ordering::SeqCst);
            Ok(SessionFocusResult {
                accepted: args.switch_number > prior && !self.reject_focus.load(Ordering::SeqCst),
                current_switch_number: prior.max(args.switch_number),
            })
        })
    }
    fn submit_command(
        &self,
        args: SessionCommandArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        Box::pin(async move {
            let expected = self
                .next_prompt_action
                .lock()
                .unwrap()
                .take()
                .or(self.expected_action)
                .unwrap_or("autoPrompt");
            let reply = self.record_command(args, expected);
            if let Some(gate) = &self.release_command {
                gate.notified().await;
            }
            reply
        })
    }
    fn interrupt_command(
        &self,
        args: SessionCommandArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        Box::pin(async move {
            assert_eq!(args.request["action"]["targetTurnId"], "turn-a");
            self.record_command(args, "interruptTurn")
        })
    }
    fn command_status(
        &self,
        args: SessionCommandStatusArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        Box::pin(async move {
            self.status_calls
                .lock()
                .unwrap()
                .push(args.command_id.clone());
            let reply = self
                .status_reply
                .lock()
                .unwrap()
                .take()
                .ok_or_else(offline)?;
            assert_eq!(reply.command_id, args.command_id);
            Ok(reply)
        })
    }
    fn read_body_range(
        &self,
        _args: SessionBodyRangeArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        Box::pin(async move { Err(offline()) })
    }
    fn session_activity(
        &self,
        query: ActivityQuery,
    ) -> BoxFuture<'_, Result<Option<ActivityReply>, BackendError>> {
        Box::pin(async move {
            self.samples.lock().unwrap().push(query.targets.clone());
            if self.block_activity.load(Ordering::SeqCst) {
                self.release_activity.notified().await;
            }
            let Some(answer) = self.activity_answers.lock().unwrap().pop_front() else {
                return Err(offline());
            };
            Ok(answer.map(|answers| ActivityReply {
                rows: query
                    .targets
                    .into_iter()
                    .zip(answers)
                    .map(|(target, activity)| ActivityRow { target, activity })
                    .collect(),
            }))
        })
    }
    fn list_approvals(
        &self,
        _args: SessionApprovalsArguments,
    ) -> BoxFuture<'_, Result<SessionApprovalsReply, BackendError>> {
        Box::pin(async move {
            if self.approval_calls.fetch_add(1, Ordering::SeqCst) == 0
                && let Some(release) = &self.first_approval_release
            {
                release.notified().await;
            }
            let held = self.hold_next_list.lock().unwrap().take();
            if let Some(hold) = held {
                hold.notified().await;
            }
            if let Some(reply) = self.approval_replies.lock().unwrap().pop_front() {
                return reply.ok_or_else(offline);
            }
            let items = json!([
                {
                    "kind":"providerApproval","requestId":"per_demo","title":"Read",
                    "options":[{"id":4,"label":"Once","effect":"allow","lasts":"thisRequest","allowAlways":false}]
                },
                {
                    "kind":"providerQuestion","requestId":"frm_demo","prompt":"Name?",
                    "fields":[{"kind":"text","fieldId":2,"label":"Name","required":true}]
                }
            ]);
            Ok(SessionApprovalsReply::Ready {
                items: serde_json::from_value(items).unwrap(),
            })
        })
    }
    fn decide_approval(
        &self,
        args: ApprovalDecideArguments,
    ) -> BoxFuture<'_, Result<ApprovalDecideReply, BackendError>> {
        Box::pin(async move {
            self.answers.lock().unwrap().push(args);
            if self.stall.load(Ordering::SeqCst) {
                return std::future::pending().await;
            }
            if self.fail.load(Ordering::SeqCst) {
                Err(offline())
            } else {
                Ok(self
                    .decision_reply
                    .clone()
                    .unwrap_or(ApprovalDecideReply::SavedDecision {}))
            }
        })
    }
    fn create_session(
        &self,
        args: SessionCreateArguments,
    ) -> BoxFuture<'_, Result<SessionCreateReply, BackendError>> {
        self.starts.lock().unwrap().push(args.clone());
        if self.create_child {
            return Box::pin(async move {
                Ok(SessionCreateReply::Created {
                    target: SessionRef {
                        session_id: "ses_1".into(),
                        endpoint: args.endpoint.clone(),
                    },
                    provider_endpoint: args.endpoint,
                    central_session_id: args.operation_id,
                })
            });
        }
        Box::pin(async { Err(offline()) })
    }
    fn session_capabilities(
        &self,
        _: SessionCapabilitiesArguments,
    ) -> BoxFuture<'_, Result<agstui_driving_core::CapabilitiesResult, BackendError>> {
        Box::pin(async move {
            self.catalog_reads.fetch_add(1, Ordering::SeqCst);
            if self.stall_catalog.load(Ordering::SeqCst) {
                return std::future::pending().await;
            }
            if let Some(reason) = self.capability_ending
                && self.catalog_override.lock().unwrap().is_none()
            {
                return Ok(Err(reason.into()));
            }
            self.catalog_override
                .lock()
                .unwrap()
                .clone()
                .or_else(|| self.catalog.clone())
                .map(|c| Ok(Box::new(c)))
                .ok_or_else(offline)
        })
    }
    fn client_tool(
        &self,
        tool: agentstudio_gateway_contract::session_commands_ext_wire::ClientTool,
    ) -> BoxFuture<'_, Result<serde_json::Value, BackendError>> {
        use agentstudio_gateway_contract::session_commands_ext_wire::ClientTool;
        self.tools.lock().unwrap().push(tool.clone());
        #[cfg(unix)]
        if let Some(socket) = self.upload_socket.lock().unwrap().as_mut() {
            use std::io::{BufRead, BufReader, Write};
            serde_json::to_writer(&mut *socket, &tool).unwrap();
            socket.write_all(b"\n").unwrap();
            let mut line = String::new();
            BufReader::new(socket).read_line(&mut line).unwrap();
            let answer: Option<serde_json::Value> = serde_json::from_str(&line).unwrap();
            return Box::pin(async move { answer.ok_or_else(offline) });
        }
        if self.fail.load(Ordering::SeqCst) {
            return Box::pin(async { Err(offline()) });
        }
        Box::pin(async move {
            if matches!(
                tool,
                ClientTool::SessionStartOptions { .. } | ClientTool::SessionAccountOptions { .. }
            ) {
                let held = self.hold_options.lock().unwrap().take();
                if let Some(hold) = held {
                    hold.notified().await;
                }
                if matches!(tool, ClientTool::SessionAccountOptions { .. }) {
                    return self
                        .account_options
                        .lock()
                        .unwrap()
                        .clone()
                        .ok_or_else(offline);
                }
                if let Some(options) = &self.start_options {
                    return Ok(options.clone());
                }
            }
            if matches!(tool, ClientTool::SessionSettingsChange { .. })
                && let Some(gate) = &self.settings_gate
            {
                gate.notified().await;
            }
            match tool {
                ClientTool::SessionAttachmentAppend { .. } if self.stall.load(Ordering::SeqCst) => {
                    std::future::pending().await
                }
                ClientTool::SessionAttachmentBegin { .. }
                | ClientTool::SessionAttachmentAppend { .. }
                | ClientTool::SessionAttachmentFinalize { .. }
                | ClientTool::SessionAttachmentCancel { .. } => self
                    .upload_replies
                    .lock()
                    .unwrap()
                    .pop_front()
                    .flatten()
                    .ok_or_else(offline),
                ClientTool::SessionStartOptions { endpoint, .. } => Ok(
                    json!({"agents":[{"agentProgram":"claude","endpoint":endpoint,"modes":[{"id":"code","name":"code"},{"id":"plan","name":"plan"}],"models":[],"catalogue":"lastSeen"}],"folders":["/demo"],"foldersTruncated":false}),
                ),
                ClientTool::SessionSettingsChange { mode, effort, .. } => Ok(self.settings_reply.lock().unwrap().take().unwrap_or_else(||
                    json!({"current":{"model":"a","mode":mode,"effort":effort},"applied":{"mode":mode,"effort":effort}})),
                ),
                _ => Err(offline()),
            }
        })
    }
    fn observe(&self, _: SessionRef) -> BoxFuture<'_, Result<ObservationStream, BackendError>> {
        if self.hold_dial.load(Ordering::SeqCst) {
            return Box::pin(std::future::pending());
        }
        if self.fail_dial.load(Ordering::SeqCst) {
            return Box::pin(async { Err(offline()) });
        }
        if let Some(stream) = self.observation.lock().unwrap().take() {
            return Box::pin(async move { Ok(stream) });
        }
        Box::pin(async {
            let turn = SessionObservation::Live {
                cursor: Cursor {
                    epoch: 9,
                    sequence: 1,
                },
                record: OrderedRecord {
                    sequence: 1,
                    event: TranscriptEvent::TurnStarted {
                        turn_id: "turn-a".into(),
                        input_id: "i".into(),
                    },
                },
            };
            let item=serde_json::from_str(r#"{"id":"m2","order":"2","firstSeenAtMs":10,"body":{"kind":"user","body":{"kind":"message","sender":"reader","text":{"text":"new text","cut":false}}}}"#).unwrap();
            let row = SessionObservation::Live {
                cursor: Cursor {
                    epoch: 9,
                    sequence: 2,
                },
                record: OrderedRecord {
                    sequence: 2,
                    event: TranscriptEvent::SessionItem { item },
                },
            };
            let piece = |value: serde_json::Value| {
                Ok(SessionObservation::LivePiece {
                    frame: serde_json::from_str(&value.to_string()).unwrap(),
                })
            };
            let opened = piece(json!({
                "kind":"openText","ordinal":1,"partRevision":2,"itemId":"m3",
                "partId":"p","text":{"text":"live","cut":false}
            }));
            let added = piece(json!({
                "kind":"textAddition","ordinal":2,"partRevision":2,"itemId":"m3",
                "partId":"p","fromByte":4,"text":" text"
            }));
            Ok(stream::iter([Ok(turn), Ok(row), opened, added])
                .chain(stream::pending())
                .boxed())
        })
    }
}
