//! The same commands back slash completion and the visible touch targets.
use crate::{PluginAction, PluginHandle};
use opencode_plugin_abi::{
    Click, Command, Node, Placement, Render, Setup, Span, interact::Handled,
};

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
    let source = handle.clone();
    setup.command(
        Command::new(REMOVE)
            .title("Remove files")
            .slash("remove-files")
            .palette(),
        move |_, _| {
            let snapshot = source.state().snapshot();
            let Some(active) = snapshot.active.filter(|_| snapshot.can_remove_files) else {
                return Handled::Pass;
            };
            source
                .state()
                .send(PluginAction::RemoveFiles(active.target));
            Handled::Consume
        },
    );
    setup
        .host()
        .set_enabled(REMOVE, handle.state().snapshot().can_remove_files);
    let source = handle.clone();
    setup.on_wake(move |host| host.set_enabled(REMOVE, source.state().snapshot().can_remove_files));
    for slot in ["home.footer", "session.composer.top"] {
        let source = handle.clone();
        setup.slot(Placement::append(slot), move |_, _, _| {
            let snapshot = source.state().snapshot();
            let mut rows = vec![Node::row(vec![
                link("Chats", sessions),
                Node::text([Span::new("  ")]),
                link("Search", search),
            ])];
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
