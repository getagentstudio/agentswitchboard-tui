use crate::SwitchboardPluginState;
use opencode_plugin_abi::{Host, interact::Handled};
use std::{cell::RefCell, sync::Arc};

type ComposerPaste = dyn Fn(&dyn Host, &str) -> Handled + Send + Sync;

#[derive(Clone)]
pub struct PluginHandle {
    state: Arc<SwitchboardPluginState>,
    pub(crate) composer_paste: Option<Arc<ComposerPaste>>,
}

impl PluginHandle {
    pub fn new(state: SwitchboardPluginState) -> Self {
        Self {
            state: Arc::new(state),
            composer_paste: None,
        }
    }
    #[must_use]
    pub fn with_composer_paste(
        mut self,
        paste: impl Fn(&dyn Host, &str) -> Handled + Send + Sync + 'static,
    ) -> Self {
        self.composer_paste = Some(Arc::new(paste));
        self
    }
    pub fn state(&self) -> &SwitchboardPluginState {
        &self.state
    }
}

#[derive(Clone)]
pub struct FileChips {
    pub(crate) has: std::rc::Rc<dyn Fn() -> bool>,
    pub(crate) remove: std::rc::Rc<dyn Fn() -> bool>,
}
impl FileChips {
    pub fn new(has: impl Fn() -> bool + 'static, remove: impl Fn() -> bool + 'static) -> Self {
        Self {
            has: std::rc::Rc::new(has),
            remove: std::rc::Rc::new(remove),
        }
    }
}
type Binding = (PluginHandle, FileChips, std::rc::Rc<dyn Fn() -> bool>);
thread_local! {
    static BOUND: RefCell<Option<Binding>> = const { RefCell::new(None) };
}

struct RestoreBinding(Option<Binding>);

impl Drop for RestoreBinding {
    fn drop(&mut self) {
        BOUND.replace(self.0.take());
    }
}

/// Scope only the synchronous setup call. Never hold a binding across an await.
pub fn with_bound_state<R>(handle: PluginHandle, setup: impl FnOnce() -> R) -> R {
    with_file_chips(handle, FileChips::new(|| false, || false), setup)
}
pub fn with_file_chips<R>(handle: PluginHandle, chips: FileChips, setup: impl FnOnce() -> R) -> R {
    with_shell_controls(handle, chips, || false, setup)
}

pub fn with_shell_controls<R>(
    handle: PluginHandle,
    chips: FileChips,
    form_active: impl Fn() -> bool + 'static,
    setup: impl FnOnce() -> R,
) -> R {
    let _restore =
        RestoreBinding(BOUND.replace(Some((handle, chips, std::rc::Rc::new(form_active)))));
    setup()
}

pub(crate) fn bound() -> Result<PluginHandle, String> {
    BOUND
        .with_borrow(|b| b.as_ref().map(|(handle, _, _)| handle.clone()))
        .ok_or_else(|| "switchboard plugin state not bound".into())
}

pub(crate) fn chips() -> Option<FileChips> {
    BOUND.with_borrow(|b| b.as_ref().map(|(_, chips, _)| chips.clone()))
}
pub(crate) fn form_active() -> std::rc::Rc<dyn Fn() -> bool> {
    BOUND.with_borrow(|b| {
        b.as_ref()
            .map(|(_, _, active)| active.clone())
            .unwrap_or_else(|| std::rc::Rc::new(|| false))
    })
}
#[cfg(test)]
#[path = "plugin_binding_test.rs"]
mod tests;
