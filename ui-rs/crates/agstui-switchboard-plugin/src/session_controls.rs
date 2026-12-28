use crate::{
    ActiveSession, PluginHandle,
    driving_status_surface::{
        claim_pull_back, confirmed_pulled_back, confirmed_pulled_back_without_text,
        insert_pull_back,
    },
    navigation_actions::tap,
};
use agentstudio_gateway_contract::observation_records::{QueuePauseReason, WaitingPromptSummary};
use agstui_projection::{SanitizedText, router_reason_words as words};
use opencode_plugin_abi::{
    Command, ComposerEdit, Fetch, Host, Node, Placement, Prompt, Render, Route, Select,
    SelectOption, Setup, Span, Toast, Variant, interact::Handled, task::Cx,
};

const WAITING: &str = "switchboard.waiting_prompts";
const SEND: &str = "switchboard.queue_send_now";
const DELETE: &str = "switchboard.queue_delete";
const PULL: &str = "switchboard.queue_pull_back";
const RESUME: &str = "switchboard.queue_resume";
const RENAME: &str = "switchboard.rename";
const FORK: &str = "switchboard.btw";
const REWIND: &str = "switchboard.rewind";
const REOPEN: &str = "switchboard.reopen";
const CLOSE: &str = "switchboard.close";
const ARCHIVE: &str = "switchboard.archive";
const COMMANDS: [(&str, &str); 11] = [
    (WAITING, "Waiting prompts"),
    (REOPEN, "Open chat again"),
    (REWIND, "Undo Switchboard message"),
    (SEND, "Send now"),
    (DELETE, "Delete queued prompt"),
    (PULL, "Take back"),
    (RESUME, "Resume queue"),
    (RENAME, "Rename Switchboard session"),
    (FORK, "Ask a question in a new chat (/btw)"),
    (CLOSE, "Close chat"),
    (ARCHIVE, "Archive chat"),
];

fn sendable(entry: &WaitingPromptSummary) -> bool {
    use agentstudio_gateway_contract::observation_records::WaitingPromptState as S;
    matches!(entry.state, S::Queued | S::Paused)
}
fn registered(name: &str) -> bool {
    use agstui_driving_core::client_capability::{Answer, Capability};
    name != FORK || matches!(Capability::SideChat.declaration(), Answer::Served(_))
}
fn enabled(active: &ActiveSession, name: &str) -> bool {
    match name {
        REOPEN => active.closed && !active.archived,
        CLOSE => !active.closed && !active.archived,
        RENAME | FORK | REWIND | ARCHIVE => registered(name) && !active.archived,
        WAITING => !active.waiting_prompts.is_empty() || active.unreadable_waiting.is_some(),
        SEND => active.waiting_prompts.iter().any(sendable),
        RESUME => {
            !active.waiting_prompts.is_empty()
                && matches!(
                    active.queue_paused,
                    Some(
                        QueuePauseReason::Restart
                            | QueuePauseReason::UserInterrupt
                            | QueuePauseReason::Unspecified
                    )
                )
        }
        _ => !active.waiting_prompts.is_empty(),
    }
}

fn command_states(active: Option<&ActiveSession>) -> [bool; COMMANDS.len()] {
    COMMANDS.map(|(name, _)| active.is_some_and(|session| enabled(session, name)))
}

fn update(host: &dyn Host, handle: &PluginHandle) -> [bool; COMMANDS.len()] {
    let states = command_states(handle.state().snapshot().active.as_ref());
    for ((name, _), available) in COMMANDS.into_iter().zip(states) {
        if registered(name) {
            host.set_enabled(name, available);
        }
    }
    states
}

fn preview(entry: &WaitingPromptSummary) -> String {
    let text = SanitizedText::sanitize(&entry.preview);
    let mut chars = text
        .as_str()
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c });
    let mut line = chars.by_ref().take(48).collect::<String>();
    if chars.next().is_some() {
        line.push('…')
    }
    format!("{}. {line}", entry.order)
}

fn reason(entry: &WaitingPromptSummary, paused: Option<QueuePauseReason>) -> Option<String> {
    entry
        .reason
        .as_deref()
        .map(words::queue_reason)
        .or_else(|| match paused {
            Some(QueuePauseReason::Restart) => Some(words::queue_reason("restarted")),
            Some(QueuePauseReason::UserInterrupt) => Some(words::queue_reason("stopped")),
            Some(QueuePauseReason::AuthorityUnavailable) => {
                Some(words::queue_reason("centralUnavailable"))
            }
            Some(QueuePauseReason::Unspecified) => Some("Queue paused".into()),
            None => None,
        })
}
fn common_reason(active: &ActiveSession) -> Option<String> {
    active
        .waiting_prompts
        .first()
        .and_then(|entry| reason(entry, active.queue_paused))
        .filter(|why| {
            active
                .waiting_prompts
                .iter()
                .all(|entry| reason(entry, active.queue_paused).as_ref() == Some(why))
        })
}
pub(crate) fn waiting_title(active: &ActiveSession) -> Option<String> {
    let count = active.waiting_prompts.len();
    if count == 0 {
        return active.unreadable_waiting.map(|n| match n.get() {
            1 => "1 waiting prompt can't be read".into(),
            n => format!("{n} waiting prompts can't be read"),
        });
    }
    Some(common_reason(active).map_or_else(
        || format!("{count} waiting"),
        |why| format!("{count} waiting · {why}"),
    ))
}
fn bar(active: &ActiveSession, width: u16) -> Render {
    if active.closed && !active.archived && !active.connection.relay_closed() {
        return Render::Show(Node::text([Span::new(
            "This chat is closed. Enter opens it again.",
        )
        .bold()]));
    }
    let count = active.waiting_prompts.len();
    let Some(title) = waiting_title(active) else {
        return Render::Hide;
    };
    let common = common_reason(active);
    let mut rows = vec![Node::text([Span::new(title).bold()]).on_click(tap(WAITING))];
    if count == 0 {
        return Render::Show(Node::column(rows));
    }
    for entry in active.waiting_prompts.iter().take(2) {
        let mut line = preview(entry);
        if common.is_none()
            && let Some(why) = reason(entry, active.queue_paused)
        {
            line.push_str(" · ");
            line.push_str(&why);
        }
        rows.push(Node::text([Span::new(line)]));
    }
    if count > 2 {
        rows.push(Node::text([Span::new(format!("{} more below", count - 2))]));
    }
    if let Some(more) = active.unreadable_waiting {
        rows.push(Node::text([Span::new(format!(
            "{more} more can't be read"
        ))]));
    }
    let actions = [
        (SEND, "Send now"),
        (PULL, "Take back"),
        (DELETE, "Delete"),
        (RESUME, "Resume"),
    ]
    .into_iter()
    .filter(|(name, _)| enabled(active, name))
    .map(|(name, label)| (label.len() + 2, name, label))
    .collect::<Vec<_>>();
    let needed = actions.iter().map(|(len, _, _)| len).sum::<usize>();
    let mut actions = actions
        .into_iter()
        .map(|(_, name, label)| {
            Node::text([Span::new(label).underline(), Span::new("  ")]).on_click(tap(name))
        })
        .collect::<Vec<_>>();
    if needed > usize::from(width) && actions.len() > 2 {
        let more = actions.split_off(2);
        rows.push(Node::row(actions));
        rows.push(Node::row(more));
    } else {
        rows.push(Node::row(actions));
    }
    Render::Show(Node::column(rows))
}

fn still_active(handle: &PluginHandle, active: &ActiveSession) -> bool {
    handle
        .state()
        .snapshot()
        .active
        .is_some_and(|a| a.target == active.target)
}

fn restore_pending_pull_backs(host: &dyn Host, handle: &PluginHandle) {
    let snapshot = handle.state().snapshot();
    let Some(active) = snapshot.active else {
        return;
    };
    for command in &active.commands {
        if snapshot.confirmed_returns.contains(&command.command_id) {
            continue;
        }
        if let Some((id, text)) = confirmed_pulled_back(command) {
            insert_pull_back(host, handle.state(), &active, id, text);
        } else if let Some(id) = confirmed_pulled_back_without_text(command)
            && claim_pull_back(handle.state(), id)
        {
            host.toast(Toast::new(Variant::Info, "Pulled back; text unavailable"));
        }
    }
}

async fn request(cx: &Cx, active: &ActiveSession, name: &str, title: &str) -> Option<Fetch> {
    let id = &active.target.session_id;
    if id.contains(['/', '?', '#', '%']) || matches!(id.as_str(), "." | "..") {
        cx.with(|host| host.toast(Toast::new(Variant::Error, "Invalid session path")));
        return None;
    }
    let mut fetch = Fetch::default();
    fetch.path = format!("/api/session/{id}");
    fetch.method = "PATCH".into();
    match name {
        REOPEN => {
            fetch.method = "POST".into();
            fetch.path.push_str("/reopen");
        }
        CLOSE => {
            fetch.method = "POST".into();
            fetch.path.push_str("/close");
        }
        ARCHIVE => {
            let choice = cx
                .select(
                    Select::ask(
                        "Archive this chat? It can't go on after that.",
                        vec![
                            SelectOption::new("Archive", "archive"),
                            SelectOption::new("Cancel", "cancel"),
                        ],
                    )
                    .filterless(),
                )
                .await?;
            if choice != "archive" {
                return None;
            }
            fetch.method = "POST".into();
            fetch.path.push_str("/archive");
        }
        RENAME => {
            let text = cx.prompt(Prompt::ask("New session title")).await?;
            fetch.body = Some([("title", text)].into_iter().collect());
        }
        REWIND => {
            fetch.method = "POST".into();
            fetch.path.push_str("/revert/stage");
        }

        _ => {
            let entries = &active.waiting_prompts;
            let entry = if entries.len() == 1 || name == RESUME {
                entries.first()?
            } else {
                let options = entries
                    .iter()
                    .filter(|e| name != SEND || sendable(e))
                    .map(|e| {
                        SelectOption::new(
                            reason(e, active.queue_paused).map_or_else(
                                || preview(e),
                                |why| format!("{} · {why}", preview(e)),
                            ),
                            e.entry_id.clone(),
                        )
                    })
                    .collect();
                let selected = cx.select(Select::ask(title, options)).await?;
                entries.iter().find(|e| e.entry_id == selected)?
            };
            if entry.entry_id.is_empty()
                || !entry
                    .entry_id
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() || c == '-')
            {
                cx.with(|host| {
                    host.toast(Toast::new(
                        Variant::Error,
                        "That queued prompt couldn't be read.",
                    ))
                });
                return None;
            }
            fetch
                .path
                .push_str(&format!("/inbox/{}:{}", entry.entry_id, entry.version));
            match name {
                DELETE => fetch.method = "DELETE".into(),
                SEND => fetch.body = Some([("action", "send_now")].into_iter().collect()),
                PULL => fetch.body = Some([("action", "pull_back")].into_iter().collect()),
                RESUME => fetch.body = Some([("action", "resume")].into_iter().collect()),
                _ => return None,
            }
        }
    }
    Some(fetch)
}

async fn choose_waiting(cx: &Cx, active: &mut ActiveSession) -> Option<&'static str> {
    let mut options = active
        .waiting_prompts
        .iter()
        .map(|entry| {
            let line = reason(entry, active.queue_paused).map_or_else(
                || preview(entry),
                |why| format!("{} · {why}", preview(entry)),
            );
            SelectOption::new(line, entry.entry_id.clone())
        })
        .collect::<Vec<_>>();
    if enabled(active, RESUME) {
        options.push(SelectOption::new("Resume all", RESUME));
    }
    if let Some(more) = active.unreadable_waiting {
        options.push(SelectOption::new(format!("{more} can't be read"), ""));
    }
    let id = cx.select(Select::ask("Waiting prompts", options)).await?;
    if id == RESUME {
        return Some(RESUME);
    }
    active.waiting_prompts.retain(|e| e.entry_id == id);
    let Some(entry) = active.waiting_prompts.first() else {
        cx.with(|host| {
            host.toast(Toast::new(
                Variant::Info,
                "That queued prompt couldn't be read.",
            ))
        });
        return None;
    };
    let mut actions = vec![
        SelectOption::new("Take back", PULL),
        SelectOption::new("Delete", DELETE),
    ];
    if sendable(entry) {
        actions.insert(0, SelectOption::new("Send now", SEND));
    }
    match cx
        .select(Select::ask(preview(entry), actions).filterless())
        .await?
        .as_str()
    {
        SEND => Some(SEND),
        PULL => Some(PULL),
        DELETE => Some(DELETE),
        _ => None,
    }
}
fn open_question(source: &PluginHandle, active: ActiveSession, question: String) -> bool {
    if !source
        .state()
        .interaction()
        .questions
        .insert(active.target.clone())
    {
        return false;
    }
    source.state().send(crate::PluginAction::OpenQuestion {
        parent: active.target,
        question,
    });
    true
}
pub fn register(setup: &mut Setup<'_>, handle: PluginHandle) {
    const PARENT: &str = "switchboard.open_source";
    let source = handle.clone();
    setup.command(
        Command::new(PARENT)
            .title("Open source chat")
            .group("Session")
            .palette(),
        move |_, _| {
            if let Some(parent) = source.state().snapshot().fork_parent {
                source.state().send(crate::PluginAction::Focus(parent));
                return Handled::Consume;
            }
            Handled::Pass
        },
    );
    setup
        .host()
        .set_enabled(PARENT, handle.state().snapshot().fork_parent.is_some());
    let source = handle.clone();
    setup.on_wake(move |host| {
        host.set_enabled(PARENT, source.state().snapshot().fork_parent.is_some())
    });
    // The queue and closed notice also promise working keyboard and palette actions.
    let published = std::rc::Rc::new(std::cell::Cell::new([false; COMMANDS.len()]));
    let visible = published.clone();
    let source = handle.clone();
    setup.slot(
        Placement::append("session.composer.top"),
        move |read, input, _| {
            let Some(active) = source.state().snapshot().active.filter(|a| {
                input
                    .session_id
                    .as_ref()
                    .is_none_or(|id| id == &a.target.session_id)
            }) else {
                return Render::Hide;
            };
            if visible.get() != command_states(Some(&active)) {
                return Render::Hide;
            }
            let width = if input.width == 0 {
                read.info().size.0.saturating_sub(4)
            } else {
                input.width
            };
            bar(&active, width)
        },
    );
    setup.sized(Placement::append("session.composer.top"));
    let tasks = setup.tasks();
    for (name, title) in COMMANDS {
        if !registered(name) {
            continue;
        }
        let tasks = tasks.clone();
        let source = handle.clone();
        let command = Command::new(name).title(title).group("Session").palette();
        let command = match name {
            WAITING => command.slash("waiting"),
            FORK => command.slash("btw").arguments(),
            CLOSE => command.slash("close"),
            ARCHIVE => command.slash("archive"),
            _ => command,
        };
        let run = move |host: &dyn Host, args: Option<&str>| {
            let question = args.unwrap_or_default().trim().to_owned();
            if name == FORK && question.is_empty() {
                host.toast(Toast::new(Variant::Info, "Write your question after /btw."));
                return Handled::Consume;
            }
            let Some(active) = source
                .state()
                .snapshot()
                .active
                .filter(|a| enabled(a, name))
            else {
                return Handled::Pass;
            };
            source.state().begin_action();
            source.state().reset_interrupt();
            if name == FORK {
                if !open_question(&source, active, question) {
                    host.toast(Toast::new(
                        Variant::Info,
                        "The previous question is still opening.",
                    ));
                    return Handled::Consume;
                }
                return Handled::Consume;
            }
            let source = source.clone();
            tasks.spawn(host, move |cx| async move {
                let mut active = active;
                let name = if name == WAITING {
                    let Some(choice) = choose_waiting(&cx, &mut active).await else {
                        return;
                    };
                    choice
                } else {
                    name
                };
                let fetch = request(&cx, &active, name, title).await;
                let Some(fetch) = fetch else { return };
                if !still_active(&source, &active) {
                    cx.with(|host| {
                        if matches!(host.route(), Route::Session{id} if id == active.target.session_id) {
                            host.toast(Toast::new(Variant::Error, "The chat changed. Try again."));
                        }
                    });
                    return;
                }
                let reply = cx.fetch(fetch).await;
                if !still_active(&source, &active) {
                    cx.with(|host| {
                        if matches!(host.route(), Route::Session{id} if id == active.target.session_id) {
                            host.toast(Toast::new(Variant::Info, "The result is unknown. Check this chat."));
                        }
                    });
                    return;
                }
                cx.with(|host| match reply {
                    Err(error) => {
                        let reason = &words::request_reason(&error);
                        host.toast(Toast::new(
                            Variant::Error,
                            SanitizedText::sanitize(reason).as_str(),
                        ))
                    }
                    Ok(value)
                        if name == REOPEN
                            && value.pointer("/data/reopened").is_some_and(|v| v == true) =>
                    {
                        host.toast(Toast::new(Variant::Info, "Chat reopened"))
                    }
                    Ok(value)
                        if name == CLOSE
                            && value.pointer("/data/closed").and_then(|v| v.as_bool())
                                == Some(true) =>
                    {
                        host.toast(Toast::new(Variant::Info, "Session closed (reloadable)"));
                    }
                    Ok(value)
                        if name == ARCHIVE
                            && value.pointer("/data/archived").and_then(|v| v.as_bool())
                                == Some(true) =>
                    {
                        source.state().send(crate::PluginAction::RefreshSessions);
                        if !host.edit_tab(opencode_plugin_abi::TabEdit::Close {
                            session: Some(active.target.session_id.clone()),
                        }) {
                            host.navigate(Route::Home);
                        }
                        host.toast(Toast::new(Variant::Info, "Archived."));
                    }
                    Ok(_) if matches!(name, CLOSE | ARCHIVE | REOPEN) => {
                        host.toast(Toast::new(Variant::Error, "Command not confirmed"))
                    }
                    Ok(value) if name == PULL => {
                        let command_id = value.pointer("/data/command_id").and_then(|s| s.as_str());
                        if let Some(text) = value.pointer("/data/text").and_then(|s| s.as_str()) {
                            if let Some(id) = command_id {
                                insert_pull_back(host, source.state(), &active, id, text);
                            } else {
                                host.edit_composer(ComposerEdit::Insert { text: text.into() });
                            }
                        }
                    }
                    Ok(_) => {}
                });
            });
            Handled::Consume
        };
        if matches!(name, WAITING | SEND | PULL | DELETE | RESUME) {
            crate::navigation_actions::register_action(setup, command, run);
        } else {
            setup.command(command, run);
        }
    }
    // Keep undo on the Router's non-mutating rewind refusal.
    let mut layer =
        crate::dialog_layout::layer(opencode_plugin_abi::interact::LayerScope::Global, &[]);
    layer
        .keys
        .push(opencode_plugin_abi::interact::Bind::command(
            "session.undo",
            REWIND,
        ));
    let undo = handle.clone();
    setup.layer(layer, move |host, _| {
        if let Route::Session { id } = host.route()
            && undo
                .state()
                .snapshot()
                .active
                .is_some_and(|a| a.target.session_id == id)
        {
            host.dispatch(REWIND, None);
            Handled::Consume
        } else {
            Handled::Pass
        }
    });
    published.set(update(setup.host(), &handle));
    setup.on_wake(move |host| {
        published.set(update(host, &handle));
        restore_pending_pull_backs(host, &handle);
    });
}

#[cfg(test)]
#[path = "session_controls_test.rs"]
mod tests;
