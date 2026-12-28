use agentstudio_gateway_contract::local_approval_wire::{
    ApprovalDecideArguments, ApprovalDecideReply, SessionApprovalsArguments, SessionApprovalsReply,
};
use agentstudio_gateway_contract::session_command_wire::{
    SessionBodyRangeArguments, SessionCommandArguments, SessionCommandOutcome,
    SessionCommandResult, SessionCommandStatusArguments,
};
use agentstudio_gateway_contract::session_commands_ext_wire::{
    SessionCapabilitiesArguments, SessionCreateArguments, SessionCreateReply,
};
use agentstudio_gateway_contract::session_contract::SessionRef;
use agentstudio_gateway_contract::session_focus_wire::{SessionFocusArguments, SessionFocusResult};
use agentstudio_gateway_contract::session_list_wire::{SessionListArguments, SessionListReply};
use agentstudio_gateway_contract::session_read_wire::{
    ReadPageArguments, ReadPageReply, SearchArguments, SearchReply,
};
use futures_util::future::BoxFuture;

use agentstudio_gateway_contract::observation_records::{
    Cursor, EndReason, OrderedRecord, SessionObservation, TranscriptEvent,
};
use agstui_driving_core::{BackendError, GatewayBackendPort, ObservationStream};

use futures_util::{StreamExt, stream};
use serde_json::json;
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Default)]
pub struct Gateway {
    pub directory_rows: AtomicUsize,
    pub watches: AtomicUsize,
    pub decisions: Mutex<Vec<ApprovalDecideArguments>>,
    pub sent: Mutex<Vec<String>>,
    pub submitted_actions: Mutex<Vec<serde_json::Value>>,
    pub finish_follow: std::sync::Arc<tokio::sync::Notify>,
    pub turn: Mutex<Option<String>>,
    pub pages: AtomicUsize,
    pub empty_next_list: std::sync::atomic::AtomicBool,
}

pub fn payload() -> String {
    let url = format!("https://{}Z", "0123456789abcdef".repeat(6));
    assert_eq!(url.len(), 105);
    (0..40).map(|n| format!("line {n}\n")).collect::<String>() + &url
}

fn target() -> SessionRef {
    serde_json::from_value(json!({"sessionId":"ses_demo","endpoint":{"serviceId":"00000000-0000-0000-0000-000000000001","endpointId":"codex-local"}})).unwrap()
}

impl GatewayBackendPort for Gateway {
    fn list_sessions(
        &self,
        _: SessionListArguments,
    ) -> BoxFuture<'_, Result<SessionListReply, BackendError>> {
        Box::pin(async move {
            let count = self.directory_rows.load(Ordering::SeqCst).max(1);
            let sessions = (0..count)
                .map(|index| {
                    json!({
                        "sessionId":if index==0{"ses_demo".to_owned()}else{format!("ses_{index}")},
                        "machineId":"m","endpoint":target().endpoint,"title":"Demo"
                    })
                })
                .collect::<Vec<_>>();
            Ok(serde_json::from_value(json!({"sessions":sessions,"partial":true})).unwrap())
        })
    }
    fn focus_session(
        &self,
        args: SessionFocusArguments,
    ) -> BoxFuture<'_, Result<SessionFocusResult, BackendError>> {
        Box::pin(async move {
            assert_eq!(args.target, target());
            Ok(SessionFocusResult {
                accepted: true,
                current_switch_number: args.switch_number,
            })
        })
    }
    fn read_page(
        &self,
        args: ReadPageArguments,
    ) -> BoxFuture<'_, Result<ReadPageReply, BackendError>> {
        use agentstudio_gateway_contract::session_read_wire::PageSelector;
        self.pages.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            assert_eq!(args.target, target());
            let (id, newer) = match args.selector {
                PageSelector::Newest => (2, json!({"kind":"exhausted"})),
                PageSelector::Around { hit } => {
                    assert_eq!(hit.item_id, "m1");
                    (1, json!({"kind":"more","from":"1"}))
                }
                _ => panic!("unexpected read"),
            };
            let body = json!({"kind":"user","body":{"kind":"message","sender":"reader","text":{"text":format!("message {id}"),"cut":false}}});
            let item = json!({"id":format!("m{id}"),"order":id.to_string(),"firstSeenAtMs":10,"body":body});
            let page = json!({"asOf":{"kind":"savedHistory","historyId":"book","event":"2"},"pinId":"pin","messages":[{"items":[item]}],"older":{"kind":"exhausted"},"newer":newer});
            Ok(ReadPageReply::Ok {
                target: args.target,
                page: serde_json::from_value(page).unwrap(),
            })
        })
    }
    fn search(&self, args: SearchArguments) -> BoxFuture<'_, Result<SearchReply, BackendError>> {
        Box::pin(async move {
            assert_eq!(args.words.as_str(), "needle");
            let hit = json!({"historyId":"book","itemId":"m1","place":"1","revision":"1"});
            Ok(serde_json::from_value(json!({"kind":"ok","hits":[{"target":target(),"hit":hit,"matchedField":"userMessage","snippet":"matched snippet"}],"truncated":false})).unwrap())
        })
    }
    fn observe(
        &self,
        session: SessionRef,
    ) -> BoxFuture<'_, Result<ObservationStream, BackendError>> {
        Box::pin(async move {
            assert_eq!(session, target());
            if self.watches.fetch_add(1, Ordering::SeqCst) > 0 {
                let returned: ObservationStream =
                    stream::iter([Ok(SessionObservation::SnapshotEnd(Cursor {
                        epoch: 1,
                        sequence: 1,
                    }))])
                    .chain(stream::pending())
                    .boxed();
                return Ok(returned);
            }
            let turn = SessionObservation::Live {
                cursor: Cursor {
                    epoch: 1,
                    sequence: 1,
                },
                record: OrderedRecord {
                    sequence: 1,
                    event: TranscriptEvent::TurnStarted {
                        turn_id: "turn-A".into(),
                        input_id: "i".into(),
                    },
                },
            };
            let finish = self.finish_follow.clone();
            let events: ObservationStream = stream::iter([Ok(turn)])
                .chain(stream::once(async move {
                    finish.notified().await;
                    Ok(SessionObservation::Ended(EndReason::Continue))
                }))
                .boxed();
            Ok(events)
        })
    }
    fn list_approvals(
        &self,
        args: SessionApprovalsArguments,
    ) -> BoxFuture<'_, Result<SessionApprovalsReply, BackendError>> {
        Box::pin(async move {
            assert_eq!(args.target, target());
            if self.directory_rows.load(Ordering::SeqCst) > 0 {
                return Ok(SessionApprovalsReply::Ready{items:serde_json::from_value(json!([{
                    "kind":"providerQuestion","requestId":"release-label","prompt":"What release label should I use?",
                    "fields":[{"kind":"text","fieldId":1,"label":"Release label","required":true}]
                }])).unwrap()});
            }
            if self.empty_next_list.swap(false, Ordering::SeqCst) {
                return Ok(SessionApprovalsReply::Ready { items: vec![] });
            }
            let items = json!([{"kind":"providerApproval","title":"Read","subject":payload(),"requestId":"per_demo","options":[{"id":4,"label":"Once","effect":"allow","lasts":"thisRequest","allowAlways":false}]}]);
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
            let mut decisions = self.decisions.lock().unwrap();
            decisions.push(args);
            if decisions.len() == 1 {
                Ok(ApprovalDecideReply::Unavailable {
                    reason: "offline".into(),
                })
            } else {
                Ok(ApprovalDecideReply::SavedDecision {})
            }
        })
    }
    fn submit_command(
        &self,
        args: SessionCommandArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        Box::pin(async move {
            assert_eq!(args.target, target());
            self.sent
                .lock()
                .unwrap()
                .push(args.request["requestId"].as_str().unwrap().into());
            let action = &args.request["action"];
            self.submitted_actions.lock().unwrap().push(action.clone());
            if action["kind"] == "rewindSession" {
                return Ok(SessionCommandResult {
                    command_id: args.request["requestId"].as_str().unwrap().into(),
                    outcome: SessionCommandOutcome::OnRecord { receipt: 2 },
                    router_reply: Some(json!({
                        "kind": "answered",
                        "ending": {"kind":"refused", "reason":"rewindUnsupported"}
                    })),
                    returned_text: None,
                });
            }
            Err(BackendError::Transport {
                message: "lost reply".into(),
            })
        })
    }
    fn interrupt_command(
        &self,
        args: SessionCommandArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        Box::pin(async move {
            assert_eq!(args.target, target());
            let action = &args.request["action"];
            assert_eq!(action["kind"], "interruptTurn");
            *self.turn.lock().unwrap() = Some(action["targetTurnId"].as_str().unwrap().into());
            Ok(SessionCommandResult {
                command_id: args.request["requestId"].as_str().unwrap().into(),
                outcome: SessionCommandOutcome::OnRecord { receipt: 2 },
                router_reply: None,
                returned_text: None,
            })
        })
    }
    fn command_status(
        &self,
        args: SessionCommandStatusArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        Box::pin(async move {
            assert_eq!(args.target, target());
            Ok(SessionCommandResult {
                command_id: args.command_id,
                outcome: SessionCommandOutcome::CannotTellYet,
                router_reply: None,
                returned_text: None,
            })
        })
    }
    fn create_session(
        &self,
        _: SessionCreateArguments,
    ) -> BoxFuture<'_, Result<SessionCreateReply, BackendError>> {
        panic!("unexpected create")
    }
    fn read_body_range(
        &self,
        _: SessionBodyRangeArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        panic!("unexpected range")
    }
    fn session_capabilities(
        &self,
        args: SessionCapabilitiesArguments,
    ) -> BoxFuture<'_, Result<agstui_driving_core::CapabilitiesResult, BackendError>> {
        assert_eq!(args.target, target());
        Box::pin(async { Ok(Err("storeUnavailable".into())) })
    }
}
