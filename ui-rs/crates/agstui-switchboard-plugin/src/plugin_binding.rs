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

thread_local! {
    static BOUND: RefCell<Option<PluginHandle>> = const { RefCell::new(None) };
}

struct RestoreBinding(Option<PluginHandle>);

impl Drop for RestoreBinding {
    fn drop(&mut self) {
        BOUND.replace(self.0.take());
    }
}

/// Scope only the synchronous setup call. Never hold a binding across an await.
pub fn with_bound_state<R>(handle: PluginHandle, setup: impl FnOnce() -> R) -> R {
    let _restore = RestoreBinding(BOUND.replace(Some(handle)));
    setup()
}

pub(crate) fn bound() -> Result<PluginHandle, String> {
    BOUND
        .with_borrow(Clone::clone)
        .ok_or_else(|| "switchboard plugin state not bound".into())
}

#[cfg(test)]
#[path = "plugin_binding_test.rs"]
mod tests;
