//! The gateway authenticates the connected executable before Hyper receives the socket.
use std::{os::fd::AsFd, time::Duration};

use local_peer_auth::{PeerPolicy, verify_connected_peer};
use tokio::{net::UnixStream, sync::OwnedSemaphorePermit};
use tokio_util::sync::CancellationToken;

use agentstudio_link_core::LinkClock;
pub trait LocalClientAuthenticator: Send + Sync + 'static {
    fn label(&self) -> &'static str;
    fn authenticate<'a>(
        &'a self,
        socket: &'a UnixStream,
        slot: OwnedSemaphorePermit,
        clock: &'a dyn LinkClock,
        stop: &'a CancellationToken,
    ) -> futures_util::future::BoxFuture<'a, Option<OwnedSemaphorePermit>>;
}
impl LocalClientAuthenticator for GatewayPeerAuth {
    fn label(&self) -> &'static str {
        self.label()
    }
    fn authenticate<'a>(
        &'a self,
        socket: &'a UnixStream,
        slot: OwnedSemaphorePermit,
        clock: &'a dyn LinkClock,
        stop: &'a CancellationToken,
    ) -> futures_util::future::BoxFuture<'a, Option<OwnedSemaphorePermit>> {
        Box::pin(self.clone().check(socket, slot, clock, stop))
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum GatewayPeerAuth {
    #[default]
    LauncherOnly,
    #[cfg(any(test, feature = "fixture-gateway"))]
    FixtureUidOnly,
    #[cfg(feature = "staged-authority")]
    StagedPin {
        identifier: String,
        cdhash: [u8; 20],
    },
}

/// The release check uses this same policy. The debug signing runner signs the
/// debug `agstui` bin with this debug identifier. Local signing authority
/// remains a TUI-D3 limitation.
pub fn launcher_policy() -> PeerPolicy<'static> {
    PeerPolicy {
        identifier: if cfg!(debug_assertions) {
            "dev.shravansunder.agstui.debug"
        } else {
            "dev.shravansunder.agstui"
        },
        team_id: "974QD84WVC",
        require_hardened_runtime: true,
        require_empty_entitlements: true,
        allowed_entitlements: &[],
        allowed_cdhashes: None,
    }
}

impl GatewayPeerAuth {
    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::LauncherOnly => "launcher-only",
            #[cfg(any(test, feature = "fixture-gateway"))]
            Self::FixtureUidOnly => "uid-only",
            #[cfg(feature = "staged-authority")]
            Self::StagedPin { .. } => "staged-pin",
        }
    }

    async fn check(
        self,
        socket: &UnixStream,
        slot: OwnedSemaphorePermit,
        clock: &dyn LinkClock,
        stop: &CancellationToken,
    ) -> Option<OwnedSemaphorePermit> {
        #[cfg(any(test, feature = "fixture-gateway"))]
        if self == Self::FixtureUidOnly {
            let uid = socket.peer_cred().ok()?.uid();
            return (uid == rustix::process::geteuid().as_raw()).then_some(slot);
        }
        #[cfg(target_os = "linux")]
        eprintln!("gateway-peer-unavailable platform=linux gap=DEL-06");
        let fd = socket.as_fd().try_clone_to_owned().ok()?;
        let deadline = clock.sleep_until(clock.now().after(Duration::from_secs(2)));
        // The worker owns the slot until SecCode returns even after a timeout.
        let checked = tokio::task::spawn_blocking(move || {
            let policy = match &self {
                Self::LauncherOnly => launcher_policy(),
                #[cfg(any(test, feature = "fixture-gateway"))]
                Self::FixtureUidOnly => return None,
                #[cfg(feature = "staged-authority")]
                Self::StagedPin { identifier, cdhash } => PeerPolicy {
                    identifier,
                    allowed_cdhashes: Some(std::slice::from_ref(cdhash)),
                    ..launcher_policy()
                },
            };
            verify_connected_peer(fd.as_fd(), &policy)
                .ok()
                .map(|_| slot)
        });
        tokio::select! {
            biased;
            () = stop.cancelled() => None,
            () = deadline => None,
            result = checked => result.ok().flatten(),
        }
    }
}
