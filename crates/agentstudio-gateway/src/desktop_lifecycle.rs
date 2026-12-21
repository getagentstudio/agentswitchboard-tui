use crate::remote::remote_cli_config::{
    RemoteLinkConfigError, RemoteLinkLaunch, read_remote_link_config,
};
use std::{io, path::Path};
use tokio::signal::unix::{Signal, SignalKind, signal};
pub(crate) trait ConfigSource {
    fn read(&self) -> Result<RemoteLinkLaunch, RemoteLinkConfigError>;
}
pub(crate) struct FileConfigSource<'a>(pub &'a Path);
impl ConfigSource for FileConfigSource<'_> {
    fn read(&self) -> Result<RemoteLinkLaunch, RemoteLinkConfigError> {
        read_remote_link_config(self.0)
    }
}
pub(crate) enum LifecycleEvent {
    Reload,
    Stop,
}
pub(crate) trait LifecycleSignal {
    async fn next(&mut self) -> LifecycleEvent;
}
pub(crate) struct UnixSignalLifecycle {
    hangup: Signal,
    terminate: Signal,
    interrupt: Signal,
}
impl UnixSignalLifecycle {
    pub(crate) fn install() -> io::Result<Self> {
        Ok(Self {
            hangup: signal(SignalKind::hangup())?,
            terminate: signal(SignalKind::terminate())?,
            interrupt: signal(SignalKind::interrupt())?,
        })
    }
}
impl LifecycleSignal for UnixSignalLifecycle {
    async fn next(&mut self) -> LifecycleEvent {
        tokio::select! {
            Some(()) = self.hangup.recv() => LifecycleEvent::Reload,
            _ = self.terminate.recv() => LifecycleEvent::Stop,
            _ = self.interrupt.recv() => LifecycleEvent::Stop,
        }
    }
}
