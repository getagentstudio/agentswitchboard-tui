//! Native Switchboard controls for the OpenCode plugin ABI.
//! Bind the handle while the host sets up its builtins. Registered callbacks
//! retain their own handle after that scope ends.
mod approval_dialog_surface;
mod approval_notices;
mod approval_visibility;
mod connection_notice;
mod dialog_layout;
mod driving_status_surface;
#[cfg(test)]
#[path = "surface_fixture_test.rs"]
mod fixture;
mod folder_dialog;
mod interrupt_gesture;
mod plugin_binding;
mod plugin_state;
mod question_fields;
mod search_dialog_surface;
mod session_controls;
mod session_picker_surface;
mod stop_confirmation;
mod tool_request_lines;

use opencode_plugin_abi::{Plugin, Setup};
pub use plugin_binding::{PluginHandle, with_bound_state};
pub use plugin_state::{ActiveSession, PluginAction, ScreenSnapshot, SwitchboardPluginState};

pub const PLUGIN_ID: &str = "switchboard.agstui";

pub fn plugin() -> Plugin {
    Plugin {
        id: PLUGIN_ID,
        setup,
    }
}

fn setup(setup: &mut Setup<'_>) -> Result<(), String> {
    use opencode_plugin_abi::interact::{Handled, LayerScope};
    let handle = plugin_binding::bound()?;
    handle.state().interaction().waker = setup.waker();
    session_picker_surface::register(setup, handle.clone());
    approval_dialog_surface::register(setup, handle.clone());
    approval_notices::register(setup, handle.clone());
    search_dialog_surface::register(setup, handle.clone());
    driving_status_surface::register(setup, handle.clone());
    let approvals = handle.clone();
    setup.layer(
        dialog_layout::layer(LayerScope::Global, &["f6", "f7", "f8", "ctrl+f", "/"]),
        move |host, event| {
            let name = match dialog_layout::key_name(event) {
                Some("f6") => session_picker_surface::NAME,
                Some("f7") => {
                    if let Some(message) = approvals.state().snapshot().send_block {
                        host.toast(opencode_plugin_abi::Toast::new(
                            opencode_plugin_abi::Variant::Info,
                            message,
                        ));
                        return Handled::Consume;
                    }
                    approval_dialog_surface::open_approvals(host, &approvals);
                    return Handled::Consume;
                }
                Some("f8") => {
                    driving_status_surface::reconnect_from_key(host, approvals.state());
                    return Handled::Consume;
                }
                Some("ctrl+f" | "/") => search_dialog_surface::NAME,
                _ => return Handled::Pass,
            };
            dialog_layout::open(host, name);
            Handled::Consume
        },
    );
    if let Some(paste) = handle.composer_paste.clone() {
        let mut layer = dialog_layout::layer(LayerScope::Composer, &[]);
        layer.paste = true;
        setup.layer(layer, move |host, event| match event {
            opencode_plugin_abi::interact::Event::Paste { text, .. } => paste(host, text),
            _ => Handled::Pass,
        });
    }
    folder_dialog::register(setup, handle.clone());
    stop_confirmation::register(setup, handle.clone());
    interrupt_gesture::register(setup, handle.clone());
    session_controls::register(setup, handle);
    Ok(())
}
