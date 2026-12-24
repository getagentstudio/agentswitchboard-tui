use crate::remote::remote_cli_config::{
    RemoteLinkConfigError, RemoteLinkLaunch, read_remote_link_config,
};
use std::{error::Error, io, path::Path};
use tokio::signal::unix::{Signal, SignalKind, signal};

/// Why the launch settings could not be read again. The gateway keeps serving as it was.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LaunchReadError {
    #[error(transparent)]
    Config(#[from] RemoteLinkConfigError),
    /// The Router's answer, refused by whoever asked for it.
    #[error(transparent)]
    Enrollment(Box<dyn Error + Send + Sync>),
}

/// Where a reload reads the launch settings from. A read may wait, and may be dropped.
pub(crate) trait ConfigSource {
    async fn read(&self) -> Result<RemoteLinkLaunch, LaunchReadError>;
}
pub(crate) struct FileConfigSource<'a>(pub &'a Path);
impl ConfigSource for FileConfigSource<'_> {
    async fn read(&self) -> Result<RemoteLinkLaunch, LaunchReadError> {
        Ok(read_remote_link_config(self.0)?)
    }
}

pub enum LifecycleEvent {
    Reload,
    Stats,
    Stop,
}
/// The process entry point supplies reload, diagnostic and stop requests.
pub trait LifecycleSignal {
    /// The next event. Dropping the wait loses none.
    fn next(&mut self) -> impl Future<Output = LifecycleEvent>;
}
pub struct UnixSignalLifecycle {
    hangup: Signal,
    stats: Signal,
    terminate: Signal,
    interrupt: Signal,
}
impl UnixSignalLifecycle {
    pub fn install() -> io::Result<Self> {
        Ok(Self {
            hangup: signal(SignalKind::hangup())?,
            stats: signal(SignalKind::user_defined2())?,
            terminate: signal(SignalKind::terminate())?,
            interrupt: signal(SignalKind::interrupt())?,
        })
    }
}
impl LifecycleSignal for UnixSignalLifecycle {
    async fn next(&mut self) -> LifecycleEvent {
        tokio::select! {
            Some(()) = self.hangup.recv() => LifecycleEvent::Reload,
            Some(()) = self.stats.recv() => LifecycleEvent::Stats,
            _ = self.terminate.recv() => LifecycleEvent::Stop,
            _ = self.interrupt.recv() => LifecycleEvent::Stop,
        }
    }
}
