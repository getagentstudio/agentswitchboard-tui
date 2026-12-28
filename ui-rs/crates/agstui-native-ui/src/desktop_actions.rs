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
    let sent = app.proxy();
    transport.set_before_action(Arc::new(move || {
        let _ = sent.send(DismissNotice);
    }));
    let acted = app.proxy();
    PluginHandle::new(
        SwitchboardPluginState::from_transport(
            transport,
            |transport| {
                let mut screen = transport.with_driving_core(|core| {
                    ScreenSnapshot::from_filtered_core(core, transport.list_arguments(), None)
                });
                transport.with_projection(|projection| screen.apply_projection(projection));
                let lost_at_ms = transport
                    .lost_at_ms()
                    .and_then(|ms| opencode_util::time::Zone::Local.at(i64::try_from(ms).ok()?))
                    .map(|civil| u64::from(civil.hour * 60 + civil.minute) * 60_000);
                if transport.relay_is_closed() {
                    screen.closed_relay_at_ms = lost_at_ms;
                }
                screen.file_line = transport.file_line();
                screen.workspace_name = screen
                    .filters
                    .workspace_id
                    .as_deref()
                    .and_then(|id| transport.workspace_name(id));
                if screen.active.is_none() {
                    screen.home_notice = transport.catalog_notice();
                    screen.start_location = Some(transport.start_location());
                }
                if let Some(active) = screen.active.as_mut() {
                    active.relay_closed = screen.closed_relay_at_ms.is_some();
                    screen.send_block = transport.send_block(&active.target.session_id);
                    active.catalog_notice = transport.catalog_notice();
                    active.lost_at_ms = lost_at_ms;
                }
                screen
            },
            move |_, action| {
                let _ = proxy.send(Dispatch(RefCell::new(Some(action))));
            },
        )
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
    // The store can remove an optimistic tab before OpenCode's submit
    // failure saves its draft. In that order Home is already mounted.
    let files = transport.clone();
    let home = tui.weak();
    tui.app.on_layout_changed(move |cx, _, _| {
        let Some(tui) = home.upgrade() else { return };
        let Some(mut notice) = tui.toasts.current() else {
            return;
        };
        let creation_failed = notice.title.as_deref() == Some("Creating a session failed");
        let failed_start =
            creation_failed || notice.title.as_deref() == Some("Failed to set up session");
        let failed_prompt =
            failed_start || notice.title.as_deref() == Some("Failed to send prompt");
        let file_refused = failed_prompt && crate::attachment_editor::file_refused(&tui, &files);
        let lifetime = std::time::Duration::from_secs(12);
        if creation_failed || file_refused || notice.duration != Some(lifetime) {
            if let Some(reason) =
                crate::selection_recovery::restore_refused(&tui, &files, &notice.message)
            {
                notice.title = Some("Not changed".into());
                notice.message = reason;
            } else if notice.message == agstui_opencode_transport::UPLOAD_CANCELLED {
                notice.variant = Default::default();
                notice.title = Some("Cancelled".into());
            } else if file_refused
                || (failed_start && notice.message == SwitchboardTransport::returned_start_notice())
            {
                notice.title = Some("Not sent".into());
            } else if creation_failed {
                let title = if notice.message.contains("The session may have been started") {
                    "Not known yet"
                } else {
                    "Not started"
                };
                notice.title = Some(title.into());
            }
            // Replace the host default once. Pausing queues all subsequent
            // notices behind this one, including replacement-turn warnings.
            tui.toasts.show(notice.duration(lifetime));
        }
        if !matches!(&*tui.route(), Route::Home) && !failed_start {
            return;
        }
        let window = tui.weak();
        cx.app().defer(move |_| {
            let Some(tui) = window.upgrade() else { return };
            let empty = tui
                .textarea
                .borrow()
                .as_ref()
                .is_some_and(|area| area.text().is_empty());
            if empty
                && (matches!(&*tui.route(), Route::Home) || failed_start)
                && let Some(draft) = tui.prompt.drafts.take(None)
            {
                // Remount through the public route so OpenCode restores the
                // full entry, including its cursor and mention metadata.
                tui.prompt.drafts.save(None, draft);
                tui.navigate(Route::Home);
            }
        });
    });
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
        if *previous.borrow() == route {
            return;
        }
        if matches!(&**previous.borrow(), Route::Session { .. }) {
            transport.cancel_upload();
        }
        let prior = previous.replace(route.clone());
        resume.sync(&tui.app, &route);
        let Route::Session { id } = &*route else {
            if matches!(&*route, Route::Home) {
                transport.show_home();
                let home = transport.clone();
                let window = tui.weak();
                tui.app.defer(move |_| {
                    if let Some(ui) = window.upgrade() {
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
        listener.state().refresh();
        // A settled focus can name the Mac the session lives on.
        if let Some(tui) = weak.upgrade() {
            if !tui.dialogs.is_open() && home.start_folder().is_some() {
                crate::shell_assembly::home_location(&tui, &home);
            }
            resume.sync(&tui.app, &tui.route());
        }
    });
    let weak = tui.weak();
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
            PluginAction::Focus(session) => {
                focus(&tui, transport, handle, session.session_id, None)
            }
            PluginAction::Reconnect(target) => {
                if transport.relay_is_closed() {
                    return;
                }
                if transport.retry_lost(&target) {
                    return;
                }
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
            PluginAction::RefreshChoices(target) => {
                tui.app.spawn(
                    async move { transport.refresh_picker(target).await },
                    move |_, ()| handle.state().refresh(),
                );
            }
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
    let navigation = transport.begin_focus_navigation(&id);
    tui.app.spawn(
        async move {
            if !transport
                .open_session_with_navigation(&id, navigation)
                .await
            {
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
            let Some(info) = next.focused_info(&id) else {
                tui.toasts.error("Session unavailable");
                return;
            };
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
