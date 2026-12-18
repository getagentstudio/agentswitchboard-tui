use super::{Binding, Change, FeedRefusal, FixtureBroker, Peer, Workspace, invalid, next_change};
use crate::peer_transport::BrokerStream;
use crate::{
    MAX_BINDINGS, MAX_BINDINGS_PER_CHUNK, MAX_BROKER_FEED_FRAME_BYTES,
    broker_wire::{AuthorityBrokerFrame as Frame, write_frame},
};
use central_link_protocol::ticket_authority_feed::{
    AuthorityDelta, AuthorityFloor, RevocationPush, RevocationSyncChunk, RevocationSyncReady,
    TicketAuthorityRefusal, TicketAuthorityRefused,
};
use std::io;
use uuid::Uuid;
use workspace_ids::TicketAuthoritySyncId;

async fn send(socket: &mut BrokerStream, frame: &impl serde::Serialize) -> io::Result<()> {
    write_frame(socket, frame, MAX_BROKER_FEED_FRAME_BYTES).await
}
fn in_scope(floor: &AuthorityFloor, person: Uuid) -> bool {
    match floor {
        AuthorityFloor::Person { person_id, .. } | AuthorityFloor::Membership { person_id, .. } => {
            person_id.as_str() == person.to_string()
        }
        AuthorityFloor::Organization { .. } | AuthorityFloor::Allowance { .. } => true,
    }
}
pub(super) fn visible(delta: &AuthorityDelta, person: Uuid) -> bool {
    if let AuthorityDelta::Floor { floor } = delta {
        in_scope(floor, person)
    } else {
        true
    }
}
pub(super) async fn authority(
    broker: &FixtureBroker,
    mut socket: BrokerStream,
    sync_id: TicketAuthoritySyncId,
    permitted: bool,
) -> io::Result<()> {
    let refuse = |reason| Frame::Refused {
        frame: TicketAuthorityRefused {
            sync_id: sync_id.clone(),
            reason,
        },
    };
    let (mut rx, available, mut keys, floors, history) = {
        let state = broker.lock();
        (
            state.changes.subscribe(),
            state.available,
            state.config.keys.clone(),
            state
                .config
                .floors
                .iter()
                .filter(|f| in_scope(f, state.config.person))
                .cloned()
                .collect::<Vec<_>>(),
            state.deltas.clone(),
        )
    };
    if !permitted {
        return send(
            &mut socket,
            &refuse(TicketAuthorityRefusal::NotPermitted {}),
        )
        .await;
    }
    if !available {
        return send(&mut socket, &refuse(TicketAuthorityRefusal::Unavailable {})).await;
    }
    let mut pages = floors.chunks(512).peekable();
    let mut chunk_index = 0;
    loop {
        let floors = pages.next().unwrap_or_default().to_vec();
        let last = pages.peek().is_none();
        send(
            &mut socket,
            &Frame::SyncChunk {
                frame: RevocationSyncChunk {
                    sync_id: sync_id.clone(),
                    snapshot_seq: 1,
                    chunk_index,
                    is_last_chunk: last,
                    ticket_keys: std::mem::take(&mut keys),
                    floors,
                },
            },
        )
        .await?;
        if last {
            break;
        }
        chunk_index += 1;
    }
    let push = |delta, stream_seq| Frame::Push {
        frame: RevocationPush {
            sync_id: sync_id.clone(),
            stream_seq,
            delta,
        },
    };
    let mut seq = 0;
    for delta in history {
        seq += 1;
        send(&mut socket, &push(delta, seq)).await?;
    }
    send(
        &mut socket,
        &Frame::Ready {
            frame: RevocationSyncReady {
                sync_id: sync_id.clone(),
                last_stream_seq: seq,
                ready_durable_seq: seq + 1,
            },
        },
    )
    .await?;
    loop {
        match next_change(&mut socket, &mut rx).await {
            Ok(Change::Authority(delta)) => {
                seq += 1;
                send(&mut socket, &push(delta, seq)).await?;
            }
            Ok(Change::Directory(_) | Change::Workspace(_)) => {}
            _ => return send(&mut socket, &refuse(TicketAuthorityRefusal::Unavailable {})).await,
        }
    }
}
pub(super) async fn directory(broker: &FixtureBroker, mut socket: BrokerStream) -> io::Result<()> {
    let (mut rx, entries) = {
        let state = broker.lock();
        (
            state.changes.subscribe(),
            state.peer.iter().cloned().collect(),
        )
    };
    let mut seq = 1;
    send(
        &mut socket,
        &Peer::Snapshot {
            broker_epoch: broker.epoch,
            cursor: seq,
            entries,
        },
    )
    .await?;
    loop {
        match next_change(&mut socket, &mut rx).await? {
            Change::Directory(mut update) => {
                seq += 1;
                match &mut update {
                    Peer::PeerIdentityChanged { cursor, .. }
                    | Peer::PeerLeaseRenewed { cursor, .. }
                    | Peer::PeerWithdrawn { cursor, .. } => *cursor = seq,
                    _ => return Err(invalid()),
                }
                send(&mut socket, &update).await?;
            }
            Change::Unavailable => return Err(invalid()),
            _ => {}
        }
    }
}

pub(super) fn chunks(
    broker_epoch: Uuid,
    revision: u64,
    rows: Vec<Binding>,
) -> io::Result<Vec<Workspace>> {
    if rows.len() > MAX_BINDINGS {
        return Ok(vec![Workspace::Refused {
            reason: FeedRefusal::Unavailable,
            detail: "session binding snapshot exceeds cap".into(),
        }]);
    }
    // Reserve room for the envelope with the largest index and the longer boolean.
    let chunk = |chunk_index, last, bindings| Workspace::SnapshotChunk {
        broker_epoch,
        revision,
        chunk_index,
        last,
        bindings,
    };
    let overhead = serde_json::to_vec(&chunk(u32::MAX, false, vec![]))?.len();
    let mut size = overhead;
    let mut result = Vec::new();
    let mut pending = Vec::new();
    let mut index = 0;
    for row in rows {
        let bytes = serde_json::to_vec(&row)?.len() + 1;
        if overhead + bytes > 200_000 {
            return Err(invalid());
        }
        if pending.len() == MAX_BINDINGS_PER_CHUNK || size + bytes > 200_000 {
            result.push(chunk(index, false, std::mem::take(&mut pending)));
            index += 1;
            size = overhead;
        }
        size += bytes;
        pending.push(row);
    }
    result.push(chunk(index, true, pending));
    Ok(result)
}
pub(super) async fn bindings(broker: &FixtureBroker, mut socket: BrokerStream) -> io::Result<()> {
    let (mut rx, revision, rows) = {
        let state = broker.lock();
        (
            state.changes.subscribe(),
            state.revision,
            state.config.bindings.clone(),
        )
    };
    for frame in chunks(broker.epoch, revision, rows)? {
        send(&mut socket, &frame).await?;
        if matches!(frame, Workspace::Refused { .. }) {
            return Ok(());
        }
    }
    loop {
        match next_change(&mut socket, &mut rx).await? {
            Change::Workspace(event) => send(&mut socket, &event).await?,
            Change::Unavailable => return Err(invalid()),
            _ => {}
        }
    }
}
