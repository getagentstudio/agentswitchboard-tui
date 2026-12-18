use crate::{
    BrokerRole,
    cdhash_manifest::{CdhashManifest, TEAM},
};
use rustix::{
    fs::{AtFlags, CWD, FileType, Mode, OFlags, fstat, openat, statat},
    process::geteuid,
};
use std::{
    io,
    os::fd::AsFd,
    path::{Component, Path, PathBuf},
    sync::Arc,
};
use tokio::net::UnixStream;

pub struct BrokerSocketPaths {
    pub mint: PathBuf,
    pub broker: PathBuf,
    pub mcp_session: PathBuf,
}
impl BrokerSocketPaths {
    fn under(root: &Path) -> Self {
        Self {
            mint: root.join("mint.sock"),
            broker: root.join("broker.sock"),
            mcp_session: root.join("mcp-session.sock"),
        }
    }
    #[cfg(any(test, feature = "fixture-broker"))]
    pub fn fixture(root: &Path) -> io::Result<Self> {
        private_parent(root)?;
        Ok(Self::under(root))
    }
}
pub fn broker_socket_paths() -> io::Result<BrokerSocketPaths> {
    let home = local_peer_auth::current_user_home().map_err(|_| denied())?;
    let root = home.join(".codex-router").join(if cfg!(debug_assertions) {
        "broker-debug"
    } else {
        "broker"
    });
    private_parent(&root)?;
    Ok(BrokerSocketPaths::under(&root))
}
fn denied() -> io::Error {
    io::Error::from(io::ErrorKind::PermissionDenied)
}
fn private_parent(path: &Path) -> io::Result<std::os::fd::OwnedFd> {
    if !path.is_absolute() {
        return Err(denied());
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut dir = openat(CWD, "/", flags, Mode::empty())?;
    let mut components = path.components().skip(1).peekable();
    if components.peek().is_none() {
        return Err(denied());
    }
    let mut private = false;
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err(denied());
        };
        dir = openat(&dir, name, flags, Mode::empty())?;
        let st = fstat(&dir)?;
        private |= name == ".codex-router" || components.peek().is_none();
        if private && (st.st_uid != geteuid().as_raw() || st.st_mode & 0o777 != 0o700) {
            return Err(denied());
        }
    }
    Ok(dir)
}
pub trait LocalPeerAuthenticator: Send + Sync {
    fn verify_connected_peer(&self, socket: &UnixStream, role: BrokerRole) -> io::Result<()>;
}

pub struct MacOsPeerAuthenticator {
    debug: bool,
    tui: Option<CdhashManifest>,
    router: Option<CdhashManifest>,
}
impl MacOsPeerAuthenticator {
    pub fn for_release(tui_manifest: CdhashManifest, router: Option<CdhashManifest>) -> Self {
        Self {
            debug: false,
            tui: Some(tui_manifest),
            router,
        }
    }
    pub fn for_local_client() -> Self {
        Self {
            debug: cfg!(debug_assertions),
            tui: None,
            router: None,
        }
    }
    fn identity(&self, role: BrokerRole) -> io::Result<(String, Option<&[u8; 20]>)> {
        let binary = match role {
            BrokerRole::Gateway => "agentstudio-gateway",
            BrokerRole::Daemon => "agentstudio-daemon",
            BrokerRole::RouterBroker => "codex-router",
        };
        let id = format!(
            "dev.shravansunder.{binary}{}",
            if self.debug { ".debug" } else { "" }
        );
        let manifest = match role {
            BrokerRole::RouterBroker => self.router.as_ref(),
            _ if self.debug => None,
            BrokerRole::Gateway | BrokerRole::Daemon => Some(self.tui.as_ref().ok_or_else(denied)?),
        };
        let pin = manifest
            .map(|m| m.pin(&id).ok_or_else(denied))
            .transpose()?;
        Ok((id, pin))
    }
}
impl LocalPeerAuthenticator for MacOsPeerAuthenticator {
    fn verify_connected_peer(&self, socket: &UnixStream, role: BrokerRole) -> io::Result<()> {
        let (id, pin) = self.identity(role)?;
        local_peer_auth::verify_connected_peer(
            socket.as_fd(),
            &local_peer_auth::PeerPolicy {
                identifier: &id,
                team_id: TEAM,
                allowed_cdhashes: pin.map(std::slice::from_ref),
                require_hardened_runtime: true,
                require_empty_entitlements: true,
                allowed_entitlements: &[],
            },
        )
        .map_err(|_| denied())?;
        Ok(())
    }
}
#[cfg(any(test, feature = "fixture-broker"))]
pub struct FixtureUidAuthenticator;
#[cfg(any(test, feature = "fixture-broker"))]
impl LocalPeerAuthenticator for FixtureUidAuthenticator {
    fn verify_connected_peer(&self, socket: &UnixStream, _: BrokerRole) -> io::Result<()> {
        if socket.peer_cred()?.uid() != geteuid().as_raw() {
            return Err(denied());
        }
        Ok(())
    }
}
#[derive(Clone)]
pub struct BrokerEndpoint {
    pub path: PathBuf,
    pub authenticator: Arc<dyn LocalPeerAuthenticator>,
}
impl BrokerEndpoint {
    pub async fn connect(&self) -> io::Result<BrokerStream> {
        let parent_path = self.path.parent().ok_or_else(denied)?;
        if parent_path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == ".codex-router")
        {
            let expected = if cfg!(debug_assertions) {
                "broker-debug"
            } else {
                "broker"
            };
            if !parent_path.file_name().is_some_and(|name| name == expected) {
                return Err(denied());
            }
        }
        let parent = private_parent(self.path.parent().ok_or_else(denied)?)?;
        let name = self.path.file_name().ok_or_else(denied)?;
        let stat = statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::Socket
            || stat.st_uid != geteuid().as_raw()
            || stat.st_mode & 0o777 != 0o600
        {
            return Err(denied());
        }
        let stream = UnixStream::connect(&self.path).await?;
        self.authenticator
            .verify_connected_peer(&stream, BrokerRole::RouterBroker)?;
        Ok(BrokerStream(stream))
    }
}

/// No control buffer is offered to the kernel. A peer trying to send
/// descriptors loses the connection before we deliver its payload.
pub struct BrokerStream(pub(crate) UnixStream);

use std::{
    pin::Pin,
    task::{Context, Poll, ready},
};
use tokio::io::{AsyncRead, AsyncWrite, Interest, ReadBuf};
impl AsyncRead for BrokerStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        use rustix::net::{RecvAncillaryBuffer, RecvFlags, ReturnFlags, recvmsg};
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        loop {
            ready!(self.0.poll_read_ready(cx))?;
            let read = self.0.try_io(Interest::READABLE, || {
                let mut parts = [io::IoSliceMut::new(buf.initialize_unfilled())];
                let message = recvmsg(
                    &self.0,
                    &mut parts,
                    &mut RecvAncillaryBuffer::new(&mut []),
                    RecvFlags::empty(),
                )?;
                if message.flags.contains(ReturnFlags::CTRUNC) {
                    return Err(denied());
                }
                Ok(message.bytes)
            });
            match read {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                result => {
                    buf.advance(result?);
                    return Poll::Ready(Ok(()));
                }
            }
        }
    }
}
impl AsyncWrite for BrokerStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, bytes)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}
#[cfg(test)]
#[path = "peer_transport_test.rs"]
mod tests;
