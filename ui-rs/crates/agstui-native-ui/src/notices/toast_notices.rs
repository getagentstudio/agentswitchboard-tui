//! Publish native shell notices through the host's toast queue.
use opencode_tui::Tui;
use opencode_tui_ui::toast::{ToastOptions, Variant};

pub(crate) fn show_info(ui: &Tui, message: impl Into<String>) {
    show_with_options(ui, ToastOptions::new(Variant::Info, message));
}

pub(crate) fn show_success(ui: &Tui, message: impl Into<String>) {
    show_with_options(ui, ToastOptions::new(Variant::Success, message));
}

pub(crate) fn show_warning(ui: &Tui, message: impl Into<String>) {
    show_with_options(ui, ToastOptions::new(Variant::Warning, message));
}

pub(crate) fn show_error(ui: &Tui, message: impl Into<String>) {
    show_with_options(ui, ToastOptions::new(Variant::Error, message));
}

pub(crate) fn show_with_options(ui: &Tui, options: ToastOptions) {
    ui.toasts.show(options);
}

pub(crate) fn dismiss(ui: &Tui) {
    ui.toasts.dismiss();
}

pub(crate) fn show_plugin_info(host: &dyn opencode_plugin::abi::Host, message: String) {
    use opencode_plugin::abi::{Toast, Variant};
    host.toast(Toast::new(Variant::Info, message));
}
