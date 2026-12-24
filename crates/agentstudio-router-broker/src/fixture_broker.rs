//! A private, same-UID broker for exercising real clients on Unix sockets.
use crate::{
    BROKER, BrokerRole, MINT, SocketLimits,
    broker_wire::{
        Binding, BrokerOpeningRequest as Open, BrokerPeerRecord, FeedRefusal, LocalEnrollmentReply,
        MintBearerRequest, MintBearerResponse, MintRefusalReason, PeerDirectoryBrokerEvent as Peer,
        WorkspaceBindingBrokerEvent as Workspace, read_control, write_control,
    },
    fresh_id, is_v7,
    peer_transport::{BrokerSocketPaths, FixtureUidAuthenticator, LocalPeerAuthenticator},
};
use central_link_protocol::ticket_authority_feed::{
    AuthorityDelta, AuthorityFloor, PublishedTicketKey,
};
use std::{
    collections::{BTreeSet, VecDeque},
    io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};
use tokio::{
    io::AsyncReadExt,
    net::UnixListener,
    sync::{Semaphore, broadcast},
    task::JoinSet,
};
use uuid::Uuid;
use zeroize::Zeroizing;

#[path = "fixture_feeds.rs"]
mod feeds;
#[path = "fixture_registration.rs"]
mod registration;

use crate::peer_transport::BrokerStream;
pub type Wait = Pin<Box<dyn Future<Output = ()> + Send>>;
pub struct FixtureClock {
    pub now_ms: Box<dyn Fn() -> u64 + Send + Sync>,
    pub wait_ms: Box<dyn Fn(u64) -> Wait + Send + Sync>,
}
/// What `DescribeLocalEnrollment` adds to the fixture's machine, organization and person.
#[derive(Clone)]
pub struct FixtureEnrollment {
    pub service: Uuid,
    pub endpoint_ids: Vec<String>,
    pub person_link_url: Option<String>,
}
pub struct FixtureConfig {
    /// Without one the broker refuses to describe its enrollment.
    pub enrollment: Option<FixtureEnrollment>,
    pub machine: Uuid,
    pub organization: Uuid,
    pub person: Uuid,
    pub url: String,
    pub authorized_targets: BTreeSet<Uuid>,
    pub bearers: VecDeque<Zeroizing<String>>,
    pub bindings: Vec<Binding>,
    pub floors: Vec<AuthorityFloor>,
    pub keys: Vec<PublishedTicketKey>,
}
#[derive(Clone)]
enum Change {
    Directory(Peer),
    Workspace(Workspace),
    Authority(AuthorityDelta),
    Unavailable,
}
struct State {
    config: FixtureConfig,
    peer: Option<BrokerPeerRecord>,
    revision: u64,
    changes: broadcast::Sender<Change>,
    deltas: Vec<AuthorityDelta>,
    spent: BTreeSet<[u8; 64]>,
    available: bool,
}
#[derive(Clone)]
pub struct FixtureBroker {
    state: Arc<Mutex<State>>,
    clock: Arc<FixtureClock>,
    epoch: Uuid,
    root: PathBuf,
}
fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
struct Bucket {
    last: u64,
    credit: u64,
    limits: SocketLimits,
}
impl Bucket {
    fn admit(&mut self, now: u64) -> bool {
        let elapsed = now.saturating_sub(self.last);
        self.last = now;
        self.credit = self
            .credit
            .saturating_add(elapsed.saturating_mul(self.limits.per_second))
            .min(self.limits.burst * 1000);
        if self.credit < 1000 {
            return false;
        }
        self.credit -= 1000;
        true
    }
}
fn bind(path: &Path) -> io::Result<UnixListener> {
    let socket = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(socket)
}
pub struct FixtureListeners {
    mint: UnixListener,
    broker: UnixListener,
    paths: BrokerSocketPaths,
}
impl Drop for FixtureListeners {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.paths.mint);
        let _ = std::fs::remove_file(&self.paths.broker);
    }
}
impl FixtureBroker {
    pub fn bind(
        root: &Path,
        config: FixtureConfig,
        clock: FixtureClock,
    ) -> io::Result<(Self, FixtureListeners)> {
        let paths = BrokerSocketPaths::fixture(root)?;
        if ![config.machine, config.organization, config.person]
            .into_iter()
            .all(is_v7)
        {
            return Err(invalid());
        }
        let listeners = FixtureListeners {
            mint: bind(&paths.mint)?,
            broker: bind(&paths.broker)?,
            paths,
        };
        let epoch = fresh_id((clock.now_ms)());
        let state = State {
            config,
            peer: None,
            revision: 1,
            changes: broadcast::channel(128).0,
            deltas: Vec::new(),
            spent: BTreeSet::new(),
            available: true,
        };
        Ok((
            Self {
                state: Arc::new(Mutex::new(state)),
                clock: Arc::new(clock),
                epoch,
                root: root.to_owned(),
            },
            listeners,
        ))
    }
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub fn change_binding(&self, binding: Binding) -> io::Result<()> {
        let mut state = self.lock();
        state.revision = state.revision.checked_add(1).ok_or_else(invalid)?;
        state.config.bindings.retain(|b| {
            b.service_id != binding.service_id
                || b.endpoint_id != binding.endpoint_id
                || b.session_id != binding.session_id
        });
        if binding.workspace_id.is_some() {
            state.config.bindings.push(binding.clone());
        }
        let _ = state
            .changes
            .send(Change::Workspace(Workspace::BindingChanged {
                broker_epoch: self.epoch,
                revision: state.revision,
                binding,
            }));
        Ok(())
    }
    pub fn push_authority(&self, delta: AuthorityDelta) {
        let mut state = self.lock();
        if !feeds::visible(&delta, state.config.person) {
            return;
        }
        if state.deltas.len() >= 4096 {
            state.available = false;
            let _ = state.changes.send(Change::Unavailable);
            return;
        }
        state.deltas.push(delta.clone());
        let _ = state.changes.send(Change::Authority(delta));
    }
    pub fn lose_upstream(&self) {
        let mut state = self.lock();
        state.available = false;
        let _ = state.changes.send(Change::Unavailable);
    }
    pub async fn serve(self, listeners: FixtureListeners) -> io::Result<()> {
        tokio::try_join!(
            self.accept(&listeners.mint, true),
            self.accept(&listeners.broker, false)
        )?;
        Ok(())
    }
    async fn accept(&self, listener: &UnixListener, mint: bool) -> io::Result<()> {
        let limits = if mint { MINT } else { BROKER };
        let permits = Arc::new(Semaphore::new(limits.connections));
        let mut bucket = Bucket {
            last: (self.clock.now_ms)(),
            credit: limits.burst * 1000,
            limits,
        };
        let mut tasks = JoinSet::new();
        loop {
            let result = tokio::select! {
                _ = tasks.join_next(), if !tasks.is_empty() => continue,
                result = listener.accept() => result,
            };
            let (stream, _) = result?;
            if !bucket.admit((self.clock.now_ms)()) {
                continue;
            }
            let Ok(permit) = permits.clone().try_acquire_owned() else {
                continue;
            };
            let broker = self.clone();
            let deadline = (self.clock.wait_ms)(bucket.limits.deadline_ms);
            tasks.spawn(async move {
                let _slot = permit;
                FixtureUidAuthenticator.verify_connected_peer(
                    &stream,
                    if mint {
                        BrokerRole::Gateway
                    } else {
                        BrokerRole::Daemon
                    },
                )?;
                let mut stream = BrokerStream(stream);
                if mint {
                    return tokio::select! {
                        biased;
                        () = deadline => Err(io::ErrorKind::TimedOut.into()),
                        result = broker.mint(&mut stream) => result,
                    };
                }
                let mut deadline = deadline;
                let request = tokio::select! {
                    biased;
                    () = &mut deadline => return Err(io::ErrorKind::TimedOut.into()),
                    result = read_control(&mut stream) => result?,
                };
                broker.dispatch(request, stream, deadline).await
            });
        }
    }
    async fn mint(&self, socket: &mut BrokerStream) -> io::Result<()> {
        let MintBearerRequest::MintPersonUpgradeBearer {
            protocol_version: 1,
            target_machine_id,
            ..
        } = read_control(socket).await?
        else {
            return Err(invalid());
        };
        let refuse = |reason| MintBearerResponse::Refused {
            reason,
            retry_after_ms: None,
            detail: "credential refused".into(),
        };
        let response = {
            let mut state = self.lock();
            if !is_v7(target_machine_id)
                || !(target_machine_id == state.config.machine
                    || state.config.authorized_targets.contains(&target_machine_id))
            {
                refuse(MintRefusalReason::TargetMismatch)
            } else if let Some(bearer) = state.config.bearers.pop_front() {
                let mut digest = [0; 64];
                digest.copy_from_slice(
                    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA512, bearer.as_bytes())
                        .as_ref(),
                );
                if !state.spent.insert(digest) {
                    refuse(MintRefusalReason::AlreadySpent)
                } else {
                    MintBearerResponse::Minted {
                        url: state.config.url.clone(),
                        organization_id: state.config.organization,
                        person_id: state.config.person,
                        target_machine_id,
                        bearer,
                    }
                }
            } else {
                refuse(MintRefusalReason::WaitingForFreshCredential)
            }
        };
        write_control(socket, &response).await
    }
    fn describe_enrollment(&self) -> LocalEnrollmentReply {
        let state = self.lock();
        let config = &state.config;
        match config.enrollment.clone() {
            Some(enrollment) => LocalEnrollmentReply::Described {
                machine_id: config.machine,
                organization_id: config.organization,
                person_id: config.person,
                service_id: enrollment.service,
                endpoint_ids: enrollment.endpoint_ids,
                person_link_url: enrollment.person_link_url,
            },
            None => LocalEnrollmentReply::Refused {
                reason: FeedRefusal::Unavailable,
                detail: "not enrolled".into(),
            },
        }
    }
    async fn dispatch(
        &self,
        request: Open,
        mut socket: BrokerStream,
        deadline: Wait,
    ) -> io::Result<()> {
        let local = self.lock().config.machine;
        match request {
            Open::DescribeLocalEnrollment {
                protocol_version: 1,
            } => {
                let reply = self.describe_enrollment();
                tokio::select! {
                    biased;
                    () = deadline => Err(io::ErrorKind::TimedOut.into()),
                    result = write_control(&mut socket, &reply) => result,
                }
            }
            Open::RegisterDaemonPeerStart {
                protocol_version: 1,
                machine_id,
                ml_dsa65_public_key_base64,
                loopback_udp_addr,
            } if local == machine_id => {
                let proof = registration::register(
                    self,
                    &mut socket,
                    ml_dsa65_public_key_base64,
                    loopback_udp_addr,
                );
                let lease = tokio::select! {
                    biased;
                    () = deadline => return Err(io::ErrorKind::TimedOut.into()),
                    result = proof => result?,
                };
                lease.hold(&mut socket).await
            }
            Open::SubscribePersonOnMachineAuthority {
                protocol_version: 1,
                machine_id,
                sync_id,
            } => feeds::authority(self, socket, sync_id, machine_id == local).await,
            Open::SubscribeSessionWorkspaceBindings {
                protocol_version: 1,
                machine_id,
            } if machine_id == local => feeds::bindings(self, socket).await,
            Open::SubscribePeerDirectory {
                protocol_version: 1,
                target_machine_id,
            } if target_machine_id == local => feeds::directory(self, socket).await,
            _ => {
                write_control(
                    &mut socket,
                    &Peer::Refused {
                        reason: FeedRefusal::ScopeMismatch,
                        detail: "invalid scope".into(),
                    },
                )
                .await
            }
        }
    }
}
async fn next_change(
    socket: &mut BrokerStream,
    rx: &mut broadcast::Receiver<Change>,
) -> io::Result<Change> {
    tokio::select! {biased;
    _=socket.read_u8()=>Err(io::ErrorKind::ConnectionAborted.into()),
    event=rx.recv()=>event.map_err(|_|invalid())
    }
}
#[cfg(test)]
#[path = "fixture_broker_test.rs"]
mod tests;
