//! An in-process gateway that serves one session's saved page, then replays scripted live
//! records once released, under a headless OpenCode shell with a stepped clock.
use agentstudio_gateway_contract::{
    local_approval_wire::{
        ApprovalDecideArguments, ApprovalDecideReply, SessionApprovalsArguments,
        SessionApprovalsReply,
    },
    observation_records::{Cursor, OrderedRecord, SessionObservation, TranscriptEvent},
    session_command_wire::{
        SessionBodyRangeArguments, SessionCommandArguments, SessionCommandResult,
        SessionCommandStatusArguments,
    },
    session_commands_ext_wire::{
        SessionCapabilitiesArguments, SessionCreateArguments, SessionCreateReply,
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
    cell::RefCell,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

pub const SESSION: &str = "00000000-0000-7000-8000-0000000000f1";

/// One saved message group with a single item.
pub fn item(order: u64, seen: u64, body: Value) -> Value {
    json!({"items":[{"id":format!("m{order}"),"order":order.to_string(),"firstSeenAtMs":seen,"body":body}]})
}

pub fn prompt(order: u64, seen: u64, text: &str) -> Value {
    let text = json!({"text":text,"cut":false});
    let body = json!({"kind":"message","sender":"reader","text":text});
    item(order, seen, json!({"kind":"user","body":body}))
}

pub fn answer(order: u64, seen: u64, text: &str) -> Value {
    let group = json!({"id":format!("g{order}"),"order":order.to_string()});
    let body = json!({"kind":"message","text":{"text":text,"cut":false}});
    item(
        order,
        seen,
        json!({"kind":"assistant","group":group,"body":body}),
    )
}

/// A group's only item as a live record.
pub fn live_item(sequence: u64, group: &Value) -> SessionObservation {
    let raw = group["items"][0].to_string();
    let item = serde_json::from_str(&raw).unwrap();
    live(sequence, TranscriptEvent::SessionItem { item })
}

pub fn live(sequence: u64, event: TranscriptEvent) -> SessionObservation {
    SessionObservation::Live {
        cursor: Cursor { epoch: 1, sequence },
        record: OrderedRecord { sequence, event },
    }
}

pub struct ScriptedGateway {
    pub page: Vec<Value>,
    pub capabilities: Option<agstui_driving_core::CapabilitiesResult>,
    /// Sent after the snapshot once `release` is notified.
    pub live: Mutex<Vec<SessionObservation>>,
    pub release: Arc<tokio::sync::Notify>,
}

fn unavailable<'a, T: Send + 'a>() -> BoxFuture<'a, Result<T, BackendError>> {
    Box::pin(async {
        Err(BackendError::Transport {
            message: "not part of this test".into(),
        })
    })
}

impl GatewayBackendPort for ScriptedGateway {
    fn list_sessions(
        &self,
        _: SessionListArguments,
    ) -> BoxFuture<'_, Result<SessionListReply, BackendError>> {
        let endpoint =
            json!({"endpointId":"claude-local","serviceId":"00000000-0000-0000-0000-000000000001"});
        let sessions = json!({"partial":false,"sessions":[{"sessionId":SESSION,"machineId":"desktop",
            "title":"Scripted session","endpoint":endpoint}]});
        Box::pin(async move { Ok(serde_json::from_value(sessions).unwrap()) })
    }
    fn read_page(
        &self,
        args: ReadPageArguments,
    ) -> BoxFuture<'_, Result<ReadPageReply, BackendError>> {
        let page = json!({
            "asOf":{"kind":"savedHistory","historyId":"book","event":"9"},"pinId":"pin",
            "messages":self.page,"older":{"kind":"exhausted"},"newer":{"kind":"exhausted"}});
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
        let mut live = std::mem::take(&mut *self.live.lock().unwrap());
        let history: Vec<_> = live
            .drain(
                ..live
                    .iter()
                    .take_while(|e| matches!(e, SessionObservation::History { .. }))
                    .count(),
            )
            .map(Ok)
            .collect();
        let release = self.release.clone();
        let live = stream::once(async move { release.notified().await })
            .flat_map(move |()| stream::iter(std::mem::take(&mut live).into_iter().map(Ok)));
        Box::pin(async move {
            Ok(stream::iter(history)
                .chain(stream::iter([Ok(snapshot)]))
                .chain(live)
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
    ) -> BoxFuture<'_, Result<agstui_driving_core::CapabilitiesResult, BackendError>> {
        match self.capabilities.clone() {
            Some(caps) => Box::pin(async move { Ok(caps) }),
            None => unavailable(),
        }
    }
}

/// Mounts the shell on `SESSION` and calls `step` with each frame's text until it returns
/// true or ten seconds pass. Returns the last frame.
pub fn run_headless(
    gateway: ScriptedGateway,
    clock: Arc<ManualLinkClock>,
    step: impl FnMut(&str) -> bool + 'static,
) -> String {
    run_at_size(gateway, clock, Default::default(), false, step)
}

pub fn run_at_size(
    gateway: ScriptedGateway,
    clock: Arc<ManualLinkClock>,
    options: opentui::app::HeadlessOptions,
    show_commands: bool,
    mut step: impl FnMut(&str) -> bool + 'static,
) -> String {
    crate::shell_schedule::one_worker!();
    let app = App::headless(options).unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let runtime = app.runtime();
    let transport = Arc::new(
        SwitchboardTransport::new(
            Arc::new(gateway),
            clock,
            Arc::new(|| uuid::Uuid::now_v7().to_string()),
            Default::default(),
        )
        .unwrap(),
    );
    assert!(runtime.block_on(transport.refresh_sessions()));
    assert!(runtime.block_on(transport.open_session(SESSION)));
    let screen = Rc::new(RefCell::new(String::new()));
    let seen = screen.clone();
    app.set_timeout(Duration::from_secs(10), |cx| cx.quit());
    app.on_headless_frame(move |cx, frame| {
        let text = (0..frame.height)
            .map(|y| frame.row(y))
            .collect::<Vec<_>>()
            .join("\n");
        let done = step(&text);
        *seen.borrow_mut() = text;
        if done {
            cx.quit();
        }
    });
    let handle = PluginHandle::new(SwitchboardPluginState::new(ScreenSnapshot::default, |_| {}));
    with_bound_state(handle, || {
        let route = Route::Session { id: SESSION.into() };
        let tui = mount_switchboard_shell(&app, transport, route).unwrap();
        if show_commands {
            opencode_tui::dialogs::settings::update(&tui, |value| {
                value["session"]["verbosity"] = "medium".into()
            });
        }
        app.clone().run().unwrap();
        tui.plugins.deactivate_all();
    });
    screen.take()
}
