//! The same commands back slash completion and the visible touch targets.
use crate::{PluginAction, PluginHandle};
use opencode_plugin_abi::{
    Click, Command, Node, Placement, Render, Setup, Span, interact::Handled,
};

fn tap_name(name: &str) -> String {
    format!("{name}.tap")
}

pub(super) fn tap(name: &str) -> Click {
    Click::command(tap_name(name))
}

/// A paint can see a new snapshot before the host processes its wake.
/// Only the palette command is gated by set_enabled.
pub(super) fn register_action(
    setup: &mut Setup<'_>,
    command: Command,
    run: impl Fn(&dyn opencode_plugin_abi::Host, Option<&str>) -> Handled + 'static,
) {
    let tap = Command::new(tap_name(&command.name));
    let shared = std::rc::Rc::new(run);
    let live = shared.clone();
    setup.command(command, move |host, args| shared(host, args));
    setup.command(tap, move |host, _| {
        if matches!(live(host, None), Handled::Pass) {
            host.toast(opencode_plugin_abi::Toast::new(
                opencode_plugin_abi::Variant::Info,
                "That action is no longer available.",
            ));
        }
        Handled::Consume
    });
}

const REMOVE: &str = "switchboard.remove_files";

fn link(label: &str, name: &str) -> Node {
    Node::text([Span::new(label).underline()]).on_click(Click::command(name))
}

pub(super) fn with_removal(label: Node, width: u16, cells: u32) -> Node {
    let remove = link("Remove files", REMOVE);
    if cells.saturating_add(14) <= u32::from(width) {
        Node::row(vec![label, Node::text([Span::new("  ")]), remove])
    } else {
        Node::column(vec![label, remove])
    }
}

pub(super) fn register(
    setup: &mut Setup<'_>,
    handle: PluginHandle,
    sessions: &'static str,
    search: &'static str,
) {
    let chips = crate::plugin_binding::chips();
    let editor = chips.clone();
    let source = handle.clone();
    setup.command(
        Command::new(REMOVE)
            .title("Remove files")
            .slash("remove-files")
            .palette(),
        move |host, _| {
            let snapshot = source.state().snapshot();
            if snapshot.file_line.is_some() && !snapshot.can_remove_files {
                host.toast(opencode_plugin_abi::Toast::new(
                    opencode_plugin_abi::Variant::Info,
                    "Wait for the upload to finish.",
                ));
                return Handled::Consume;
            }
            let removed = editor.as_ref().is_some_and(|c| (c.remove)());
            if let Some(active) = snapshot.active.filter(|_| snapshot.can_remove_files) {
                source
                    .state()
                    .send(PluginAction::RemoveFiles(active.target));
            } else if !removed {
                host.toast(opencode_plugin_abi::Toast::new(
                    opencode_plugin_abi::Variant::Info,
                    "No files are attached to this prompt.",
                ));
            }
            source.state().refresh();
            Handled::Consume
        },
    );
    for slot in ["home.footer", "session.composer.top"] {
        let source = handle.clone();
        let chips = chips.clone();
        setup.slot(Placement::append(slot), move |_, _, _| {
            let snapshot = source.state().snapshot();
            let mut rows = vec![Node::row(vec![
                link("Chats", sessions),
                Node::text([Span::new("  ")]),
                link("Search", search),
            ])];
            if snapshot.file_line.is_none() && chips.as_ref().is_some_and(|c| (c.has)()) {
                rows.push(link("Remove files", REMOVE));
            }
            if let Some(line) = snapshot.waiting_line() {
                rows.push(link(&line, sessions));
            }
            if slot == "home.footer"
                && snapshot.start_location.as_deref() != Some("Choose a folder")
            {
                rows.push(link("Choose folder", "switchboard.folder"));
            }
            Render::Show(Node::column(rows))
        });
    }
}

impl crate::SwitchboardPluginState {
    /// Labels containing live data are searchable alongside the stable command title.
    pub fn navigation_labels(&self) -> [(&'static str, Option<String>); 4] {
        let screen = self.snapshot();
        [
            ("switchboard.sessions", screen.waiting_line()),
            (
                "switchboard.waiting_prompts",
                screen
                    .active
                    .as_ref()
                    .and_then(crate::session_controls::waiting_title),
            ),
            (
                "switchboard.folder",
                screen.start_location.map_or_else(
                    || Some("Choose folder".into()),
                    |location| Some(format!("Choose folder · {location}")),
                ),
            ),
            (
                "switchboard.approvals",
                screen
                    .active
                    .as_ref()
                    .and_then(|a| a.approvals.as_ref())
                    .filter(|slot| {
                        matches!(
                            slot.state,
                            agstui_driving_core::ApprovalListState::Unavailable { .. }
                        )
                    })
                    .map(|_| "Requests not readable".into()),
            ),
        ]
    }
}
