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
        // A command already handed to the source is not called back: it was
        // sent once and its answer, if it comes, has nowhere to go (R42).
        self.awaiting_command.remove(&stream_id);
        if let Some(DaemonStream::ServingPage(request)) = self.streams.get(&stream_id) {
            self.upstream_cancels.push(UpstreamCancel::Read(ReadKey {
                link: self.serial,
                request: *request,
            }));
        }
    }

    /// The source is owed a cancel for this connection's follow of `session`
    /// on `stream_id`, and only that one: a newer follow of the session is on
    /// another stream.
    pub(super) fn cancel_upstream_follow(&mut self, session: SessionRef, stream_id: u64) {
        self.upstream_cancels
            .push(UpstreamCancel::Follow(FollowKey {
                link: self.serial,
                stream_id,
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
            self.cancel_upstream_follow(session, stream_id);
        }
    }

    /// True when `follow` is this connection's current follow of its session:
    /// anything a replaced or stopped follow's source still sends is dropped.
    fn is_current_follow(&self, follow: &FollowKey) -> bool {
        follow.link == self.serial
            && self
                .follow_lanes
                .get(&follow.session)
                .is_some_and(|(lane_stream, _)| *lane_stream == follow.stream_id)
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
        if self.is_current_follow(follow) {
            self.live(&follow.session, event);
        }
    }

    /// An unsaved piece of live text for this connection's follow, if
    /// `follow` names it: written in the lane's frame order, with no event
    /// number (R7).
    pub(super) fn piece_on(&mut self, follow: &FollowKey, frame: RouterFrame) {
        if self.is_current_follow(follow) {
            self.write_live(&follow.session, |frame_count| {
                LinkMessage::FollowPiece(FollowPiece { frame_count, frame })
            });
        }
    }

    /// The session stream ended this connection's follow, if `follow` names
    /// it: the ending is written and the stream finishes once it drains.
    pub(super) fn end_follow_on(&mut self, follow: &FollowKey, end: FollowEnd) {
        if !self.is_current_follow(follow) {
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
        }
        for (session, (stream_id, _)) in std::mem::take(&mut self.follow_lanes) {
            self.cancel_upstream_follow(session, stream_id);
        }
        // Commands with the source stay with it: the source lets go of them
        // in `connection_closed_on`, and nothing is sent again (R42).
        self.awaiting_command.clear();
        for stream in std::mem::take(&mut self.streams).into_keys() {
            self.offers.close_lane(stream);
            self.forget_read_fence(stream);
        }
        self.finish_after_drain.clear();
        self.direct_writes.clear();
        self.page_sessions.clear();
        self.update_tracked();
        self.deliver_upstream_cancels(source);
        source.connection_closed_on(self.serial);
    }
}
