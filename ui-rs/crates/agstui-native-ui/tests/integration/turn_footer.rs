//! N2: OpenCode's own footer times a live answer from its prompt. A prompt saved with
//! `firstSeenAtMs: 0`, after a turn saved in 2023, must never make it a multi-day duration.
use agentstudio_gateway_contract::{
    local_approval_wire::{
        ApprovalDecideArguments, ApprovalDecideReply, SessionApprovalsArguments,
        SessionApprovalsReply,
    },
    observation_records::{
        Cursor, OrderedRecord, SessionObservation, StopReason, TranscriptEvent, TurnOutcome,
    },
    session_command_wire::{
        SessionBodyRangeArguments, SessionCommandArguments, SessionCommandResult,
        SessionCommandStatusArguments,
    },
    session_commands_ext_wire::{
        SessionCapabilitiesArguments, SessionCapabilitiesReply, SessionCreateArguments,
        SessionCreateReply,
    },
    session_contract::SessionRef,
    session_focus_wire::{SessionFocusArguments, SessionFocusResult},
    session_list_wire::{SessionListArguments, SessionListReply},
    session_read_wire::{ReadPageArguments, ReadPageReply, SearchArguments, SearchReply},
};
use agentstudio_test_support::ManualLinkClock;
use agstui_driving_core::{BackendError, GatewayBackendPort, ObservationStream};
use agstui_native_ui::mount_switchboard_shell;
use agstui_opencode_transport::SwitchboardTransport;
use agstui_switchboard_plugin::{
    PluginHandle, ScreenSnapshot, SwitchboardPluginState, with_bound_state,
};
use futures_util::{StreamExt, future::BoxFuture, stream};
use opencode_tui::Route;
use opentui::app::App;
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

const SESSION: &str = "00000000-0000-7000-8000-0000000000f1";
/// When the attachment opens: a real 2026 clock reading.
const OPENED_MS: u64 = 1_798_000_000_000;
const NOV_2023_MS: u64 = 1_700_000_000_001;

/// A saved 2023 turn and a saved prompt with no reported time; its answer arrives live
/// once `release` is notified.
struct SavedTurns {
    release: Arc<tokio::sync::Notify>,
}

fn unavailable<'a, T: Send + 'a>() -> BoxFuture<'a, Result<T, BackendError>> {
    Box::pin(async {
        Err(BackendError::Transport {
            message: "not part of this test".into(),
        })
    })
}

fn item(order: u64, seen: u64, body: Value) -> Value {
    json!({"items":[{"id":format!("m{order}"),"order":order.to_string(),"firstSeenAtMs":seen,"body":body}]})
}

fn prompt(order: u64, seen: u64, text: &str) -> Value {
    let text = json!({"text":text,"cut":false});
    item(
        order,
        seen,
        json!({"kind":"user","body":{"kind":"message","sender":"reader","text":text}}),
    )
}

fn answer(order: u64, seen: u64, text: &str) -> Value {
    let group = json!({"id":format!("g{order}"),"order":order.to_string()});
    let body = json!({"kind":"message","text":{"text":text,"cut":false}});
    item(
        order,
        seen,
        json!({"kind":"assistant","group":group,"body":body}),
    )
}

impl GatewayBackendPort for SavedTurns {
    fn list_sessions(
        &self,
        _: SessionListArguments,
    ) -> BoxFuture<'_, Result<SessionListReply, BackendError>> {
        let endpoint =
            json!({"endpointId":"claude-local","serviceId":"00000000-0000-0000-0000-000000000001"});
        let sessions = json!({"partial":false,"sessions":[{"sessionId":SESSION,"machineId":"desktop",
            "title":"Footer timing","endpoint":endpoint}]});
        Box::pin(async move { Ok(serde_json::from_value(sessions).unwrap()) })
    }
    fn read_page(
        &self,
        args: ReadPageArguments,
    ) -> BoxFuture<'_, Result<ReadPageReply, BackendError>> {
        let messages = [
            prompt(1, NOV_2023_MS, "old question"),
            answer(2, NOV_2023_MS + 4_000, "old answer"),
            // Saved before the Router recorded first-seen times.
            prompt(3, 0, "new question"),
        ];
        let page = json!({
            "asOf":{"kind":"savedHistory","historyId":"book","event":"4"},"pinId":"pin",
            "messages":messages,"older":{"kind":"exhausted"},"newer":{"kind":"exhausted"}});
        let reply = ReadPageReply::Ok {
            target: args.target,
            page: serde_json::from_value(page).unwrap(),
        };
        Box::pin(async move { Ok(reply) })
    }
    fn search(&self, _: SearchArguments) -> BoxFuture<'_, Result<SearchReply, BackendError>> {
        unavailable()
    }
    fn observe(&self, _: SessionRef) -> BoxFuture<'_, Result<ObservationStream, BackendError>> {
        let snapshot = SessionObservation::SnapshotEnd(Cursor {
            epoch: 1,
            sequence: 0,
        });
        let live = |sequence, event| {
            Ok(SessionObservation::Live {
                cursor: Cursor { epoch: 1, sequence },
                record: OrderedRecord { sequence, event },
            })
        };
        let reply = answer(4, OPENED_MS + 7_000, "new answer")["items"][0].to_string();
        let mut turn = vec![
            live(
                1,
                TranscriptEvent::TurnStarted {
                    turn_id: "t".into(),
                    input_id: "m3".into(),
                },
            ),
            live(
                2,
                TranscriptEvent::SessionItem {
                    item: serde_json::from_str(&reply).unwrap(),
                },
            ),
            live(
                3,
                TranscriptEvent::TurnEnded {
                    turn_id: "t".into(),
                    outcome: TurnOutcome::Ended {
                        stop_reason: StopReason::EndTurn,
                        local_cause: None,
                    },
                },
            ),
        ];
        let release = self.release.clone();
        let turn = stream::once(async move { release.notified().await })
            .flat_map(move |()| stream::iter(std::mem::take(&mut turn)));
        Box::pin(async move {
            Ok(stream::iter([Ok(snapshot)])
                .chain(turn)
                .chain(stream::pending())
                .boxed())
        })
    }
    fn focus_session(
        &self,
        args: SessionFocusArguments,
    ) -> BoxFuture<'_, Result<SessionFocusResult, BackendError>> {
        Box::pin(async move {
            Ok(SessionFocusResult {
                accepted: true,
                current_switch_number: args.switch_number,
            })
        })
    }
    fn submit_command(
        &self,
        _: SessionCommandArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        unavailable()
    }
    fn interrupt_command(
        &self,
        _: SessionCommandArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        unavailable()
    }
    fn command_status(
        &self,
        _: SessionCommandStatusArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        unavailable()
    }
    fn read_body_range(
        &self,
        _: SessionBodyRangeArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        unavailable()
    }
    fn list_approvals(
        &self,
        _: SessionApprovalsArguments,
    ) -> BoxFuture<'_, Result<SessionApprovalsReply, BackendError>> {
        unavailable()
    }
    fn decide_approval(
        &self,
        _: ApprovalDecideArguments,
    ) -> BoxFuture<'_, Result<ApprovalDecideReply, BackendError>> {
        unavailable()
    }
    fn create_session(
        &self,
        _: SessionCreateArguments,
    ) -> BoxFuture<'_, Result<SessionCreateReply, BackendError>> {
        unavailable()
    }
    fn session_capabilities(
        &self,
        _: SessionCapabilitiesArguments,
    ) -> BoxFuture<'_, Result<SessionCapabilitiesReply, BackendError>> {
        unavailable()
    }
}

#[test]
fn a_live_answer_is_timed_from_its_saved_prompt() {
    let app = App::headless(Default::default()).unwrap();
    let runtime = app.runtime();
    let clock = Arc::new(ManualLinkClock::new());
    clock.advance(Duration::from_millis(OPENED_MS));
    let release = Arc::new(tokio::sync::Notify::new());
    let transport = Arc::new(
        SwitchboardTransport::new(
            Arc::new(SavedTurns {
                release: release.clone(),
            }),
            clock.clone(),
            Arc::new(|| uuid::Uuid::now_v7().to_string()),
            Default::default(),
        )
        .unwrap(),
    );
    assert!(runtime.block_on(transport.refresh_sessions()));
    assert!(runtime.block_on(transport.open_session(SESSION)));
    let screen = Rc::new(RefCell::new(String::new()));
    let seen = screen.clone();
    let released = Cell::new(false);
    app.set_timeout(Duration::from_secs(10), |cx| cx.quit());
    app.on_headless_frame(move |cx, frame| {
        let text = (0..frame.height)
            .map(|y| frame.row(y))
            .collect::<Vec<_>>()
            .join("\n");
        // The answer arrives 7s after the saved prompt showed.
        if text.contains("new question") && !released.replace(true) {
            clock.advance(Duration::from_secs(7));
            release.notify_one();
        }
        let settled = text.contains("new answer") && text.contains("Gateway · ");
        *seen.borrow_mut() = text;
        if settled {
            cx.quit();
        }
    });
    let handle = PluginHandle::new(SwitchboardPluginState::new(ScreenSnapshot::default, |_| {}));
    with_bound_state(handle, || {
        let route = Route::Session { id: SESSION.into() };
        let tui = mount_switchboard_shell(&app, transport, route).unwrap();
        app.clone().run().unwrap();
        tui.plugins.deactivate_all();
    });
    let screen = screen.borrow();
    // The unreported prompt time shows when the attachment opened, so the answer took 7s.
    assert!(screen.contains("Gateway · 7.0s"), "{screen}");
    let days = screen.as_bytes().windows(3);
    let mut days = days.filter(|w| w[0].is_ascii_digit() && w[1] == b'd' && w[2] == b' ');
    assert!(days.next().is_none(), "multi-day duration: {screen}");
}
