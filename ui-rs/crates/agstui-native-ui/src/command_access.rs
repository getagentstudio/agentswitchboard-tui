//! Read names and aliases from OpenCode. Admission is by registered command ID.
use agstui_opencode_transport::{Answer, Capability};
use opencode_tui::Tui;
use opencode_tui_ui::keymap::TuiCommand;
use opentui::keymap::{Command, CommandQuery, Condition, Layer, Visibility};

pub(super) fn capability(id: &str) -> Option<Capability> {
    use Capability as C;
    let id = id
        .strip_suffix(".tap")
        .filter(|name| name.starts_with("switchboard."))
        .unwrap_or(id);
    Some(match id {
        "usage.show" | "stats.open" => C::Usage,
        "mcp.list" => C::ToolServers,
        "diff.open" => C::Diff,
        "session.export" => C::Export,
        "session.move" | "session.cd" => C::Worktrees,
        "automations.list" => C::Automations,
        "provider.connect" => C::ProviderConnection,
        "server.pair" => C::Pairing,
        "server.web" | "web.open" => C::Web,
        "location.reload" => C::Reload,
        "session.undo" | "session.redo" | "switchboard.rewind" => C::Rewind,
        "switchboard.btw" | "switchboard.side_chat" => C::SideChat,
        "opencode.plugins.internal" | "opencode.plugins.update" | "opencode.plugins.check" => {
            C::PluginManagement
        }
        "open.menu" => C::Projects,
        "session.list"
        | "session.find"
        | "switchboard.sessions"
        | "switchboard.search"
        | "switchboard.jump_latest"
        | "switchboard.reconnect" => C::SessionDirectory,
        "switchboard.approvals" => C::Requests,
        "switchboard.folder" => C::FolderSelection,
        "prompt.editor" => C::Editor,
        "plugins.list" => C::PluginList,
        "model.list" | "agent.list" | "variant.list" | "prompt.skills" => C::AgentCatalog,
        "session.fork"
        | "session.rename"
        | "session.compact"
        | "switchboard.account"
        | "switchboard.waiting_prompts"
        | "switchboard.archive"
        | "switchboard.close"
        | "switchboard.interrupt"
        | "switchboard.check_status"
        | "switchboard.open_source"
        | "switchboard.queue_delete"
        | "switchboard.queue_pull_back"
        | "switchboard.queue_resume"
        | "switchboard.queue_send_now"
        | "switchboard.rename"
        | "switchboard.reopen"
        | "switchboard.restore_composer" => C::SessionCommands,
        "prompt.autocomplete.destructive"
        | "prompt.goal.clear"
        | "prompt.goal.pause"
        | "prompt.goal.resume"
        | "prompt.goal.show"
        | "session.compaction.toggle"
        | "session.group.collapse"
        | "session.tabs.toggle"
        | "app.exit"
        | "help.show"
        | "messages.copy"
        | "opencode.debug"
        | "opencode.settings"
        | "opencode.status"
        | "session.clear"
        | "session.new"
        | "session.timeline"
        | "theme.switch"
        | "switchboard.remove_files"
        | "switchboard.start.choose"
        | "workspace.directory"
        | "sidebar.footer.dismiss"
        | "sidebar.mcp.fold"
        | "sidebar.todo.fold"
        | "opencode.plugins.asked"
        | "opencode.plugins.back"
        | "opencode.plugins.error"
        | "opencode.diffs.help"
        | "opencode.diffs.leave"
        | "opencode.diffs.pick_base"
        | "opencode.diffs.pick_source"
        | "opencode.diffs.preview"
        | "opencode.diffs.query_base"
        | "opencode.diffs.source" => C::LocalUi,
        name if name.starts_with("switchboard.agstui.task.") => C::LocalUi,
        "agent.cycle"
        | "agent.cycle.reverse"
        | "variant.cycle"
        | "model.cycle_favorite"
        | "model.cycle_favorite_reverse"
        | "model.cycle_recent"
        | "model.cycle_recent_reverse" => C::AgentCatalog,
        "prompt.queue" | "prompt.submit" | "session.interrupt" | "session.queued_prompts" => {
            C::SessionCommands
        }
        "session.child.first"
        | "session.child.next"
        | "session.child.previous"
        | "session.parent" => C::SessionDirectory,
        "app.console"
        | "app.debug"
        | "app.toggle.animations"
        | "app.toggle.diffwrap"
        | "app.toggle.file_context"
        | "app.toggle.paste_summary"
        | "command.palette.show"
        | "docs.open"
        | "pane.focus.left"
        | "pane.focus.right"
        | "prompt.autocomplete.complete"
        | "prompt.autocomplete.hide"
        | "prompt.autocomplete.next"
        | "prompt.autocomplete.prev"
        | "prompt.autocomplete.select"
        | "prompt.clear"
        | "prompt.editor_context.clear"
        | "prompt.history.next"
        | "prompt.history.previous"
        | "prompt.images.view"
        | "prompt.paste"
        | "prompt.stash"
        | "prompt.stash.list"
        | "prompt.stash.pop"
        | "session.background"
        | "session.copy"
        | "session.copy.id"
        | "session.first"
        | "session.half.page.down"
        | "session.half.page.up"
        | "session.last"
        | "session.line.down"
        | "session.line.up"
        | "session.media.view"
        | "session.message.next"
        | "session.message.previous"
        | "session.message.user.next"
        | "session.message.user.previous"
        | "session.messages_last_user"
        | "session.page.down"
        | "session.page.up"
        | "session.sidebar.toggle"
        | "session.tab.close"
        | "session.tab.next"
        | "session.tab.next_unread"
        | "session.tab.previous"
        | "session.tab.previous_unread"
        | "session.tab.reopen"
        | "session.toggle.exploration_grouping"
        | "session.toggle.scrollbar"
        | "session.toggle.thinking"
        | "session.verbosity.cycle"
        | "terminal.suspend"
        | "terminal.title.toggle" => C::LocalUi,
        name if ["session.tab.select.", "session.quick_switch."]
            .iter()
            .any(|prefix| {
                name.strip_prefix(prefix)
                    .is_some_and(|n| n.parse::<u8>().is_ok())
            }) =>
        {
            C::LocalUi
        }
        _ => return None,
    })
}

pub(super) fn reserved_at_home(ui: &Tui, name: &str) -> bool {
    if matches!(name, "btw" | "side")
        && matches!(Capability::SideChat.declaration(), Answer::NotServed(_))
    {
        return true;
    }
    ui.keymap
        .keymap()
        .commands(&CommandQuery::visibility(Visibility::Registered))
        .iter()
        .any(|entry| {
            matches!(
                capability(&entry.name)
                    .unwrap_or(Capability::Unknown)
                    .declaration(),
                Answer::NotServed(_)
            ) && entry
                .data_as::<TuiCommand>()
                .and_then(|cmd| cmd.slash.as_ref())
                .is_some_and(|s| s.name == name || s.aliases.iter().any(|alias| alias == name))
        })
}

pub(super) fn local_words(ui: &Tui) -> std::collections::BTreeSet<String> {
    let mut words = std::collections::BTreeSet::new();
    for entry in ui
        .keymap
        .keymap()
        .commands(&CommandQuery::visibility(Visibility::Registered))
    {
        if !capability(&entry.name).is_some_and(|c| matches!(c.declaration(), Answer::Served(_))) {
            continue;
        }
        if let Some(slash) = entry
            .data_as::<TuiCommand>()
            .and_then(|cmd| cmd.slash.as_ref())
        {
            words.insert(slash.name.clone());
            words.extend(slash.aliases.iter().cloned());
        }
    }
    words
}

pub(super) fn restrict(
    ui: &Tui,
    source: &std::sync::Arc<agstui_opencode_transport::SwitchboardTransport>,
    mut layer: Layer<u32>,
) -> Layer<u32> {
    let map = ui.keymap.keymap();
    let mut seen = std::collections::HashSet::new();
    for entry in map.commands(&CommandQuery::visibility(Visibility::Registered)) {
        let cap = match capability(&entry.name) {
            Some(c) => c,
            None if entry
                .data_as::<TuiCommand>()
                .is_some_and(|cmd| cmd.slash.is_some()) =>
            {
                Capability::Unknown
            }
            None => continue,
        };
        let Answer::NotServed(_) = cap.declaration() else {
            continue;
        };
        let Some(mut data) = entry.data_as::<TuiCommand>().cloned() else {
            continue;
        };
        if !seen.insert(entry.name.clone()) {
            continue;
        }
        data.slash = None;
        data.palette = Condition::Never;
        data.suggested = Condition::Never;
        data.title = None;
        let window = ui.weak();
        let source = source.clone();
        let hidden = Command::new(entry.name.clone(), move |_| {
            if let Some(ui) = window.upgrade() {
                if cap == Capability::SideChat
                    && let opencode_tui::Route::Session { id } = &*ui.route()
                    && let Some(reason) = source.send_block(id.as_str())
                {
                    crate::toast_notices::show_error(&ui, reason);
                    return;
                }
                crate::toast_notices::show_error(
                    &ui,
                    match cap {
                        Capability::Rewind => {
                            "Rewind is unavailable. Your files and history are unchanged."
                        }
                        Capability::PluginManagement => "Plugin management is disabled.",
                        _ => "This action is unavailable.",
                    },
                );
            }
        })
        .data(data);
        layer = layer.command(hidden);
    }
    layer
}
