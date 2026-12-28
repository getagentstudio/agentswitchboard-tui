use crate::{
    PluginHandle,
    dialog_layout::{Grid, layer},
};
use agentstudio_gateway_contract::session_contract::SessionRef;
use agstui_projection::SanitizedText;
use opencode_plugin_abi::{
    Action, Command, Fetch, Host, Layout, Read, Route, Setup, Span, Toast, Variant,
    interact::{Event, Handled, LayerScope, OpenPanel},
    task::Tasks,
    v2::{Node, Place, Scroll, Source, Surface, Target, View},
};
use std::{cell::RefCell, collections::HashMap, rc::Rc};

const PANEL: &str = "switchboard.side_chat";
pub const COMMAND: &str = "switchboard.btw";
const INPUT: &str = "side-question";
const BODY: &str = "side-history";
const COPIED: &str = "switchboard.side_chat_copied";

struct Exchange {
    question: String,
    answer: String,
}

#[derive(Default)]
enum Progress {
    #[default]
    Ready,
    Asking(String),
    Closing,
    Failed(String),
}

#[derive(Default)]
struct Conversation {
    thread: Option<String>,
    turns: Vec<Exchange>,
    draft: String,
    progress: Progress,
}

impl Conversation {
    fn pending(&self) -> bool {
        matches!(self.progress, Progress::Asking(_) | Progress::Closing)
    }

    fn render(&self, view: &View<'_>, session: &str) -> Node {
        let panel = view.input.panel.unwrap_or_default();
        let width = usize::from(view.input.width.max(1));
        let grid = Grid {
            width,
            rows: usize::from(view.input.height),
            read: view.read,
        };
        let badge = if panel.fullscreen || panel.forced {
            "[full]"
        } else {
            "[split]"
        };
        let label = view
            .read
            .session(session)
            .and_then(|chat| chat.info.title)
            .filter(|title| !title.trim().is_empty())
            .map(|title| SanitizedText::sanitize(&title).as_str().to_owned())
            .or_else(|| SanitizedText::short_id(session))
            .unwrap_or_default();
        let heading = format!("Side chat  /btw  {label}  {badge}");
        let mut history = Vec::new();
        if self.turns.is_empty() && !self.pending() {
            history.push(line(
                "Ask about this session without interrupting its turn.",
            ));
        }
        for (index, turn) in self.turns.iter().enumerate() {
            if index > 0 {
                history.push(line(""));
            }
            history.push(line(format!("You: {}", turn.question)));
            history.push(Node::markdown(Source::Text(turn.answer.clone())));
        }
        match &self.progress {
            Progress::Asking(question) => {
                if !self.turns.is_empty() {
                    history.push(line(""));
                }
                history.push(line(format!("You: {question}")));
                history.push(Node::spinner("Thinking..."));
            }
            Progress::Closing => history.push(Node::spinner("Closing...")),
            Progress::Failed(message) => history.push(line(format!("Error: {message}"))),
            Progress::Ready => {}
        }
        let keys = if width >= 57 {
            "[Enter] Send · [Ctrl+Y] Copy · [Ctrl+N] New · [Esc] Close"
        } else {
            "Enter send · ^Y copy · ^N new · Esc close"
        };
        let heading = if heading.chars().count() <= width {
            heading
        } else {
            format!("Side chat /btw {badge}")
        };
        Node::column(vec![
            grid.row("side-title", &heading, true),
            Node::scroll(history)
                .follow()
                .scrollbar()
                .layout(Layout::default().grow())
                .with_id(BODY),
            Node::input(&self.draft)
                .placeholder("Ask a follow-up...")
                .with_id(INPUT),
            grid.row("side-keys", keys, false),
        ])
        .with_id(PANEL)
        .layout(Layout::default().grow())
    }
}

fn line(text: impl Into<String>) -> Node {
    Node::text([Span::new(text.into())])
}

#[derive(Clone)]
struct SidePanel {
    handle: PluginHandle,
    tasks: Tasks,
    chats: Rc<RefCell<HashMap<SessionRef, Conversation>>>,
}

fn encode_segment(id: &str) -> String {
    let mut segment = String::new();
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'~') {
            segment.push(char::from(byte));
        } else {
            segment.push_str(&format!("%{byte:02X}"));
        }
    }
    segment
}

impl SidePanel {
    fn target(&self, host: &dyn Read) -> Option<SessionRef> {
        let Route::Session { id } = host.route() else {
            return None;
        };
        let active = self.handle.state().snapshot().active?;
        (active.target.session_id == id
            && !id.contains(['/', '?', '#', '%'])
            && !matches!(id.as_str(), "" | "." | ".."))
        .then_some(active.target)
    }

    fn open(&self, host: &dyn Host, args: Option<&str>) -> Handled {
        let Some(target) = self.target(host) else {
            return Handled::Pass;
        };
        self.handle.state().begin_action();
        self.handle.state().reset_interrupt();
        host.open_panel(OpenPanel::new(PANEL).session(target.session_id.clone()));
        host.focus(INPUT);
        if let Some(question) = args.filter(|text| !text.trim().is_empty()) {
            self.send(host, target, Some(question.to_owned()), false);
        }
        Handled::Consume
    }

    fn send(
        &self,
        host: &dyn Host,
        target: SessionRef,
        question: Option<String>,
        from_draft: bool,
    ) {
        let mut fetch = Fetch::default();
        fetch.path = format!("/api/session/{}/side-chat", target.session_id);
        {
            let mut chats = self.chats.borrow_mut();
            let chat = chats.entry(target.clone()).or_default();
            if chat.pending() {
                if !from_draft && let Some(text) = question {
                    if chat.draft.is_empty() {
                        chat.draft = text;
                    }
                    drop(chats);
                    host.toast(Toast::new(
                        Variant::Info,
                        "Wait for the current side-chat reply before sending another",
                    ));
                }
                return;
            }
            if let Some(text) = &question {
                if text.trim().is_empty() {
                    return;
                }
                fetch.method = "POST".into();
                let mut fields = vec![("question", text.clone())];
                if let Some(id) = &chat.thread {
                    fields.push(("sideChatId", id.clone()))
                }
                fetch.body = Some(fields.into_iter().collect());
                if from_draft {
                    chat.draft.clear();
                }
                chat.progress = Progress::Asking(SanitizedText::sanitize(text).as_str().into());
            } else if let Some(id) = &chat.thread {
                fetch.method = "DELETE".into();
                fetch.path.push('/');
                fetch.path.push_str(&encode_segment(id));
                chat.progress = Progress::Closing;
            } else {
                *chat = Conversation::default();
                return;
            }
        }
        let panel = self.clone();
        self.tasks.spawn(host, move |cx| async move {
            let result = cx.fetch(fetch).await;
            {
                // A late reply belongs to the parent that submitted it, even after a tab switch.
                let mut chats = panel.chats.borrow_mut();
                let Some(chat) = chats.get_mut(&target) else {
                    return;
                };
                let mut error = "Command outcome unknown".to_owned();
                if question.is_none() {
                    // New always retires the local thread, even if the Router lost it.
                    chat.thread = None;
                    chat.turns.clear();
                }
                match result {
                    Ok(reply)
                        if question.is_none()
                            && reply.pointer("/data/closed").and_then(|v| v.as_bool())
                                == Some(true) =>
                    {
                        chat.progress = Progress::Ready;
                    }
                    Ok(reply) => {
                        if let (Some(question), Some(id), Some(answer)) = (
                            question.as_ref(),
                            reply.pointer("/data/sideChatId").and_then(|v| v.as_str()),
                            reply.pointer("/data/answer").and_then(|v| v.as_str()),
                        ) && !id.is_empty()
                            && chat.thread.as_deref().is_none_or(|previous| previous == id)
                        {
                            chat.thread = Some(id.into());
                            chat.turns.push(Exchange {
                                question: SanitizedText::sanitize(question).as_str().into(),
                                answer: SanitizedText::sanitize(answer).as_str().into(),
                            });
                            chat.progress = Progress::Ready;
                        }
                    }
                    Err(reason) => error = reason,
                }
                if chat.pending() {
                    if let Some(text) = question {
                        if chat.draft.is_empty() {
                            chat.draft = text;
                        }
                    } else {
                        error = format!("Previous side chat may still be open: {error}");
                    }
                    chat.progress = Progress::Failed(
                        SanitizedText::sanitize(&error)
                            .as_str()
                            .chars()
                            .take(240)
                            .collect(),
                    );
                }
            }
            panel.handle.state().refresh();
        });
    }

    fn handle_event(&self, host: &dyn Host, event: &Event) -> Handled {
        let Some(target) = self.target(host) else {
            return Handled::Pass;
        };
        match event {
            Event::Change { node, text, .. } if node == INPUT => {
                self.chats
                    .borrow_mut()
                    .entry(target)
                    .or_default()
                    .draft
                    .clone_from(text);
            }
            Event::Submit { node, text, .. } if node == INPUT => {
                self.send(host, target, Some(text.clone()), true)
            }
            Event::Key(key) => {
                let editing = host.focused().node.as_deref() == Some(INPUT);
                // A fullscreen layout after a store flush focuses the panel root.
                // Restore the editor in capture, before OpenTUI chooses the key target.
                if !editing && (key.text.is_some() || key.key == "enter") {
                    host.focus(INPUT);
                    return Handled::Pass;
                }
                let scroll = |verb| host.scroll(Target::node(PANEL, BODY), verb);
                match key.key.as_str() {
                    "escape" => {
                        self.handle.state().reset_interrupt();
                        host.close_panel(PANEL);
                    }
                    "tab" => host.focus(if editing { BODY } else { INPUT }),
                    "up" => scroll(Scroll::By { rows: -1 }),
                    "down" => scroll(Scroll::By { rows: 1 }),
                    "pageup" => scroll(Scroll::Page { percent: -100 }),
                    "pagedown" => scroll(Scroll::Page { percent: 100 }),
                    "ctrl+y" => {
                        if let Some(turn) = self
                            .chats
                            .borrow()
                            .get(&target)
                            .and_then(|chat| chat.turns.last())
                        {
                            host.copy(&turn.answer, Some(Action::command(COPIED)));
                        }
                    }
                    "ctrl+n" => {
                        self.send(host, target, None, false);
                        host.focus(INPUT);
                    }
                    _ => return Handled::Pass,
                }
            }
            _ => return Handled::Pass,
        }
        Handled::Consume
    }
}

pub fn register(setup: &mut Setup<'_>, handle: PluginHandle) {
    let panel = SidePanel {
        handle,
        tasks: setup.tasks(),
        chats: Rc::default(),
    };
    let entry = panel.clone();
    setup.command(
        Command::new(COMMAND)
            .title("Side chat (/btw)")
            .description(
                "Ask side questions in a docked split pane without interrupting the session",
            )
            .group("Session")
            .palette()
            .slash("btw")
            .arguments(),
        move |host, args| entry.open(host, args),
    );
    setup.command(Command::new(COPIED), |host, _| {
        host.toast(Toast::new(Variant::Info, "Copied"))
    });
    let view_panel = panel.clone();
    let mut controls = layer(
        LayerScope::Surface,
        &[
            "up", "down", "pageup", "pagedown", "tab", "escape", "ctrl+y", "ctrl+n",
        ],
    );
    controls.any = true;
    setup.surface(
        Surface::new(PANEL, Place::Panel(PANEL.into()), move |view| {
            let Some(target) = view_panel.target(view.read) else {
                return Node::column(vec![]).with_id(PANEL);
            };
            let mut chats = view_panel.chats.borrow_mut();
            chats
                .entry(target.clone())
                .or_default()
                .render(view, &target.session_id)
        })
        .layers(vec![controls])
        .on(move |host, event| panel.handle_event(host, event)),
    );
}
