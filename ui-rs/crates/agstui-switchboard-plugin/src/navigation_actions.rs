//! The same commands back slash completion and the visible touch targets.
use crate::{PluginAction, PluginHandle};
use opencode_plugin_abi::{Click, Command, Setup, interact::Handled};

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

pub(super) fn register(setup: &mut Setup<'_>, handle: PluginHandle) {
    let editor = crate::plugin_binding::chips();
    let source = handle;
    setup.command(
        Command::new(REMOVE)
            .title("Remove attachments")
            .slash("remove-attachments")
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
            let removed = editor.as_ref().is_some_and(|c| (c.has)() && (c.remove)());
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
