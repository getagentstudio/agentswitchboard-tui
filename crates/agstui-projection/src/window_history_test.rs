//! The model addresses whole messages by ordinal in an append-only book.
//! It does not decode wire JSON or infer a retained range from the projection.
use crate::{
    ObservationDelta, OlderEdge, PageTicket, ProjectedItem, ProjectionLimits, SessionProjection,
    WindowDelta,
    fixtures::*,
    window_oracle::{Row, check_text, row},
};
use agentstudio_gateway_contract::{
    observation_records::{EndReason, SessionObservation},
    session_read_wire::{DecimalPosition, PageEdge, PageSelector, ReadPageReply, SessionPosition},
};
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::generators as gs;
use std::ops::Range;

const LABELS: &[&str] = &[
    "untracked_addition_after_fresh_cut_ignored",
    "fresh_cut_ignores_live_piece",
    "fresh_cut_replays_live_item",
    "fresh_cut_failure_keeps_dirty",
    "gap_during_fresh_cut",
    "open",
    "newest",
    "around",
    "depth_600",
    "cancel",
    "fail",
    "stale_publish",
    "stale_open",
    "older",
    "live_evicted_blocks_older",
    "live_evicted_cancels_in_flight_older",
    "in_range_missing_needs_fresh_cut",
    "forward_tolerant_item_fallback",
    "live_piece_during_older",
    "gap_during_older",
    "revoked_during_older",
    "continue_during_older",
    "unseen_newer",
    "live_preserves_pin",
    "assistant_with_usage",
    "tool_call",
    "notice",
    "user",
];

struct Walk {
    projection: SessionProjection,
    book: Vec<Row>,
    visible: Range<usize>,
    limits: ProjectionLimits,
    open_id: u64,
    page_size: usize,
    revoked: bool,
    dirty: bool,
}

impl Walk {
    fn check(&self) {
        let p = &self.projection;
        assert_eq!(p.revoked(), self.revoked);
        assert_eq!(p.needs_fresh_cut(), self.dirty);
        assert!(p.messages().len() <= self.limits.max_retained_messages());
        assert!(p.retained_bytes() <= self.limits.max_retained_bytes());
        assert!(
            p.messages()
                .windows(2)
                .all(|w| w[0].position < w[1].position)
        );
        assert!(
            p.live_parts().map(|p| p.raw_byte_len).sum::<usize>()
                <= self.limits.max_live_piece_bytes()
        );
        for part in p.live_parts() {
            assert_eq!(part.text.as_str(), "safe");
        }
        if self.revoked {
            assert!(
                p.messages().is_empty() && p.live_parts().len() == 0 && p.in_flight().is_none()
            );
            assert_eq!(p.retained_bytes(), 0);
        }
        // Even after a gap the saved slice must survive, until a fresh page replaces it.
        let expected = &self.book[self.visible.clone()];
        assert_eq!(p.messages().len(), expected.len());
        let mut total = 0;
        for (actual, model) in p.messages().iter().zip(expected) {
            assert_eq!(actual.stable_id, model.id);
            assert_eq!(actual.position, DecimalPosition(model.order));
            let bytes = model
                .group
                .items
                .iter()
                .map(|i| i.byte_len())
                .sum::<usize>();
            assert_eq!(actual.estimated_bytes, bytes);
            total += bytes;
            assert_eq!(actual.items.len(), model.group.items.len());
            for item in &actual.items {
                check_text(item);
            }
        }
        assert_eq!(p.retained_bytes(), total);
    }

    fn publish_range(
        &mut self,
        ticket: PageTicket,
        range: Range<usize>,
        depth: Option<u32>,
        older: bool,
    ) {
        let groups = self.book[range.clone()]
            .iter()
            .map(|r| r.group.clone())
            .collect();
        let mut result = page(self.book[range.start].order, groups);
        if range.start == 0 {
            result.older = PageEdge::Exhausted;
        }
        if range.end < self.book.len() {
            result.newer = PageEdge::More {
                from: DecimalPosition(self.book[range.end - 1].order),
            };
        }
        result.hit_depth = depth;
        let delta = self.projection.publish(ticket, reply(result)).unwrap();
        let end = if older { self.visible.end } else { range.end };
        self.visible = range.start..end.min(range.start + self.limits.max_retained_messages());
        assert_eq!(
            self.projection.newer_trimmed(),
            self.visible.end < self.book.len()
        );
        if older {
            assert!(matches!(delta, WindowDelta::PrependedOlder { .. }));
        } else {
            assert!(matches!(delta, WindowDelta::Replaced { .. }));
            self.dirty = false;
        }
        self.check();
    }

    fn newest(&mut self, reach: &mut ReachTracker) {
        let (ticket, args) = self.projection.refresh_newest();
        assert_eq!(args.selector, PageSelector::Newest);
        self.check();
        self.publish_range(
            ticket,
            self.book.len() - self.page_size..self.book.len(),
            None,
            false,
        );
        reach.mark("newest");
    }

    fn stale(&mut self, ticket: PageTicket, reach: &mut ReachTracker) {
        let before = format!("{:?}", self.projection);
        assert_eq!(
            self.projection.publish(ticket, reply(users(1, 2))),
            Ok(WindowDelta::IgnoredStale)
        );
        assert_eq!(format!("{:?}", self.projection), before);
        self.check();
        reach.mark("stale_publish");
    }

    fn append(&mut self, reach: &mut ReachTracker) {
        let index = self.book.len();
        let next = row(index, 0, "safe\r");
        let item = next.group.items[0].clone();
        self.book.push(next);
        let delta = self
            .projection
            .apply_observation(self.open_id, live(item))
            .unwrap();
        if self.visible.end != index {
            assert_eq!(delta, ObservationDelta::UnseenNewerActivity);
            self.check();
            reach.mark("unseen_newer");
            return;
        }
        self.visible.end += 1;
        let evicted = self.visible.len() > self.limits.max_retained_messages();
        if evicted {
            self.visible.start += 1;
        }
        assert!(
            matches!(delta,ObservationDelta::ItemApplied{evicted_oldest_count,..} if evicted_oldest_count==usize::from(evicted))
        );
        if evicted {
            assert!(matches!(
                self.projection.older(),
                OlderEdge::LiveEvicted { .. }
            ));
            assert!(
                self.projection.request_older().is_none() && self.projection.in_flight().is_none()
            );
            self.check();
            reach.mark("live_evicted_blocks_older");
        } else {
            self.check();
        }
    }

    fn interleave_fresh(&mut self, selector: u8, outcome: u8, reach: &mut ReachTracker) {
        let failed = matches!(outcome, 1..=3);
        if failed {
            // A gap actually loses a row. Clearing dirty on request would let
            // the next live append jump across this row after a failed cut.
            self.book.push(row(self.book.len(), 0, "safe"));
            self.dirty = true;
            assert!(matches!(
                self.projection.apply_observation(self.open_id, gap()),
                Ok(ObservationDelta::NeedsFreshCut { .. })
            ));
            self.check();
        }
        let stale = outcome == 4;
        let streaming = !self.dirty && !stale;
        if streaming {
            let open = open_text("part", "safe");
            let delta = self.projection.apply_observation(self.open_id, open);
            assert!(matches!(
                delta.unwrap(),
                ObservationDelta::LivePieceUpdated { .. }
            ));
            self.check();
        }
        let around = selector == 1;
        let end = self.book.len() - usize::from(around);
        let start = end - self.page_size;
        let hit = hit(self.book[start].order);
        let (ticket, _) = match selector {
            0 => self.projection.refresh_newest(),
            1 => self.projection.request_around(hit),
            _ => self.projection.request_newest_through_hit(hit),
        };
        self.check();
        let mut snapshot = page(
            self.book[start].order,
            self.book[start..end]
                .iter()
                .map(|r| r.group.clone())
                .collect(),
        );
        // A group occupies at most three orders in the generated ten-order stride.
        let cut = self.book.last().unwrap().order + 2;
        snapshot.as_of = SessionPosition::SavedHistory {
            history_id: "h".into(),
            event: DecimalPosition(cut),
        };
        if around {
            snapshot.newer = PageEdge::More {
                from: DecimalPosition(self.book[end - 1].order),
            };
        }
        for frame in [addition("part", 2, 4, "b"), open_text("part", "safeb")] {
            assert_eq!(
                self.projection.apply_observation(self.open_id, frame),
                Ok(ObservationDelta::Ignored)
            );
            assert_eq!(self.projection.in_flight(), Some(&ticket));
            assert_eq!(self.projection.live_parts().len(), 0);
            self.check();
        }
        reach.mark("fresh_cut_ignores_live_piece");
        let next = row(self.book.len(), 0, "safe");
        assert!(next.order > cut);
        let mut event = live(next.group.items[0].clone());
        if let SessionObservation::Live { cursor, record } = &mut event {
            cursor.sequence = next.order;
            record.sequence = next.order;
        }
        self.book.push(next);
        assert_eq!(
            self.projection.apply_observation(self.open_id, event),
            Ok(ObservationDelta::Ignored)
        );
        self.check();
        if failed {
            match outcome {
                1 => assert!(self.projection.cancel_in_flight(ticket.clone())),
                2 => assert!(matches!(
                    self.projection
                        .fail_in_flight(ticket.clone(), "lost".into()),
                    WindowDelta::Notice(crate::ProjectionNotice::TransportFailed { .. })
                )),
                _ => assert_eq!(
                    self.projection.publish(
                        ticket.clone(),
                        ReadPageReply::HitExpired { target: target() }
                    ),
                    Ok(WindowDelta::Notice(crate::ProjectionNotice::HitExpired))
                ),
            }
            self.check();
            self.stale(ticket, reach);
            let after = row(self.book.len(), 0, "safe");
            let event = live(after.group.items[0].clone());
            self.book.push(after);
            assert_eq!(
                self.projection.apply_observation(self.open_id, event),
                Ok(ObservationDelta::Ignored)
            );
            self.check();
            reach.mark("fresh_cut_failure_keeps_dirty");
            return;
        }
        if stale {
            assert!(matches!(
                self.projection.apply_observation(self.open_id, gap()),
                Ok(ObservationDelta::NeedsFreshCut { .. })
            ));
            self.dirty = true;
            assert_eq!(self.projection.in_flight(), Some(&ticket));
            self.check();
        }
        let delta = self.projection.publish(ticket, reply(snapshot)).unwrap();
        assert!(
            matches!(delta,WindowDelta::Replaced{retained,..} if retained==self.projection.retained())
        );
        self.dirty = stale;
        self.visible = if stale || around {
            start..end
        } else {
            let tail = self.book.len();
            start.max(tail.saturating_sub(self.limits.max_retained_messages()))..tail
        };
        self.check();
        if streaming {
            let chunk = addition("part", 2, 5, "c");
            let delta = self.projection.apply_observation(self.open_id, chunk);
            assert_eq!(delta, Ok(ObservationDelta::Ignored));
            assert!(!self.projection.needs_fresh_cut());
            self.check();
            reach.mark("untracked_addition_after_fresh_cut_ignored");
        }
        if stale {
            assert_eq!(self.projection.older(), &OlderEdge::Exhausted);
            reach.mark("gap_during_fresh_cut");
        } else if !around {
            reach.mark("fresh_cut_replays_live_item");
        }
    }

    fn interleave(&mut self, choice: u8, reach: &mut ReachTracker) {
        self.newest(reach);
        let (ticket, args) = self.projection.request_older().unwrap();
        let start = self.visible.start;
        assert_eq!(
            args.selector,
            PageSelector::OlderThan {
                pin_id: "pin".into(),
                before: DecimalPosition(self.book[start].order)
            }
        );
        self.check();
        match choice {
            0 => {
                while self.visible.len() < self.limits.max_retained_messages() {
                    self.append(reach);
                    assert_eq!(self.projection.in_flight(), Some(&ticket));
                    reach.mark("live_preserves_pin");
                }
                self.append(reach);
                self.stale(ticket, reach);
                reach.mark("live_evicted_cancels_in_flight_older");
                return;
            }
            1 => {
                let delta = self
                    .projection
                    .apply_observation(self.open_id, open_text("x", "safe\x1b[31m"))
                    .unwrap();
                assert!(matches!(delta, ObservationDelta::LivePieceUpdated { .. }));
                assert_eq!(self.projection.live_parts().len(), 1);
                self.check();
                reach.mark("live_piece_during_older");
            }
            2 => {
                let delta = self
                    .projection
                    .apply_observation(self.open_id, gap())
                    .unwrap();
                assert!(matches!(delta, ObservationDelta::NeedsFreshCut { .. }));
                self.dirty = true;
                self.check();
                self.stale(ticket, reach);
                reach.mark("gap_during_older");
                return;
            }
            3 => {
                self.projection
                    .apply_observation(self.open_id, open_text("x", "safe"))
                    .unwrap();
                self.check();
                assert_eq!(self.projection.live_parts().len(), 1);
                self.projection
                    .apply_observation(
                        self.open_id,
                        SessionObservation::Ended(EndReason::NotAdmitted),
                    )
                    .unwrap();
                self.revoked = true;
                self.visible = 0..0;
                self.check();
                self.stale(ticket, reach);
                reach.mark("revoked_during_older");
                return;
            }
            4 => {
                let delta = self
                    .projection
                    .apply_observation(self.open_id, SessionObservation::Ended(EndReason::Continue))
                    .unwrap();
                assert!(matches!(
                    delta,
                    ObservationDelta::StreamEnded {
                        action: crate::StreamEndAction::ReconnectFromCursor,
                        ..
                    }
                ));
                self.check();
                reach.mark("continue_during_older");
            }
            5 => {
                let missing = user(self.book[start].order + 5, "absent");
                let delta = self
                    .projection
                    .apply_observation(self.open_id, live(missing))
                    .unwrap();
                assert!(matches!(delta, ObservationDelta::NeedsFreshCut { .. }));
                self.dirty = true;
                self.check();
                self.stale(ticket, reach);
                reach.mark("in_range_missing_needs_fresh_cut");
                return;
            }
            _ => {}
        }
        self.publish_range(ticket, start - self.page_size..start, None, true);
        reach.mark("older");
    }
}

#[test]
fn generated_window_matches_an_unbroken_slice_after_each_step() {
    let mut reach = ReachTracker::new(LABELS);
    hegel::Hegel::new(|case| {
        let size = case.draw(gs::integers::<usize>().min_value(2).max_value(8));
        let cap = case.draw(gs::integers::<usize>().min_value(size).max_value(12));
        let limits = ProjectionLimits::new(
            cap,
            1048576,
            u32::try_from(size).unwrap(),
            409600,
            600,
            1024,
        )
        .unwrap();
        let open_id = case.draw(gs::integers::<u64>().min_value(1).max_value(100000));
        let (projection, ticket, _) = SessionProjection::open(target(), open_id, limits).unwrap();
        let control = ["\r", "\x1b[0m", "\u{2068}", "\x1b]x\x07", "\u{0082}", "\0"]
            [case.draw(gs::integers::<usize>().max_value(5))];
        let text = format!("sa{control}fe");
        let mut book = Vec::new();
        for index in 0..32 {
            let flavor = case.draw(gs::integers::<u8>().max_value(4));
            book.push(row(index, flavor, &text));
        }
        let mut walk = Walk {
            projection,
            book,
            visible: 0..0,
            limits,
            open_id,
            page_size: size,
            revoked: false,
            dirty: false,
        };
        walk.check();
        reach.mark("open");
        walk.publish_range(ticket, 32 - size..32, None, false);
        for _ in 0..case.draw(gs::integers::<usize>().min_value(4).max_value(20)) {
            if walk.revoked {
                walk.open_id += 1;
                let (projection, ticket, _) =
                    SessionProjection::open(target(), walk.open_id, limits).unwrap();
                walk.projection = projection;
                walk.revoked = false;
                walk.check();
                let end = walk.book.len();
                walk.publish_range(ticket, end - size..end, None, false);
            }
            let choice = case.draw(gs::integers::<u8>().max_value(21));
            match choice {
                0..=6 => walk.interleave(choice, &mut reach),
                7 => {
                    let start = case.draw(
                        gs::integers::<usize>()
                            .min_value(1)
                            .max_value(walk.book.len() - size - 1),
                    );
                    let (ticket, _) = walk.projection.request_around(hit(walk.book[start].order));
                    walk.check();
                    walk.publish_range(ticket, start..start + size, None, false);
                    assert!(walk.projection.request_older().is_none());
                    reach.mark("around");
                    walk.append(&mut reach);
                }
                8..=10 => {
                    let (old, _) = walk.projection.refresh_newest();
                    walk.check();
                    match choice {
                        8 => {
                            assert!(walk.projection.cancel_in_flight(old.clone()));
                            walk.check();
                            reach.mark("cancel");
                        }
                        9 => {
                            assert!(matches!(
                                walk.projection.fail_in_flight(old.clone(), "lost".into()),
                                WindowDelta::Notice(
                                    crate::ProjectionNotice::TransportFailed { .. }
                                )
                            ));
                            walk.check();
                            reach.mark("fail");
                        }
                        _ => {
                            let (replacement, _) = walk.projection.refresh_newest();
                            walk.check();
                            walk.stale(old, &mut reach);
                            assert!(walk.projection.cancel_in_flight(replacement));
                            walk.check();
                            continue;
                        }
                    }
                    walk.stale(old, &mut reach);
                }
                11 => {
                    let before = format!("{:?}", walk.projection);
                    assert_eq!(
                        walk.projection.apply_observation(
                            walk.open_id - 1,
                            SessionObservation::Ended(EndReason::NotAdmitted)
                        ),
                        Ok(ObservationDelta::Ignored)
                    );
                    assert_eq!(format!("{:?}", walk.projection), before);
                    walk.check();
                    reach.mark("stale_open");
                }
                12 if walk.book.len() < 600 => {
                    for index in walk.book.len()..610 {
                        walk.book.push(row(index, 0, &text));
                    }
                    let (ticket, args) = walk
                        .projection
                        .request_newest_through_hit(hit(walk.book[10].order));
                    assert_eq!(args.message_limit, 600);
                    walk.check();
                    walk.publish_range(ticket, 10..610, Some(600), false);
                    reach.mark("depth_600");
                }
                13..=18 => {
                    // HitExpired belongs only to the two search selectors.
                    let min_selector = u8::from(choice == 16);
                    let selector =
                        case.draw(gs::integers::<u8>().min_value(min_selector).max_value(2));
                    walk.interleave_fresh(selector, choice - 13, &mut reach);
                }
                _ if !walk.dirty => walk.append(&mut reach),
                _ => walk.newest(&mut reach),
            }
            walk.check();
            for message in walk.projection.messages() {
                let label = match message.items.as_slice() {
                    [ProjectedItem::UserMessage { .. }] => "user",
                    [
                        ProjectedItem::AssistantMessage { .. },
                        ProjectedItem::AssistantThinking { .. },
                        ProjectedItem::Usage { .. },
                    ] => "assistant_with_usage",
                    [ProjectedItem::ToolCall(_)] => "tool_call",
                    [ProjectedItem::SessionNotice { .. }] => "notice",
                    [ProjectedItem::Unsupported { .. }] => "forward_tolerant_item_fallback",
                    _ => panic!("unexpected group {message:?}"),
                };
                reach.mark(label);
            }
        }
    })
    .settings(campaign_settings("agstui_projection_window", 256))
    .run();
    eprintln!("{reach:?}");
    reach.assert_all_reached();
}
