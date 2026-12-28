//! The daemon link's ticket gate (R40, R2; pq-cryptography R4, R5): no page
//! or follow stream opens before a workspace ticket is accepted, every read
//! is admitted against the ticket's grant before the source is asked, and
//! every admitted read passes the release barrier before each turn's writes
//! and again, with the authority held, at each write's hand-over.
//! A child of `daemon_link`, so it works on the link's own state.

use std::collections::BTreeMap;

use agentstudio_link_core::{
    AuthorityFenceState, ConnectionGrant, ReadAdmissionRefusal, ReadReleaseFence, ReleaseCutReason,
    SearchReleaseFence, admit_read, admit_search, try_release, try_release_search,
};
use agentstudio_link_wire::wire_limits::IDENTITY_NOT_CURRENT_CLOSE_CODE;
use agentstudio_link_wire::{
    CommandRefusalReason, FollowEnd, LinkMessage, PageEnd, PageRefusalReason, SessionRef,
    StreamRefusal, WorkspaceTicketBytes,
};

use super::{DaemonLink, DaemonStream, ScriptedSource};
use crate::daemon_authority::DaemonAuthority;
use crate::link_transport::{LinkTransport, TransportError};

/// What one admitted stream was admitted under: a read of one session's
/// workspace, or a search across every workspace the grant reads. Both pass
/// the same release barrier.
enum AdmittedFence {
    Read(ReadReleaseFence),
    Search(SearchReleaseFence),
}

impl AdmittedFence {
    fn try_release(&self, fence: &AuthorityFenceState, now: u64) -> Result<(), ReleaseCutReason> {
        match self {
            Self::Read(read) => try_release(read, fence, now),
            Self::Search(search) => try_release_search(search, fence, now),
        }
    }

    fn expires_at_ms(&self) -> u64 {
        match self {
            Self::Read(read) => read.expires_at_ms(),
            Self::Search(search) => search.expires_at_ms(),
        }
    }
}

/// The page refusal an admission refusal answers with: nothing about the
/// session.
fn admission_refusal(refusal: ReadAdmissionRefusal) -> PageEnd {
    let reason = match refusal {
        ReadAdmissionRefusal::TicketRequired => PageRefusalReason::TicketRequired,
        ReadAdmissionRefusal::IdentityNotCurrent => PageRefusalReason::IdentityNotCurrent,
        ReadAdmissionRefusal::NotAdmitted => PageRefusalReason::NotAdmitted,
    };
    PageEnd::Refused { reason }
}

/// One connection's ticket state.
pub(crate) struct ConnectionTicketGate {
    authority: DaemonAuthority,
    /// The identity generation of the certificate this connection was
    /// accepted under.
    serving_generation: u64,
    grant: Option<ConnectionGrant>,
    /// The signed ticket the grant came from, handed to the source with
    /// each read it admits so a Router can verify it again (R2).
    ticket: Option<WorkspaceTicketBytes>,
    grants_installed: u64,
    /// Each admitted read's or search's fence, by its stream.
    fences: BTreeMap<u64, AdmittedFence>,
    /// Set once this daemon's identity is no longer current: the binding
    /// closes the connection with it.
    close_code: Option<u64>,
}

fn refusal_ending(opened: u64, current: u64, release: Result<(), ReleaseCutReason>) -> FollowEnd {
    match release {
        Err(ReleaseCutReason::AuthorityRevoked) => FollowEnd::NotAdmitted,
        Ok(()) if opened == current => FollowEnd::NotAdmitted,
        _ => FollowEnd::Stop,
    }
}

impl ConnectionTicketGate {
    pub(crate) fn new(authority: DaemonAuthority, serving_generation: u64) -> Self {
        Self {
            authority,
            serving_generation,
            grant: None,
            ticket: None,
            grants_installed: 0,
            fences: BTreeMap::new(),
            close_code: None,
        }
    }
}

impl DaemonLink {
    /// Why a page or follow stream may not open now, if it may not.
    pub(super) fn ticket_refusal(&self) -> Option<StreamRefusal> {
        let gate = self.ticket_gate.as_ref()?;
        if self.controls.trust_gateway_claimed_identity {
            // The wrong build: it trusts whatever the gateway claims.
            return None;
        }
        if gate.authority.fence().daemon_identity_generation != gate.serving_generation {
            return Some(StreamRefusal::IdentityNotCurrent);
        }
        gate.grant
            .is_none()
            .then_some(StreamRefusal::TicketRequired)
    }

    /// Verifies a presented ticket and answers on the control stream.
    pub(super) fn present_ticket(&mut self, stream_id: u64, ticket: &WorkspaceTicketBytes) {
        let reply = match self.ticket_gate.as_mut() {
            None => LinkMessage::WorkspaceTicketRefused(
                agentstudio_link_wire::TicketRefusalReason::AuthorityUnavailable,
            ),
            Some(gate) => {
                let next = gate.grants_installed + 1;
                match gate.authority.grant_for(
                    ticket,
                    gate.serving_generation,
                    gate.grant.as_ref(),
                    next,
                ) {
                    Ok(grant) => {
                        gate.grants_installed = next;
                        gate.grant = Some(grant);
                        gate.ticket = Some(ticket.clone());
                        self.stats.tickets_accepted += 1;
                        self.stats.last_ticket_connection = self.connection;
                        LinkMessage::WorkspaceTicketAccepted {
                            grant_generation: next,
                        }
                    }
                    Err(reason) => {
                        self.stats.tickets_refused += 1;
                        self.stats.last_ticket_refusal = Some(reason);
                        LinkMessage::WorkspaceTicketRefused(reason)
                    }
                }
            }
        };
        let bytes = self.encode(reply);
        self.offers.enqueue(stream_id, bytes);
    }

    /// Admits a read of `session` on `stream_id` and keeps its fence, or
    /// says how its request ends: the source is never asked on a refusal,
    /// and a refusal names nothing about the session.
    pub(super) fn admit_read(
        &mut self,
        stream_id: u64,
        workspace: Option<workspace_capability_ticket::WorkspaceId>,
    ) -> Result<(), PageEnd> {
        let trusting = self.controls.trust_gateway_claimed_identity;
        let Some(gate) = self.ticket_gate.as_mut() else {
            return Ok(());
        };
        if trusting {
            return Ok(());
        }
        let fence = gate.authority.fence();
        let now = gate.authority.now_unix_ms();
        let admitted = match workspace {
            Some(workspace) => admit_read(gate.grant.as_ref(), &workspace, &fence, now),
            None if gate.grant.is_none() => Err(ReadAdmissionRefusal::TicketRequired),
            None => Err(ReadAdmissionRefusal::NotAdmitted),
        };
        match admitted {
            Ok(read) => {
                gate.fences.insert(stream_id, AdmittedFence::Read(read));
                self.stats.reads_admitted += 1;
                Ok(())
            }
            Err(refusal) => {
                self.stats.reads_refused_at_admission += 1;
                Err(admission_refusal(refusal))
            }
        }
    }

    /// Admits a command call or piece on `session` (M4): the ticket must
    /// grant the session's workspace now, as for a read. Nothing is kept: a
    /// command's reply carries no session content, and the Router checks the
    /// caller may drive the session itself (R70, D43). A refusal says
    /// nothing about the session, and the source is never asked.
    pub(super) fn admit_command(
        &mut self,
        session: &SessionRef,
        source: &dyn ScriptedSource,
    ) -> Result<(), CommandRefusalReason> {
        let trusting = self.controls.trust_gateway_claimed_identity;
        let Some(gate) = self.ticket_gate.as_ref() else {
            return Ok(());
        };
        if trusting {
            return Ok(());
        }
        let fence = gate.authority.fence();
        if fence.daemon_identity_generation != gate.serving_generation {
            return Err(CommandRefusalReason::IdentityNotCurrent);
        }
        let now = gate.authority.now_unix_ms();
        let admitted = match source.session_workspace(session) {
            Some(workspace) => admit_read(gate.grant.as_ref(), &workspace, &fence, now).map(|_| ()),
            None if gate.grant.is_none() => Err(ReadAdmissionRefusal::TicketRequired),
            None => Err(ReadAdmissionRefusal::NotAdmitted),
        };
        admitted.map_err(|refusal| match refusal {
            ReadAdmissionRefusal::TicketRequired => CommandRefusalReason::TicketRequired,
            ReadAdmissionRefusal::IdentityNotCurrent => CommandRefusalReason::IdentityNotCurrent,
            ReadAdmissionRefusal::NotAdmitted => CommandRefusalReason::NotAdmitted,
        })
    }

    /// Ends a follow refused at admission: its stream says the reader is not
    /// admitted (nothing about the session), or over for any other refusal,
    /// and finishes.
    pub(super) fn end_refused_follow(&mut self, stream_id: u64, refusal: &PageEnd) {
        let ending = match refusal {
            PageEnd::Refused {
                reason: PageRefusalReason::NotAdmitted,
            } => FollowEnd::NotAdmitted,
            _ => FollowEnd::Stop,
        };
        let end = self.encode(LinkMessage::FollowEnd(ending));
        self.offers.enqueue(stream_id, end);
        self.finish_after_drain.insert(stream_id);
        self.streams.insert(stream_id, DaemonStream::ServingFollow);
    }

    /// Admits a search on `stream_id` and keeps its fence: it spans every
    /// workspace the ticket reads, so the daemon checks the grant and each of
    /// those workspaces itself, at admission and again at release, and the
    /// Router, verifying the same ticket, keeps the hits to the workspaces it
    /// grants (R2, R54; gw/DEL-02 seam decision 5).
    pub(super) fn admit_search(&mut self, stream_id: u64) -> Result<(), PageEnd> {
        let trusting = self.controls.trust_gateway_claimed_identity;
        let Some(gate) = self.ticket_gate.as_mut() else {
            return Ok(());
        };
        if trusting {
            return Ok(());
        }
        let admitted = admit_search(
            gate.grant.as_ref(),
            &gate.authority.fence(),
            gate.authority.now_unix_ms(),
        );
        match admitted {
            Ok(search) => {
                gate.fences.insert(stream_id, AdmittedFence::Search(search));
                self.stats.reads_admitted += 1;
                Ok(())
            }
            Err(refusal) => {
                self.stats.reads_refused_at_admission += 1;
                Err(admission_refusal(refusal))
            }
        }
    }

    /// Both a pre-target refusal and a streaming refusal arrive here with
    /// the original stream id. Never substitute the refreshed grant for it.
    pub(super) fn follow_ending(&self, stream_id: u64, end: FollowEnd) -> FollowEnd {
        if end != FollowEnd::NotAdmitted {
            return end;
        }
        let Some(gate) = &self.ticket_gate else {
            return end;
        };
        let Some(AdmittedFence::Read(read)) = gate.fences.get(&stream_id) else {
            return end;
        };
        refusal_ending(
            read.grant_generation(),
            gate.grants_installed,
            try_release(read, &gate.authority.fence(), gate.authority.now_unix_ms()),
        )
    }

    /// True while the read on `stream_id` may release more: always, for a
    /// read the gate never admitted (no gate, or the trusting wrong build).
    pub(super) fn may_release(&self, stream_id: u64) -> bool {
        let Some(gate) = self.ticket_gate.as_ref() else {
            return true;
        };
        gate.fences.get(&stream_id).is_none_or(|read| {
            read.try_release(&gate.authority.fence(), gate.authority.now_unix_ms())
                .is_ok()
        })
    }

    /// The release barrier: every admitted read whose identity, feed,
    /// expiry, key or floors no longer hold is cut before anything more of
    /// it is written. A page's stream is reset; a follow ends as over. A
    /// replaced identity also closes the connection.
    pub(super) fn release_sweep(&mut self, transport: &mut dyn LinkTransport) {
        let Some(gate) = self.ticket_gate.as_mut() else {
            return;
        };
        let fence = gate.authority.fence();
        let now = gate.authority.now_unix_ms();
        if fence.daemon_identity_generation != gate.serving_generation {
            gate.close_code = Some(IDENTITY_NOT_CURRENT_CLOSE_CODE);
        }
        let cut: Vec<(u64, ReleaseCutReason)> = gate
            .fences
            .iter()
            .filter_map(|(stream_id, read)| {
                read.try_release(&fence, now)
                    .err()
                    .map(|reason| (*stream_id, reason))
            })
            .collect();
        for (stream_id, reason) in cut {
            let mid_frame = self.offers.has_partial_frame(stream_id);
            self.cut_read(stream_id, mid_frame, reason, transport);
        }
    }

    /// Hands one prepared write, or a stream's finish (`fin`, which is what
    /// lets the gateway publish a page), to the transport only while its read
    /// may still release. The authority is held across the check and the
    /// send: a change committed after the turn's sweep is seen here, and one
    /// arriving during the send waits until the transport has taken it. A
    /// refused write is dropped and its read cut (`mid_frame` says whether
    /// the stream is partway through a frame, or must be reset rather than
    /// ended); a replaced identity also closes the connection at once.
    /// `None` means the read was cut and nothing was sent.
    pub(super) fn send_if_released(
        &mut self,
        stream_id: u64,
        bytes: &[u8],
        fin: bool,
        mid_frame: bool,
        transport: &mut dyn LinkTransport,
    ) -> Option<Result<usize, TransportError>> {
        let admitted = self
            .ticket_gate
            .as_ref()
            .and_then(|gate| Some((&gate.authority, gate.fences.get(&stream_id)?)));
        let Some((authority, read)) = admitted else {
            return Some(transport.stream_send(stream_id, bytes, fin));
        };
        let released = authority.while_held(|fence, now| {
            read.try_release(fence, now)
                .map(|()| transport.stream_send(stream_id, bytes, fin))
        });
        match released {
            Ok(sent) => Some(sent),
            Err(reason) => {
                if reason == ReleaseCutReason::IdentityNotCurrent
                    && let Some(gate) = self.ticket_gate.as_mut()
                {
                    gate.close_code = Some(IDENTITY_NOT_CURRENT_CLOSE_CODE);
                }
                self.cut_read(stream_id, mid_frame, reason, transport);
                None
            }
        }
    }

    /// Cuts one read: nothing more of it is written. A follow on a frame
    /// boundary ends, as not admitted when the reader's grant was revoked
    /// (R54) and as over otherwise; a follow partway through a frame, and
    /// any page, is reset, so not even the rest of a frame leaves.
    fn cut_read(
        &mut self,
        stream_id: u64,
        mid_frame: bool,
        reason: ReleaseCutReason,
        transport: &mut dyn LinkTransport,
    ) {
        if let Some(gate) = self.ticket_gate.as_mut() {
            gate.fences.remove(&stream_id);
        }
        self.stats.reads_cut_at_release += 1;
        self.offers.discard_pending(stream_id);
        self.direct_writes.remove(&stream_id);
        let follow = matches!(
            self.streams.get(&stream_id),
            Some(DaemonStream::ServingFollow)
        );
        // A cut read stops upstream too: nothing keeps reading for it (M10).
        if follow {
            self.cancel_upstream_follow_on_stream(stream_id);
            self.follow_lanes
                .retain(|_, (lane_stream, _)| *lane_stream != stream_id);
        } else {
            self.cancel_upstream_read(stream_id);
        }
        if follow && !mid_frame && self.offers.has_lane(stream_id) {
            let ending = match reason {
                ReleaseCutReason::AuthorityRevoked => FollowEnd::NotAdmitted,
                ReleaseCutReason::IdentityNotCurrent
                | ReleaseCutReason::AuthorityUnavailable
                | ReleaseCutReason::GrantExpired => FollowEnd::Stop,
            };
            let end = self.encode(LinkMessage::FollowEnd(ending));
            self.offers.enqueue(stream_id, end);
            self.finish_after_drain.insert(stream_id);
        } else if self.offers.has_lane(stream_id) {
            self.finish_after_drain.remove(&stream_id);
            self.offers.close_lane(stream_id);
            transport.reset_write(stream_id);
            self.streams.insert(stream_id, DaemonStream::Refused);
        }
    }

    pub(super) fn admitted_workspace(
        &self,
        stream_id: u64,
    ) -> Option<workspace_capability_ticket::WorkspaceId> {
        match self.ticket_gate.as_ref()?.fences.get(&stream_id)? {
            AdmittedFence::Read(read) => Some(read.workspace_id()),
            AdmittedFence::Search(_) => None,
        }
    }

    /// The signed ticket behind the current grant, for the source.
    pub(super) fn admitting_ticket(&self) -> Option<&WorkspaceTicketBytes> {
        self.ticket_gate
            .as_ref()
            .and_then(|gate| gate.ticket.as_ref())
    }

    /// The application close code the connection must close with, once
    /// this daemon's identity is no longer current.
    pub(crate) fn ticket_close_code(&self) -> Option<u64> {
        self.ticket_gate.as_ref().and_then(|gate| gate.close_code)
    }

    /// The earliest UTC time an admitted read's ticket expires: the binding
    /// wakes then, so the read is cut on time with no packet and no command.
    pub(crate) fn earliest_read_expiry_unix_ms(&self) -> Option<u64> {
        self.ticket_gate
            .as_ref()
            .and_then(|gate| gate.fences.values().map(AdmittedFence::expires_at_ms).min())
    }

    /// Lets go of the fence of a stream the link is done with.
    pub(crate) fn forget_read_fence(&mut self, stream_id: u64) {
        if let Some(gate) = self.ticket_gate.as_mut() {
            gate.fences.remove(&stream_id);
        }
    }
}
