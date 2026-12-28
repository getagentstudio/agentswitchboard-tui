use crate::resume_report::ResumeReport;
use adapter_api::generated::SessionMessageInfo;
use agentstudio_gateway_contract::{
    local_approval_wire::{ApprovalDecideReply, GatewayApprovalAnswer},
    session_contract::SessionRef,
};
use agentstudio_link_core::LinkClock;
use agstui_driving_core::{DecisionKey, METADATA_CALL_BUDGET, run_with_budget};
use agstui_opencode_transport::{JumpRefusal, SearchJump, SwitchboardTransport};
use agstui_switchboard_plugin::{
    PluginAction, PluginHandle, ScreenSnapshot, SwitchboardPluginState,
};
use opencode_tui::{
    Route, Tui,
    routes::session::messages::list::{Part, RowKey, ScrollAnchor},
};
use opentui::app::{App, TaskHandle};
use opentui::keymap::Disposer;
use opentui::widget::Widget;
use std::{cell::RefCell, rc::Rc, sync::Arc};

struct Dispatch(RefCell<Option<PluginAction>>);
pub(super) struct Refresh;
struct DismissNotice;

/// The one search on its way to the gateway. A newer one takes its place.
#[derive(Default)]
struct SearchOnItsWay(RefCell<Option<TaskHandle>>);

impl SearchOnItsWay {
    fn replace(&self, search: Option<TaskHandle>) {
        // Aborting drops the request, which resets its stream to the gateway.
        if let Some(older) = self.0.replace(search) {
            older.abort();
        }
    }
}

pub fn bind(app: &App, transport: Arc<SwitchboardTransport>) -> PluginHandle {
    // Keep the plugin handle on the UI thread. Its snapshot owns the transport.
    let refresh = app.proxy();
    transport.set_on_change(Arc::new(move || {
        let _ = refresh.send(Refresh);
    }));
    let proxy = app.proxy();
    let timer = transport.clone();
    let returned = transport.clone();
    let sent = app.proxy();
    transport.set_before_action(Arc::new(move || {
        let _ = sent.send(DismissNotice);
    }));
    let acted = app.proxy();
    PluginHandle::new(
        SwitchboardPluginState::from_transport(
            transport,
            |transport| {
                let mut screen = transport.read_chat(
                    |core, projection, connection, revision, chat, accepted| {
                        let mut screen = ScreenSnapshot::from_accepted_focus(
                            core,
                            transport.list_arguments(),
                            None,
                            accepted,
                        );
                        if let Some(projection) = projection {
                            screen.apply_projection(projection);
                        }
                        let connection = connection.local_time(|ms| {
                            i64::try_from(ms)
                                .ok()
                                .and_then(|ms| opencode_util::time::Zone::Local.at(ms))
                                .map_or(0, |civil| {
                                    u64::from(civil.hour * 60 + civil.minute) * 60_000
                                })
                        });
                        if connection.relay_closed() {
                            screen.closed_relay_at_ms = connection.since();
                        }
                        if let Some(active) = screen.active.as_mut() {
                            active.connection = connection;
                            active.live_revision = revision;
                            if let Some(chat) = chat {
                                active.closed = chat.closed();
                                active.archived = chat.archived();
                                if let Some(turn) = active.running_turn_id.as_deref()
                                    && chat.running_turn_id() != Some(turn)
                                {
                                    active.running_turn_id = None;
                                }
                            }
                        }
                        screen
                    },
                );
                screen.set_background(transport.background_marks());
                screen.fork_parent = transport.fork_parent();
                screen.file_line = transport.file_line();
                screen.can_remove_files = screen.file_line.is_some() && !transport.uploading();
                screen.mode_wait = transport.mode_wait_line();
                screen.recovery_notice = transport.recovery_notice();
                screen.workspace_name = screen
                    .filters
                    .workspace_id
                    .as_deref()
                    .and_then(|id| transport.workspace_name(id));
                if screen.active.is_none() {
                    screen.home_notice = transport.catalog_notice();
                    screen.start_location = Some(transport.start_location());
                    screen.empty_home_catalogs = transport.empty_home_catalogs();
                }
                if let Some(active) = screen.active.as_mut() {
                    screen.send_block = transport.send_block(&active.target.session_id);
                    active.catalog_notice = transport.catalog_notice();
                    active.approvals_slow = transport.approvals_slow();
                }
                screen
            },
            move |_, action| {
                let _ = proxy.send(Dispatch(RefCell::new(Some(action))));
            },
        )
        .with_return_writer(move |target, operation, text| {
            returned.offer_return(target, operation, text)
        })
        .with_clock(move || timer.monotonic_ms())
        .with_action_hook(move || {
            let _ = acted.send(DismissNotice);
        }),
    )
}

// Session actions register a key layer after route publication and before
// message_sync. Data::on_change is reserved for OpenCode's own store listener.
pub(crate) fn watch_session_route(
    tui: &Tui,
    transport: Arc<SwitchboardTransport>,
    handle: PluginHandle,
    resume: Rc<ResumeReport>,
) -> Disposer {
    let dismiss = tui.weak();
    tui.app.on_message(move |_, _: &DismissNotice| {
        if let Some(tui) = dismiss.upgrade() {
            tui.toasts.dismiss();
        }
    });
    delivery_notices::install(tui, transport.clone());
    crate::chat_recovery::install(tui, transport.clone());
    let was_open = std::cell::Cell::new(false);
    let previous = RefCell::new(tui.route());
    let weak = tui.weak();
    tui.keymap.keymap().on_state(move || {
        let Some(tui) = weak.upgrade() else { return };
        let route = tui.route();
        if !was_open.replace(tui.dialogs.is_open()) && tui.dialogs.is_open() {
            tui.toasts.dismiss();
        }
        if (*previous.borrow() != route
            || tui.dialogs.is_open()
            || !tui.textarea.borrow().as_ref().is_some_and(|area| {
                tui.app
                    .focused()
                    .is_some_and(|widget| widget.id() == area.id())
            }))
            && handle.state().reset_interrupt()
        {
            tui.toasts.error("Interrupt cancelled");
        }
        if *previous.borrow() == route
            && (!matches!(&*route, Route::Home) || Rc::ptr_eq(&previous.borrow(), &route))
        {
            return;
        }
        if matches!(&**previous.borrow(), Route::Session { .. }) {
            transport.cancel_upload();
        }
        let prior = previous.replace(route.clone());
        crate::chat_recovery::park_previous(&tui, &transport, &prior);
        resume.sync(&tui.app, &route);
        let Route::Session { id } = &*route else {
            if matches!(&*route, Route::Home) {
                if prior != route {
                    transport.show_home();
                }
                let home = transport.clone();
                let window = tui.weak();
                tui.app.defer(move |_| {
                    if let Some(ui) = window.upgrade()
                        && Rc::ptr_eq(&route, &ui.route())
                    {
                        // The folder cache may still belong to the session we just left.
                        // Refresh after detaching, even when Home uses that same folder.
                        let at = opencode_tui::features::location::active(&ui);
                        SwitchboardTransport::prepare_catalog(&ui.data, &at);
                        drop(opencode_tui::prompt::metadata::sync(&ui.data, &at));
                        crate::shell_assembly::home_location(&ui, &home);
                    }
                });
            }
            return;
        };
        if transport.complete_navigation(id.as_str()) {
            // OpenCode treats session.created as an empty session whose messages
            // will arrive live. Our first prompt was accepted before navigation.
            tui.data.message_invalidate(id);
            drop(tui.data.message_sync(id));
        }
        // Closing a failed provisional tab briefly selects its neighbour.
        // Focusing it would replace Home's agent choices during an immediate retry.
        if let Route::Session { id } = &*prior
            && ((transport.is_starting(id.as_str())
                && transport.has_home_retry()
                && crate::attachment_editor::returning_draft(&tui))
                || transport.take_failed_start(id.as_str()))
        {
            let weak = tui.weak();
            tui.app.defer(move |_| {
                if let Some(tui) = weak.upgrade()
                    && Rc::ptr_eq(&route, &tui.route())
                {
                    tui.navigate(Route::Home);
                }
            });
            return;
        }
        // The store installs its provisional tab before the transport can
        // see the POST. Never focus that local alias on the gateway.
        if tui.data.read(|state| state.is_creating(id))
            || transport.is_starting(id.as_str())
            || transport.failed_start(id.as_str())
        {
            return;
        }
        if !transport.read_chat(|_, _, _, _, _, accepted| {
            accepted.is_some_and(|t| t.session_id == id.as_str())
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

pub(crate) fn install(
    tui: &Rc<Tui>,
    transport: Arc<SwitchboardTransport>,
    clock: Arc<dyn LinkClock>,
    handle: PluginHandle,
    resume: Rc<ResumeReport>,
) {
    let home = transport.clone();
    let listener = handle.clone();
    let weak = tui.weak();
    tui.app.on_message(move |_, _: &Refresh| {
        // A settled focus can name the Mac the session lives on.
        if let Some(tui) = weak.upgrade() {
            crate::chat_recovery::refresh(&tui, &home);
            crate::shell_assembly::refresh_home(&tui, &home);
            resume.sync(&tui.app, &tui.route());
        }
        listener.state().refresh();
    });
    let weak = tui.weak();
    let ready = crate::composer_navigation::install(tui, transport.clone());
    let search = SearchOnItsWay::default();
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
            PluginAction::OpenQuestion { parent, question } => {
                crate::fork_question::send(&tui, transport, handle, parent, question)
            }
            PluginAction::StartReady { alias, real } => {
                if let Some(selected) = ready(&tui, alias, real) {
                    focus(&tui, transport, handle, selected, None);
                }
            }
            PluginAction::Focus(session) => {
                focus(&tui, transport, handle, session.session_id, None)
            }
            PluginAction::Reconnect(target) => {
                transport.retry_lost(&target);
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
            PluginAction::RefreshApprovals(target, generation) => {
                tui.app.spawn(
                    async move {
                        transport
                            .refresh_visible_approvals(&target, generation)
                            .await;
                        target
                    },
                    move |_, target| handle.state().finish_approval_check(&target),
                );
            }
            PluginAction::RefreshChoices(target) => {
                tui.app.spawn(
                    async move { transport.refresh_picker(target).await },
                    move |_, ()| handle.state().refresh(),
                );
            }
            PluginAction::RemoveFiles(target) => transport.remove_files_for(&target),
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
                let newer = tui.app.spawn(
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
                search.replace(Some(newer));
            }
            PluginAction::CancelSearch => search.replace(None),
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
                if matches!(reply, ApprovalDecideReply::AlreadyDecided { .. })
                    && let Some(tui) = weak.upgrade()
                {
                    // The winner's answer is unknown. Invalidate the cached lists and
                    // read what still waits, for the approval dialog and for OpenCode's forms.
                    tui.data.set_online(false);
                    tui.data.set_online(true);
                    let location = tui.data.read(|state| state.default_location().clone());
                    drop(tui.data.permission_sync(&location));
                    drop(tui.data.form_sync(&location));
                }
            } else if let Some(tui) = weak.upgrade() {
                tui.toasts.error("Approval decision could not be submitted");
            }
            handle.state().refresh();
        },
    );
}

pub(super) fn focus(
    tui: &Tui,
    transport: Arc<SwitchboardTransport>,
    handle: PluginHandle,
    id: String,
    jump: Option<(SessionRef, SearchJump)>,
) {
    let weak = tui.weak();
    let route = tui.route();
    let next = transport.clone();
    let navigation = transport.begin_focus_navigation(&id);
    tui.app.spawn(
        async move {
            if !transport
                .open_session_with_navigation(&id, navigation)
                .await
            {
                return None;
            }
            let info = transport.settled_focused_info(&id).await?;
            Some((id, info))
        },
        move |_, id| {
            let Some(tui) = weak.upgrade() else {
                return;
            };
            // A later tab switch owns the screen even if this RPC finishes late.
            if !Rc::ptr_eq(&route, &tui.route()) {
                return;
            }
            let Some((id, info)) = id else {
                tui.toasts.error("Session unavailable");
                return;
            };
            let already_mounted = matches!(&*route,Route::Session{id:shown} if shown.as_str()==id);

            tui.data.remember(info);
            let session = id.into();
            if !already_mounted || !tui.data.read(|s| s.messages_loading(&session)) {
                tui.data.evict_session(&session);
            }
            if !already_mounted {
                tui.show_session(session.clone());
            }
            let read = tui.data.message_sync(&session);
            crate::catalog_loading::load(&tui, next.clone(), handle.clone());
            let weak = tui.weak();
            tui.app.spawn(
                async move {
                    let _ = read.await;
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
    transport: &Arc<SwitchboardTransport>,
    target: &SessionRef,
    hit: Option<SearchJump>,
    handle: PluginHandle,
) {
    let Some(hit) = hit else {
        if transport.with_projection(|p| !p.revoked()) == Some(true) {
            show_loaded(tui, transport.clone(), target.clone(), None, handle);
        }
        return;
    };
    let item_id = match &hit {
        SearchJump::Around(hit) | SearchJump::NewestThroughHit(hit) => hit.item_id.clone(),
    };
    let weak = tui.weak();
    let transport = Arc::clone(transport);
    let target = target.clone();
    tui.app.spawn(
        async move {
            let opened = hit.open(&transport, &target).await;
            (transport, target, opened)
        },
        move |_, (transport, target, opened)| {
            handle.state().refresh();
            let Some(tui) = weak.upgrade() else { return };
            match opened {
                // The messages on screen make way only now that the hit's page is here.
                Ok(()) => show_loaded(&tui, transport, target, Some(item_id), handle),
                Err(JumpRefusal::MovedOn) => {}
                Err(refusal) => tui.toasts.error(refusal.to_string()),
            }
        },
    );
}

/// Reads the transcript again from the transport, and scrolls to `item_id` when given.
fn show_loaded(
    tui: &Tui,
    transport: Arc<SwitchboardTransport>,
    target: SessionRef,
    item_id: Option<String>,
    handle: PluginHandle,
) {
    let weak = tui.weak();
    let route = tui.route();
    let id = target.session_id.clone().into();
    tui.data.evict_session(&id);
    tui.app.spawn(tui.data.message_sync(&id), move |_, result| {
        handle.state().refresh();
        let Some(tui) = weak.upgrade() else { return };
        if result.is_err() || !Rc::ptr_eq(&route, &tui.route()) {
            return;
        }
        let anchor = if let Some(item_id) = item_id {
            let Some(message) = transport.message_stable_id_for_item(&target, &item_id) else {
                return;
            };
            let Some(row) = tui.data.read(|state| {
                let key = state.transcript(&id)?.key(&message)?;
                Some(match state.message(&id, &message)? {
                    SessionMessageInfo::Assistant(_) => RowKey::Part(key, Part::Text(0)),
                    _ => RowKey::Message(key),
                })
            }) else {
                return;
            };
            Some(ScrollAnchor {
                message,
                row,
                screen_y: 2.0,
                slack: 0.0,
            })
        } else {
            None
        };
        tui.tabs
            .set_scroll_anchor(&tui, id.as_str(), anchor.clone());
        tui.navigate(Route::Session { id: id.clone() });
        // Dropping the old view can save its viewport over the requested one.
        // The new view reads the anchor after its first sync.
        tui.tabs.set_scroll_anchor(&tui, id.as_str(), anchor);
    });
}

#[cfg(test)]
#[path = "desktop_actions_test.rs"]
mod tests;

#[path = "delivery_notices.rs"]
mod delivery_notices;
