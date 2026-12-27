//! Drive both sides of a backend call from one manually advanced clock.
use agentstudio_gateway_contract::local_approval_wire::{
    ApprovalDecideArguments, ApprovalDecideReply, GatewayApprovalAnswer, SessionApprovalsArguments,
    SessionApprovalsReply,
};
use agentstudio_gateway_contract::session_command_wire::{
    SessionBodyRangeArguments, SessionCommandArguments, SessionCommandResult,
    SessionCommandStatusArguments,
};
use agentstudio_gateway_contract::session_commands_ext_wire::{
    SessionCapabilitiesArguments, SessionCapabilitiesReply, SessionCreateArguments,
    SessionCreateReply,
};
use agentstudio_gateway_contract::session_contract::{EndpointRef, SessionRef};
use agentstudio_gateway_contract::session_focus_wire::{SessionFocusArguments, SessionFocusResult};
use agentstudio_gateway_contract::session_list_wire::{SessionListArguments, SessionListReply};
use agentstudio_gateway_contract::session_read_wire::{
    ReadPageArguments, ReadPageReply, SearchArguments, SearchReply,
};

use agentstudio_link_core::LinkClock;
use agentstudio_test_support::ManualLinkClock;
use agstui_driving_core::{
    APPROVAL_CALL_BUDGET, BackendError, COMMAND_CALL_BUDGET, DriveEffect, DriveEvent, DrivingCore,
    GatewayBackendPort, METADATA_CALL_BUDGET, ObservationStream, SESSION_LIST_CALL_BUDGET,
    run_with_budget,
};
use futures_util::future::BoxFuture;
use std::{
    future::Future,
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll, Wake, Waker},
    time::Duration,
};

struct DelayedBackend {
    clock: ManualLinkClock,
    delay: Option<Duration>,
}
impl DelayedBackend {
    fn respond<T: Send + 'static>(&self, reply: T) -> BoxFuture<'_, Result<T, BackendError>> {
        Box::pin(async move {
            if let Some(delay) = self.delay {
                self.clock.sleep_until(self.clock.now().after(delay)).await;
            } else {
                std::future::pending::<()>().await;
            }
            Ok(reply)
        })
    }
}
impl GatewayBackendPort for DelayedBackend {
    fn list_sessions(
        &self,
        _args: SessionListArguments,
    ) -> BoxFuture<'_, Result<SessionListReply, BackendError>> {
        self.respond(SessionListReply {
            machines: None,
            workspaces: None,
            sessions: vec![],
            partial: true,
            workspace_filter_applied: Some(true),
        })
    }

    fn read_page(
        &self,
        _args: ReadPageArguments,
    ) -> BoxFuture<'_, Result<ReadPageReply, BackendError>> {
        Box::pin(std::future::pending())
    }

    fn search(&self, _args: SearchArguments) -> BoxFuture<'_, Result<SearchReply, BackendError>> {
        Box::pin(std::future::pending())
    }

    fn observe(
        &self,
        _target: SessionRef,
    ) -> BoxFuture<'_, Result<ObservationStream, BackendError>> {
        Box::pin(std::future::pending())
    }

    fn focus_session(
        &self,
        _args: SessionFocusArguments,
    ) -> BoxFuture<'_, Result<SessionFocusResult, BackendError>> {
        Box::pin(std::future::pending())
    }

    fn submit_command(
        &self,
        _args: SessionCommandArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        Box::pin(std::future::pending())
    }

    fn interrupt_command(
        &self,
        _args: SessionCommandArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        Box::pin(std::future::pending())
    }

    fn command_status(
        &self,
        _args: SessionCommandStatusArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        Box::pin(std::future::pending())
    }

    fn read_body_range(
        &self,
        _args: SessionBodyRangeArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        Box::pin(std::future::pending())
    }

    fn list_approvals(
        &self,
        _args: SessionApprovalsArguments,
    ) -> BoxFuture<'_, Result<SessionApprovalsReply, BackendError>> {
        Box::pin(std::future::pending())
    }

    fn decide_approval(
        &self,
        _args: ApprovalDecideArguments,
    ) -> BoxFuture<'_, Result<ApprovalDecideReply, BackendError>> {
        self.respond(ApprovalDecideReply::SavedDecision {})
    }

    fn create_session(
        &self,
        _args: SessionCreateArguments,
    ) -> BoxFuture<'_, Result<SessionCreateReply, BackendError>> {
        Box::pin(std::future::pending())
    }

    fn session_capabilities(
        &self,
        _args: SessionCapabilitiesArguments,
    ) -> BoxFuture<'_, Result<SessionCapabilitiesReply, BackendError>> {
        Box::pin(std::future::pending())
    }
}

#[test]
fn budgets_leave_room_for_gateway_and_person_link_delays() {
    assert_eq!(SESSION_LIST_CALL_BUDGET, Duration::from_secs(25));
    assert!(SESSION_LIST_CALL_BUDGET > Duration::from_secs(20));
    assert_eq!(APPROVAL_CALL_BUDGET, Duration::from_secs(65));
    assert!(APPROVAL_CALL_BUDGET >= Duration::from_secs(60));
    assert_eq!(COMMAND_CALL_BUDGET, Duration::from_secs(15));
    assert_eq!(METADATA_CALL_BUDGET, Duration::from_secs(65));
}

#[derive(Default)]
struct WakeCount(AtomicUsize);

impl Wake for WakeCount {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn at_boundary<T>(
    clock: &ManualLinkClock,
    call: BoxFuture<'_, Result<T, BackendError>>,
    budget: Duration,
    seconds: u64,
) -> Poll<Result<T, BackendError>> {
    let wakes = Arc::new(WakeCount::default());
    let waker = Waker::from(wakes.clone());
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(run_with_budget(clock, budget, call));
    let tick = Duration::from_millis(1);
    assert!(future.as_mut().poll(&mut cx).is_pending());
    clock.advance(Duration::from_secs(seconds) - tick);
    assert!(future.as_mut().poll(&mut cx).is_pending());
    let before = wakes.0.load(Ordering::SeqCst);
    clock.advance(tick);
    assert!(
        wakes.0.load(Ordering::SeqCst) > before,
        "no wake at {seconds}s"
    );
    future.as_mut().poll(&mut cx)
}

#[test]
fn twenty_second_refresh_completes_but_a_stall_expires_at_twenty_five() {
    for delay in [Some(Duration::from_secs(20)), None] {
        let clock = ManualLinkClock::new();
        clock.advance(Duration::from_secs(42));
        let mock = DelayedBackend {
            clock: clock.clone(),
            delay,
        };
        let backend: &dyn GatewayBackendPort = &mock;
        let mut core = DrivingCore::new();
        let effects = core.apply(DriveEvent::RequestSessionList {
            arguments: Default::default(),
            now_ms: clock.now_unix_ms(),
        });
        let [
            DriveEffect::ListSessions {
                arguments, budget, ..
            },
        ] = effects.as_slice()
        else {
            panic!("expected list call")
        };
        let call = backend.list_sessions(arguments.clone());
        if delay.is_some() {
            assert_eq!(
                at_boundary(&clock, call, *budget, 20),
                Poll::Ready(Ok(SessionListReply {
                    machines: None,
                    workspaces: None,
                    sessions: vec![],
                    partial: true,
                    workspace_filter_applied: Some(true)
                }))
            );
        } else {
            assert_eq!(
                at_boundary(&clock, call, *budget, 25),
                Poll::Ready(Err(BackendError::TimedOut {
                    budget: SESSION_LIST_CALL_BUDGET
                }))
            );
        }
    }
}

#[test]
fn delayed_decision_succeeds_or_retries_the_exact_call_after_sixty_five_seconds() {
    for delay in [Some(Duration::from_secs(55)), None] {
        let clock = ManualLinkClock::new();
        let mock = DelayedBackend {
            clock: clock.clone(),
            delay,
        };
        let backend: &dyn GatewayBackendPort = &mock;
        let mut core = DrivingCore::new();
        let target = SessionRef {
            endpoint: EndpointRef {
                service_id: "00000000-0000-7000-8000-000000000001".into(),
                endpoint_id: "codex".into(),
            },
            session_id: "session".into(),
        };
        let effects = core.apply(DriveEvent::SubmitDecision {
            target: target.clone(),
            request_id: "r".into(),
            operation_id: "00000000-0000-7000-8000-000000000002".into(),
            answer: GatewayApprovalAnswer::Approval { option_id: 2 },
        });
        let [
            DriveEffect::DecideApproval {
                arguments,
                attempt,
                budget,
            },
        ] = effects.as_slice()
        else {
            panic!("missing decision")
        };
        assert_eq!(*attempt, 1);
        let call = backend.decide_approval(arguments.clone());
        if delay.is_some() {
            let result = at_boundary(&clock, call, *budget, 55);
            assert_eq!(
                result,
                Poll::Ready(Ok(ApprovalDecideReply::SavedDecision {}))
            );
        } else {
            let result = at_boundary(&clock, call, *budget, 65);
            let Poll::Ready(Err(error)) = result else {
                panic!("expected timeout")
            };
            assert_eq!(
                error,
                BackendError::TimedOut {
                    budget: APPROVAL_CALL_BUDGET
                }
            );
            core.apply(DriveEvent::DecisionCallFailed {
                target: target.clone(),
                request_id: arguments.request_id.clone(),
                operation_id: arguments.operation_id.clone(),
                attempt: *attempt,
                cause: error.to_string(),
            });
            assert_eq!(
                core.apply(DriveEvent::RetryPendingDecision {
                    target,
                    request_id: "r".into()
                }),
                vec![DriveEffect::DecideApproval {
                    attempt: 2,
                    arguments: arguments.clone(),
                    budget: APPROVAL_CALL_BUDGET
                }]
            );
        }
    }
}
