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
mod navigation_actions;
mod plugin_binding;
mod plugin_state;
mod prompt_reason;
mod question_fields;
mod search_dialog_surface;
mod session_controls;
mod session_picker_surface;
mod tool_request_lines;

use opencode_plugin_abi::{Plugin, Setup};
pub use plugin_binding::{FileChips, PluginHandle, with_bound_state, with_file_chips};
pub use plugin_state::{
    ActiveSession, PluginAction, ScreenSnapshot, StopProgress, SwitchboardPluginState,
};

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
    navigation_actions::register(
        setup,
        handle.clone(),
        session_picker_surface::NAME,
        search_dialog_surface::NAME,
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
    interrupt_gesture::register(setup, handle.clone());
    session_controls::register(setup, handle);
    Ok(())
}
