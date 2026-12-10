//! The daemon link's side of its source's hooks (M10): answers that arrive
//! later, live events and endings aimed at one connection, and the cancels
//! the source is owed for every read and follow the link stops. A child of
//! `daemon_link`, so it works on the link's own state.

use agentstudio_link_wire::{FollowEnd, FollowPiece, LinkMessage, RouterFrame, SessionRef};

use super::{DaemonLink, DaemonStream};
use crate::daemon_source::{
    FollowKey, ReadKey, ScriptedSource, SourceEvent, SourcePage, UpstreamCancel,
};

impl DaemonLink {
    /// The source is owed a cancel for the read on `stream_id`, if it serves
    /// one.
    pub(super) fn cancel_upstream_read(&mut self, stream_id: u64) {
        self.awaiting_answer.remove(&stream_id);
        if let Some(DaemonStream::ServingPage(request)) = self.streams.get(&stream_id) {
            self.upstream_cancels.push(UpstreamCancel::Read(ReadKey {
                link: self.serial,
                request: *request,
            }));
        }
    }

    /// The source is owed a cancel for this connection's follow of `session`.
    pub(super) fn cancel_upstream_follow(&mut self, session: SessionRef) {
        self.upstream_cancels
            .push(UpstreamCancel::Follow(FollowKey {
                link: self.serial,
                session,
            }));
    }

    /// The follow lane on `stream_id`, if any, is stopping: the source is
    /// owed a cancel for it.
    pub(super) fn cancel_upstream_follow_on_stream(&mut self, stream_id: u64) {
        let sessions: Vec<SessionRef> = self
            .follow_lanes
            .iter()
            .filter(|(_, (lane_stream, _))| *lane_stream == stream_id)
            .map(|(session, _)| session.clone())
            .collect();
        for session in sessions {
            self.cancel_upstream_follow(session);
        }
    }

    /// Tells the source every cancel it is owed, in the order they arose.
    pub(super) fn deliver_upstream_cancels(&mut self, source: &mut dyn ScriptedSource) {
        for cancel in std::mem::take(&mut self.upstream_cancels) {
            cancel.deliver(source);
        }
    }

    /// The answer to a read this connection's source answered later. It is
    /// written only on the stream still waiting for it: a read stopped since
    /// (cancelled, cut, or its connection gone) takes nothing.
    pub(super) fn answer_page(&mut self, read: ReadKey, page: SourcePage) {
        if read.link != self.serial {
            return;
        }
        let Some(stream_id) = self.serving_stream(read.request) else {
            return;
        };
        if self.awaiting_answer.remove(&stream_id) {
            self.write_page_answer(stream_id, page);
        }
    }

    /// A live event for this connection's follow, if `follow` names it.
    pub(super) fn live_on(&mut self, follow: &FollowKey, event: SourceEvent) {
        if follow.link == self.serial {
            self.live(&follow.session, event);
        }
    }

    /// An unsaved piece of live text for this connection's follow, if
    /// `follow` names it: written in the lane's frame order, with no event
    /// number (R7).
    pub(super) fn piece_on(&mut self, follow: &FollowKey, frame: RouterFrame) {
        if follow.link == self.serial {
            self.write_live(&follow.session, |frame_count| {
                LinkMessage::FollowPiece(FollowPiece { frame_count, frame })
            });
        }
    }

    /// The session stream ended this connection's follow, if `follow` names
    /// it: the ending is written and the stream finishes once it drains.
    pub(super) fn end_follow_on(&mut self, follow: &FollowKey, end: FollowEnd) {
        if follow.link != self.serial {
            return;
        }
        if let Some((stream_id, _)) = self.follow_lanes.remove(&follow.session) {
            let bytes = self.encode(LinkMessage::FollowEnd(end));
            self.offers.enqueue(stream_id, bytes);
            self.finish_after_drain.insert(stream_id);
        }
    }

    /// The connection closed: every read and follow it served is stopped,
    /// and the source is told at once (R9: a connection ending ends the
    /// attempt and what it held).
    pub fn connection_closed(&mut self, source: &mut dyn ScriptedSource) {
        let serving: Vec<u64> = self
            .streams
            .iter()
            .filter(|(_, stream)| matches!(stream, DaemonStream::ServingPage(_)))
            .map(|(stream_id, _)| *stream_id)
            .collect();
        for stream_id in serving {
            self.cancel_upstream_read(stream_id);
            self.streams.insert(stream_id, DaemonStream::Refused);
        }
        for (session, _) in std::mem::take(&mut self.follow_lanes) {
            self.cancel_upstream_follow(session);
        }
        self.deliver_upstream_cancels(source);
    }
}
