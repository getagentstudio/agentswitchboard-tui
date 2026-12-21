use agentstudio_gateway_contract::{
    local_approval_wire::GatewayApprovalAnswer, session_contract::SessionRef,
};
use agentstudio_link_core::LinkClock;
use agstui_driving_core::{DecisionKey, METADATA_CALL_BUDGET, run_with_budget};
use agstui_opencode_transport::{SearchJump, SwitchboardTransport};
use agstui_switchboard_plugin::{
    PluginAction, PluginHandle, ScreenSnapshot, SwitchboardPluginState,
};
use opencode_tui::{Route, Tui};
use opentui::app::App;
use opentui::keymap::Disposer;
use std::{cell::RefCell, rc::Rc, sync::Arc};

struct Dispatch(RefCell<Option<PluginAction>>);
struct Refresh;

pub fn bind(app: &App, transport: Arc<SwitchboardTransport>) -> PluginHandle {
    // Keep the plugin handle on the UI thread. Its snapshot owns the transport.
    let refresh = app.proxy();
    transport.set_on_change(Arc::new(move || {
        let _ = refresh.send(Refresh);
    }));
    let proxy = app.proxy();
    PluginHandle::new(SwitchboardPluginState::from_transport(
        transport,
        |transport| {
            let mut screen = transport.with_driving_core(|core| {
                ScreenSnapshot::from_filtered_core(core, transport.list_arguments(), None)
            });
            transport.with_projection(|projection| screen.apply_projection(projection));
            screen
        },
        move |_, action| {
            let _ = proxy.send(Dispatch(RefCell::new(Some(action))));
        },
    ))
}

// OpenCode installs the new view's key layers after publishing its route.
// A retained transcript can skip both the picker and the message request.
pub fn watch_session_route(
    tui: &Tui,
    transport: Arc<SwitchboardTransport>,
    handle: PluginHandle,
) -> Disposer {
    let previous = RefCell::new(tui.route());
    let weak = tui.weak();
    tui.keymap.keymap().on_state(move || {
        let Some(tui) = weak.upgrade() else { return };
        let route = tui.route();
        if *previous.borrow() == route {
            return;
        }
        previous.replace(route.clone());
        let Route::Session { id } = &*route else {
            return;
        };
        if !transport.with_driving_core(|core| {
            core.active_focus()
                .is_some_and(|t| t.session_id == id.as_str())
        }) {
            focus(
                &tui,
                transport.clone(),
                handle.clone(),
                id.as_str().to_owned(),
                None,
            );
        }
    })
}

pub fn install(
    tui: &Rc<Tui>,
    transport: Arc<SwitchboardTransport>,
    clock: Arc<dyn LinkClock>,
    handle: PluginHandle,
) {
    let listener = handle.clone();
    tui.app
        .on_message(move |_, _: &Refresh| listener.state().refresh());
    let weak = tui.weak();
    tui.app.on_message(move |_, message: &Dispatch| {
        let Some(tui) = weak.upgrade() else {
            return;
        };
        let Some(action) = message.0.take() else {
            return;
        };
        let transport = transport.clone();
        let handle = handle.clone();
        let clock = clock.clone();
        match action {
            PluginAction::Focus(session) => {
                focus(&tui, transport, handle, session.session_id, None)
            }
            PluginAction::Reconnect(target) => {
                transport.detach();
                handle.state().finish_reconnect(&target);
                focus(&tui, transport, handle, target.session_id, None);
            }
            PluginAction::Around { target, hit } => jump(
                &tui,
                transport,
                handle,
                target,
                Some(SearchJump::Around(hit)),
            ),
            PluginAction::NewestThroughHit { target, hit } => jump(
                &tui,
                transport,
                handle,
                target,
                Some(SearchJump::NewestThroughHit(hit)),
            ),
            PluginAction::JumpLatest(target) => jump(&tui, transport, handle, target, None),
            PluginAction::RefreshSessions => {
                tui.app.spawn(
                    async move {
                        transport.refresh_sessions().await;
                    },
                    move |_, _| handle.state().refresh(),
                );
            }
            PluginAction::Search {
                generation,
                arguments,
            } => {
                tui.app.spawn(
                    async move {
                        run_with_budget(
                            clock.as_ref(),
                            METADATA_CALL_BUDGET,
                            transport.backend().search(arguments),
                        )
                        .await
                    },
                    move |_, result| {
                        handle.state().finish_search(
                            generation,
                            result.map_err(|_| "Search unavailable".to_owned()),
                        )
                    },
                );
            }
            PluginAction::Interrupt { target, turn_id } => {
                tui.app.spawn(
                    async move {
                        transport.interrupt_turn(&target, &turn_id).await;
                        handle.state().finish_interrupt(&target, &turn_id);
                    },
                    |_, _| {},
                );
            }
            PluginAction::CheckCommandStatus(args) => {
                tui.app.spawn(
                    async move { transport.check_status(args).await },
                    move |_, _| handle.state().refresh(),
                );
            }
            PluginAction::Decide { key, answer } => {
                submit_decision(&tui, transport, handle, key, answer, None)
            }
            PluginAction::RetryPendingDecision(p) => submit_decision(
                &tui,
                transport,
                handle,
                p.key,
                p.answer,
                Some(p.operation_id),
            ),
        }
    });
}

fn submit_decision(
    tui: &Tui,
    transport: Arc<SwitchboardTransport>,
    handle: PluginHandle,
    key: DecisionKey,
    answer: GatewayApprovalAnswer,
    retry: Option<String>,
) {
    let weak = tui.weak();
    tui.app.spawn(
        async move {
            let reply = transport.submit_answer(key.clone(), answer, retry).await;
            (key, reply)
        },
        move |_, (key, reply)| {
            if let Some(reply) = reply {
                handle.state().finish_decision(key, &reply);
            } else if let Some(tui) = weak.upgrade() {
                tui.toasts.error("Approval decision could not be submitted");
            }
            handle.state().refresh();
        },
    );
}

fn focus(
    tui: &Tui,
    transport: Arc<SwitchboardTransport>,
    handle: PluginHandle,
    id: String,
    jump: Option<(SessionRef, SearchJump)>,
) {
    let weak = tui.weak();
    let route = tui.route();
    let next = transport.clone();
    tui.app.spawn(
        async move {
            if !transport.open_session(&id).await {
                return None;
            }
            Some(id)
        },
        move |_, id| {
            let Some(tui) = weak.upgrade() else {
                return;
            };
            // A later tab switch owns the screen even if this RPC finishes late.
            if !Rc::ptr_eq(&route, &tui.route()) {
                return;
            }
            let Some(id) = id else {
                tui.toasts.error("Session unavailable");
                return;
            };
            let already_mounted = matches!(&*route,Route::Session{id:shown} if shown.as_str()==id);
            let session = id.into();
            if !already_mounted || !tui.data.read(|s| s.messages_loading(&session)) {
                tui.data.evict_session(&session);
            }
            if !already_mounted {
                tui.show_session(session.clone());
            }
            let read = tui.data.message_sync(&session);
            tui.app.spawn(
                async move {
                    let _ = read.await;
                    next.refresh_approvals().await;
                    (next, handle)
                },
                move |_, (next, handle)| {
                    handle.state().refresh();
                    if let Some((target, hit)) = jump
                        && let Some(tui) = weak.upgrade()
                    {
                        reload(&tui, &next, &target, Some(hit), handle);
                    }
                },
            );
        },
    );
}
fn jump(
    tui: &Tui,
    transport: Arc<SwitchboardTransport>,
    handle: PluginHandle,
    target: SessionRef,
    hit: Option<SearchJump>,
) {
    if transport.with_driving_core(|c| c.active_focus() == Some(&target)) {
        reload(tui, &transport, &target, hit, handle);
    } else if let Some(hit) = hit {
        focus(
            tui,
            transport,
            handle,
            target.session_id.clone(),
            Some((target, hit)),
        );
    }
}
fn reload(
    tui: &Tui,
    transport: &SwitchboardTransport,
    target: &SessionRef,
    hit: Option<SearchJump>,
    handle: PluginHandle,
) {
    if transport.set_jump(target, hit) {
        let id = target.session_id.clone().into();
        tui.data.evict_session(&id);
        // Command enablement is evaluated by the plugin's wake handler.
        // The store redraw alone cannot enable Jump to latest after a search.
        tui.app.spawn(tui.data.message_sync(&id), move |_, _| {
            handle.state().refresh()
        });
    }
}
