use agstui_opencode_transport::{RelayError, SwitchboardTransport};
use std::sync::Arc;
use tokio::{runtime::Handle, task::JoinHandle};

/// After startup, the window outlives FD 3 so its draft can still be copied.
pub struct ShutdownGuard(JoinHandle<()>);
impl ShutdownGuard {
    pub fn monitor(
        runtime: &Handle,
        transport: Arc<SwitchboardTransport>,
        driver: impl Future<Output = Result<(), RelayError>> + Send + 'static,
    ) -> Self {
        Self(runtime.spawn(async move {
            let _closed = driver.await;
            transport.relay_closed();
        }))
    }
    pub fn stop(self, runtime: &Handle) -> Result<(), crate::StartupError> {
        self.0.abort();
        match runtime.block_on(self.0) {
            Ok(()) => Ok(()),
            Err(join) if join.is_cancelled() => Ok(()),
            Err(_) => Err(crate::StartupError::Relay),
        }
    }
}
