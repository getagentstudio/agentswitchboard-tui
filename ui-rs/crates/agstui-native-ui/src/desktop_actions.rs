use agentstudio_gateway_contract::session_contract::SessionRef;
use agentstudio_link_core::LinkClock;
use agstui_driving_core::{METADATA_CALL_BUDGET, run_with_budget};
use agstui_opencode_transport::{SearchJump, SwitchboardTransport};
use agstui_switchboard_plugin::{
    PluginAction, PluginHandle, ScreenSnapshot, SwitchboardPluginState,
};
use opencode_tui::Tui;
use opentui::app::App;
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
            other => {
                tui.app.spawn(
                    async move {
                        match other {
                            PluginAction::RefreshSessions => {
                                transport.refresh_sessions().await;
                            }
                            PluginAction::Search {
                                generation,
                                arguments,
                            } => {
                                let result = run_with_budget(
                                    clock.as_ref(),
                                    METADATA_CALL_BUDGET,
                                    transport.backend().search(arguments),
                                )
                                .await;
                                handle.state().finish_search(
                                    generation,
                                    result.map_err(|_| "Search unavailable".to_owned()),
                                );
                            }
                            PluginAction::Interrupt { target, turn_id } => {
                                transport.interrupt_turn(&target, &turn_id).await;
                                handle.state().finish_interrupt(&target, &turn_id);
                            }
                            PluginAction::CheckCommandStatus(args) => {
                                transport.check_status(args).await
                            }
                            PluginAction::Decide { key, answer } => {
                                if let Some(reply) =
                                    transport.submit_answer(key.clone(), answer, None).await
                                {
                                    handle.state().finish_decision(key, &reply);
                                }
                            }
                            PluginAction::RetryPendingDecision(p) => {
                                if let Some(reply) = transport
                                    .submit_answer(p.key.clone(), p.answer, Some(p.operation_id))
                                    .await
                                {
                                    handle.state().finish_decision(p.key, &reply);
                                }
                            }
                            _ => return,
                        }
                        handle.state().refresh();
                    },
                    |_, _| {},
                );
            }
        }
    });
}
fn focus(
    tui: &Tui,
    transport: Arc<SwitchboardTransport>,
    handle: PluginHandle,
    id: String,
    jump: Option<(SessionRef, SearchJump)>,
) {
    let weak = tui.weak();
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
            let Some(id) = id else {
                tui.toasts.error("Session unavailable");
                return;
            };
            let session = id.into();
            tui.data.evict_session(&session);
            tui.show_session(session.clone());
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
