//! OpenCode owns modal focus and dismissal. The native root owns the entire viewport.
use crate::session_picker_rows::{Filter, Row, clean};
use agentstudio_gateway_contract::{
    session_activity::MAX_ACTIVITY_TARGETS, session_contract::SessionRef,
};
use agentstudio_link_core::LinkClock;
use agstui_driving_core::SessionListViewState as List;
use agstui_driving_core::TabMark;
use agstui_opencode_transport::SwitchboardTransport;
use agstui_switchboard_plugin::PluginHandle;
use opencode_tui::Tui;
use opencode_tui_ui::{
    dialog::{DialogOptions, DialogSize},
    locale::truncate_width,
};
use opentui::app::TaskHandle;
use opentui::prelude::*;
use std::collections::{HashMap, HashSet};
use std::{
    cell::{Cell, RefCell},
    cmp::Reverse,
    rc::Rc,
    sync::Arc,
};

#[path = "sessions/session_picker_empty.rs"]
mod session_picker_empty;

pub(crate) const KEY: &str = "switchboard.agstui/switchboard.sessions";
struct Picker {
    root: View,
    body: View,
    input: Input,
    handle: PluginHandle,
    transport: Arc<SwitchboardTransport>,
    clock: Arc<dyn LinkClock>,
    filter: Cell<Filter>,
    query: RefCell<String>,
    position: Cell<usize>,
    generation: Cell<Option<u64>>,
    rows: RefCell<Vec<Row>>,
    page: Cell<usize>,
    retry: Cell<bool>,
    awaiting_load: Cell<bool>,
    error_notice: RefCell<Option<String>>,
    activity: RefCell<ViewportActivity>,
}

#[derive(Default)]
struct ViewportActivity {
    marks: HashMap<SessionRef, TabMark>,
    attempted: HashSet<SessionRef>,
    visible: Vec<SessionRef>,
    task: Option<TaskHandle>,
}

impl ViewportActivity {
    fn cancel(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }

    fn finish_batch(&mut self, targets: Vec<SessionRef>, marks: HashMap<SessionRef, TabMark>) {
        self.task = None;
        // Even an empty reply completes these targets for the current generation.
        self.attempted.extend(targets);
        self.marks.extend(marks);
    }

    fn update(
        &mut self,
        rows: &[Row],
        start: usize,
        page: usize,
        spawn: impl FnOnce(Vec<SessionRef>) -> TaskHandle,
    ) {
        let mut visible = Vec::new();
        for row in rows.iter().skip(start).take(page) {
            if !row.archived
                && row.session.session_state.as_deref() == Some("active")
                && let Some(endpoint) = &row.session.endpoint
            {
                let target = SessionRef {
                    endpoint: endpoint.clone(),
                    session_id: row.session.session_id.clone(),
                };
                if !visible.contains(&target) {
                    visible.push(target);
                }
            }
        }
        if self.visible != visible {
            self.cancel();
            self.visible = visible;
        } else if self.task.is_some() {
            return;
        }
        let missing: Vec<_> = self
            .visible
            .iter()
            .filter(|target| !self.attempted.contains(*target) && !self.marks.contains_key(*target))
            .take(MAX_ACTIVITY_TARGETS)
            .cloned()
            .collect();
        if !missing.is_empty() {
            self.task = Some(spawn(missing));
        }
    }
}

impl Drop for ViewportActivity {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub(super) fn install(
    tui: &Rc<Tui>,
    handle: PluginHandle,
    transport: Arc<SwitchboardTransport>,
    clock: Arc<dyn LinkClock>,
) -> impl Fn(&Rc<Tui>, &str, Option<String>) + use<> {
    let current = Rc::new(RefCell::new(None::<Rc<Picker>>));
    let open = current.clone();
    let window = tui.weak();
    tui.app.on_key_capture(move |cx, key| {
        let Some(ui) = window
            .upgrade()
            .filter(|ui| ui.dialogs.key().as_deref() == Some(KEY))
        else {
            return;
        };
        let Some(picker) = open.borrow().clone() else {
            return;
        };
        if key.kind == opentui::input::KeyEventKind::Release {
            return;
        }
        if key.matches("escape") {
            ui.dialogs.clear();
        } else if key.matches("enter") {
            picker.choose(&ui, picker.position.get());
        } else if key.matches("tab") {
            picker.change_filter(&ui, picker.filter.get().next());
        } else if key.matches("r") && picker.retry.get() {
            picker.handle.retry_sessions();
        } else if key.matches("up")
            || key.matches("ctrl+n")
            || key.matches("ctrl+p")
            || key.matches("down")
            || key.matches("pageup")
            || key.matches("pagedown")
            || key.matches("home")
            || key.matches("end")
        {
            let step = if key.matches("pageup") || key.matches("pagedown") {
                picker.page.get()
            } else if key.matches("home") || key.matches("end") {
                usize::MAX
            } else {
                1
            };
            picker.navigate(
                &ui,
                step,
                key.matches("up")
                    || key.matches("ctrl+p")
                    || key.matches("pageup")
                    || key.matches("home"),
            );
        } else {
            return;
        }
        cx.stop_propagation();
        cx.prevent_default();
    });
    let window = tui.weak();
    let open = current.clone();
    let repaint = Rc::new(move || {
        if let Some(ui) = window.upgrade()
            && let Some(picker) = open.borrow().clone()
        {
            picker.paint(&ui);
        }
    });
    let resize = repaint.clone();
    tui.app.on_resize(move |_, _, _| resize());
    tui.app
        .on_message(move |_, _: &crate::desktop_actions::Refresh| repaint());
    move |ui, query, error_notice| {
        let theme = ui.page();
        let app = &ui.app;
        let input = Input::new(app)
            .set_value(query)
            .height(1)
            .placeholder("Search sessions…")
            .placeholder_color(theme.text.muted)
            .colors(theme.text.base, theme.background.raised.high)
            .focused_colors(theme.text.base, theme.background.raised.high)
            .cursor_color(theme.text.base);
        let body = View::new(app).column().grow(1.0);
        let close = ui.weak();
        let header = View::new(app)
            .row()
            .height(1)
            .child(&Text::new(app, "Sessions").grow(1.0).fg(theme.text.base))
            .child(
                &Text::new(app, "esc")
                    .fg(theme.text.muted)
                    .mouse_pointer(MousePointer::POINTER)
                    .on_mouse(move |_, e| {
                        if e.kind == MouseEventKind::Up(MouseButton::Left)
                            && let Some(ui) = close.upgrade()
                        {
                            ui.dialogs.clear();
                        }
                    }),
            );
        let root = View::new(app)
            .absolute()
            .column()
            .z_index(3100)
            .width(Length::percent(100.0))
            .height(Length::percent(100.0))
            .padding_x(1)
            .bg(theme.background.base)
            .child(&header)
            .child(&input)
            .child(&body);
        let picker = Rc::new(Picker {
            root,
            body,
            input,
            handle: handle.clone(),
            clock: clock.clone(),
            transport: transport.clone(),
            filter: Cell::default(),
            query: RefCell::new(query.to_lowercase()),
            position: Cell::default(),
            generation: Cell::default(),
            rows: RefCell::default(),
            page: Cell::new(1),
            retry: Cell::new(false),
            awaiting_load: Cell::new(false),
            error_notice: RefCell::new(error_notice),
            activity: RefCell::default(),
        });
        let weak = Rc::downgrade(&picker);
        let window = ui.weak();
        picker.input.on_change(move |_, value| {
            if let (Some(p), Some(ui)) = (weak.upgrade(), window.upgrade()) {
                p.query.replace(value.to_lowercase());
                p.rows.borrow_mut().clear();
                p.position.set(0);
                p.paint(&ui);
            }
        });
        let weak = Rc::downgrade(&picker);
        let window = ui.weak();
        picker.root.on_mouse(move |_, e| {
            if matches!(
                e.kind,
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
            ) && let (Some(p), Some(ui)) = (weak.upgrade(), window.upgrade())
            {
                p.navigate(&ui, 1, e.kind == MouseEventKind::ScrollUp);
            }
        });
        let dismiss = current.clone();
        let input = picker.input.clone();
        ui.dialogs.replace(
            move |cx| {
                cx.focus(&input);
                View::new(&cx.app).height(0)
            },
            Some(Box::new(move || {
                if let Some(p) = dismiss.take() {
                    p.activity.borrow_mut().cancel();
                    p.root.detach();
                }
            })),
            DialogOptions::new(DialogSize::XLarge).key(KEY),
        );
        app.root().add(&picker.root);
        current.replace(Some(picker.clone()));
        picker.paint(ui);
        picker.input.focus();
    }
}

impl Picker {
    fn choose(&self, ui: &Tui, index: usize) {
        let rows = self.rows.borrow();
        if let Some(row) = rows.get(index)
            && let Some(generation) = self.generation.get()
        {
            if self.handle.open_painted_session(generation, &row.session) {
                ui.dialogs.clear();
            } else {
                crate::toast_notices::show_error(ui, "The session list changed. Choose again.");
            }
        }
    }
    fn navigate(self: &Rc<Self>, ui: &Tui, step: usize, up: bool) {
        let position = self.position.get();
        self.rows.borrow_mut().clear();
        self.position.set(if up {
            position.saturating_sub(step)
        } else {
            position.saturating_add(step)
        });
        self.paint(ui);
    }
    fn change_filter(self: &Rc<Self>, ui: &Tui, filter: Filter) {
        self.filter.set(filter);
        self.rows.borrow_mut().clear();
        self.position.set(0);
        self.paint(ui);
    }
    fn paint(self: &Rc<Self>, ui: &Tui) {
        let mut screen = self.handle.picker_snapshot();
        let app = &ui.app;
        let theme = ui.page();
        let (width, height) = app.size();
        // At 32 columns the command needs the cell normally used for right padding.
        let signed_out = matches!(&screen.sessions,
            List::Error { message, .. } if message == agstui_projection::router_reason_words::LOGIN_REQUIRED);
        let right = u16::from(!signed_out || width > 32);
        self.root.padding_edge(Edge::Right, right);
        let width = usize::from(width.saturating_sub(1 + right));
        self.body.clear();
        let mut rows = Vec::new();
        let mut notice = None;
        let mut reset = false;
        match &screen.sessions {
            List::Loaded {
                sessions,
                generation,
                partial,
                workspace_filter_applied,
            } => {
                reset = self.generation.replace(Some(*generation)) != Some(*generation);
                if reset {
                    self.activity.take();
                }
                for (target, mark) in &self.activity.borrow().marks {
                    screen
                        .background
                        .entry(target.clone())
                        .and_modify(|old| {
                            if matches!(old, TabMark::Unknown | TabMark::Elsewhere) {
                                *old = *mark;
                            }
                        })
                        .or_insert(*mark);
                }
                let now = self.clock.now_unix_ms();
                for session in sessions {
                    rows.push(Row::new(
                        session,
                        &screen,
                        self.transport.picker_details(session),
                        now,
                    ));
                }
                rows.sort_by_key(|r| (!r.waiting, Reverse(r.session.registered_at_ms)));
                let mut scope = Vec::new();
                if *partial {
                    scope.push("Partial list — more sessions may exist".into());
                }
                if let Some(machine) = &screen.machine_filter {
                    scope.push(format!("Machine: {}", clean(machine)));
                }
                if let Some(title) = &screen.filters.title_filter {
                    scope.push(format!("Title: {}", clean(title.as_str())));
                }
                if screen.filters.workspace_id.is_some() || workspace_filter_applied.is_some() {
                    let label = if *workspace_filter_applied == Some(false) {
                        "Workspace not applied"
                    } else {
                        "Workspace"
                    };
                    scope.push(format!(
                        "{label}: {}",
                        screen
                            .workspace_name
                            .as_deref()
                            .map(clean)
                            .or_else(|| screen.filters.workspace_id.as_deref().and_then(|id| id
                                .get(id.len().saturating_sub(4)..)
                                .map(|s| format!("Workspace {s}"))))
                            .unwrap_or_else(|| "scoped".into())
                    ));
                }
                if !scope.is_empty() {
                    notice = Some(scope.join(" · "));
                }
            }
            List::Loading { .. } | List::Idle | List::Error { .. } => {}
        }
        let unavailable = matches!(screen.sessions, List::Idle | List::Error { .. });
        self.retry.set(unavailable);
        if matches!(screen.sessions, List::Loaded { .. }) && self.awaiting_load.replace(false) {
            self.error_notice.borrow_mut().take();
            crate::toast_notices::dismiss(ui);
        } else if unavailable {
            self.awaiting_load.set(true);
        }
        let tabs = View::new(app).row().height(1).margin_edge(Edge::Bottom, 1);
        for (filter, title) in [
            (Filter::All, "All"),
            (Filter::Waiting, "Waiting"),
            (Filter::Archived, "Archived"),
        ] {
            if filter != Filter::All {
                tabs.add(&Text::new(app, " · ").fg(theme.text.muted));
            }
            let count = rows.iter().filter(|r| r.matches(filter, "")).count();
            let label = if count > 0 && width >= 44 {
                format!("{title} ({count})")
            } else {
                title.into()
            };
            let weak = Rc::downgrade(self);
            let owner = ui.weak();
            tabs.add(
                &Text::new(app, label)
                    .fg(if filter == self.filter.get() {
                        theme.text.base
                    } else {
                        theme.text.muted
                    })
                    .mouse_pointer(MousePointer::POINTER)
                    .on_mouse(move |_, event| {
                        if event.kind == MouseEventKind::Up(MouseButton::Left)
                            && let (Some(p), Some(ui)) = (weak.upgrade(), owner.upgrade())
                        {
                            p.change_filter(&ui, filter);
                        }
                    }),
            );
        }
        self.body.add(&tabs);
        let error_notice = self.error_notice.borrow().clone();
        let error_lines = error_notice.as_deref().map_or(0, |text| {
            text.chars().count().div_ceil(width.max(1)).max(1) + 1
        });
        let page =
            usize::from(height).saturating_sub(4 + usize::from(notice.is_some()) + error_lines) / 3;
        self.page.set(page.max(1));
        if let Some(error_text) = error_notice.as_deref() {
            self.body.add(
                &Text::new(app, error_text)
                    .fg(theme.text.feedback.error.base)
                    .wrap(WrapMode::Word)
                    .width(Length::percent(100.0))
                    .margin_edge(Edge::Bottom, 1),
            );
        }
        if let Some(text) = notice {
            self.body.add(
                &Text::new(app, truncate_width(&text, width))
                    .height(1)
                    .fg(theme.text.muted),
            );
        }
        rows.retain(|r| r.matches(self.filter.get(), self.query.borrow().trim()));
        if !reset
            && let Some(selected) = self.rows.borrow().get(self.position.get())
            && let Some(index) = rows.iter().position(|r| r.session == selected.session)
        {
            self.position.set(index);
        }
        if reset {
            self.position.set(
                rows.iter()
                    .position(|r| {
                        screen.active.as_ref().is_some_and(|a| {
                            a.target.session_id == r.session.session_id
                                && r.session.endpoint.as_ref() == Some(&a.target.endpoint)
                        })
                    })
                    .unwrap_or(0),
            );
        }
        self.position
            .set(self.position.get().min(rows.len().saturating_sub(1)));
        if rows.is_empty() {
            self.paint_empty(ui, &screen.sessions, width);
        }
        self.rows.replace(rows);
        self.paint_rows(ui, width);
    }
    fn paint_rows(self: &Rc<Self>, ui: &Tui, width: usize) {
        let app = &ui.app;
        let theme = ui.page();
        let first = self.position.get() / self.page.get() * self.page.get();
        if let Some(generation) = self.generation.get() {
            self.activity.borrow_mut().update(
                &self.rows.borrow(),
                first,
                self.page.get(),
                |targets| {
                    let source = self.transport.clone();
                    let weak = Rc::downgrade(self);
                    let window = ui.weak();
                    let requested = targets.clone();
                    app.spawn(
                        async move { source.picker_activity(generation, targets).await },
                        move |_, marks| {
                            if let (Some(p), Some(ui)) = (weak.upgrade(), window.upgrade())
                                && p.generation.get() == Some(generation)
                            {
                                p.activity.borrow_mut().finish_batch(requested, marks);
                                p.paint(&ui);
                            }
                        },
                    )
                },
            );
        }
        for (index, row) in self
            .rows
            .borrow()
            .iter()
            .enumerate()
            .skip(first)
            .take(self.page.get())
        {
            let selected = index == self.position.get();
            let bg = if selected {
                theme.background.action.primary.focused
            } else {
                theme.background.base
            };
            let fg = if selected {
                theme.text.action.primary.focused
            } else {
                theme.text.base
            };
            let available = width.saturating_sub(row.age.len() + usize::from(!row.age.is_empty()));
            let heading = View::new(app)
                .row()
                .height(1)
                .child(
                    &Text::new(app, truncate_width(&row.title, available))
                        .grow(1.0)
                        .fg(fg),
                )
                .child(&Text::new(app, row.age.clone()).fg(fg));
            let window = ui.weak();
            let weak = Rc::downgrade(self);
            let generation = self.generation.get();
            let painted = row.session.clone();
            self.body.add(
                &View::new(app)
                    .column()
                    .height(2)
                    .margin_edge(Edge::Bottom, 1)
                    .bg(bg)
                    .mouse_pointer(MousePointer::POINTER)
                    .child(&heading)
                    .child(
                        &Text::new(app, truncate_width(&row.details, width))
                            .height(1)
                            .fg(if selected { fg } else { theme.text.muted }),
                    )
                    .on_mouse(move |_, event| {
                        if event.kind == MouseEventKind::Up(MouseButton::Left)
                            && let (Some(p), Some(ui)) = (weak.upgrade(), window.upgrade())
                        {
                            if generation == p.generation.get()
                                && p.rows
                                    .borrow()
                                    .get(index)
                                    .is_some_and(|r| r.session == painted)
                            {
                                p.choose(&ui, index);
                            } else {
                                crate::toast_notices::show_error(
                                    &ui,
                                    "The session list changed. Choose again.",
                                );
                            }
                        }
                    }),
            );
        }
    }
}

#[cfg(test)]
#[path = "session_picker_view_test.rs"]
mod tests;
