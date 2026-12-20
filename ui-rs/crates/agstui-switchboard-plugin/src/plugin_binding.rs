use crate::SwitchboardPluginState;
use std::{cell::RefCell, sync::Arc};

#[derive(Clone)]
pub struct PluginHandle(pub(crate) Arc<SwitchboardPluginState>);

impl PluginHandle {
    pub fn new(state: SwitchboardPluginState) -> Self {
        Self(Arc::new(state))
    }
    pub fn state(&self) -> &SwitchboardPluginState {
        &self.0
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
