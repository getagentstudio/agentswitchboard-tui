use agstui_opencode_transport::RelayError;
use opentui::app::{AppProxy, ProxyError};
use tokio::{runtime::Handle, task::JoinHandle};

enum DisconnectReason {
    Closed,
    Failed,
}
pub struct ShutdownGuard(JoinHandle<DisconnectReason>);
impl ShutdownGuard {
    pub fn monitor(
        runtime: &Handle,
        proxy: AppProxy,
        driver: impl Future<Output = Result<(), RelayError>> + Send + 'static,
    ) -> Self {
        Self(runtime.spawn(async move {
            let reason = match driver.await {
                Ok(()) => DisconnectReason::Closed,
                Err(_) => DisconnectReason::Failed,
            };
            while matches!(proxy.quit(), Err(ProxyError::Full)) {
                tokio::task::yield_now().await;
            }
            reason
        }))
    }
    pub fn disconnected(&self) -> bool {
        self.0.is_finished()
    }
    pub fn stop(self, runtime: &Handle) -> Result<(), crate::StartupError> {
        self.0.abort();
        match runtime.block_on(self.0) {
            Err(join) if join.is_cancelled() => Ok(()),
            Ok(DisconnectReason::Failed | DisconnectReason::Closed) | Err(_) => {
                Err(crate::StartupError::Relay)
            }
        }
    }
}
