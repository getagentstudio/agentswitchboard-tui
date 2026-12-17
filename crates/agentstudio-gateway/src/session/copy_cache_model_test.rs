//! Model-based Hegel campaign for the derived copy: any interleaving of attach, detach and
//! reopen, reads begun under one generation and completed after it moved on, fresh and
//! continuation completions, live changes, older runs, merges and in-flight charges, under
//! generated limits, leaves the cache agreeing with the reference model in `copy_cache_model`.

use std::{cell::RefCell, rc::Rc};

use hegel::{TestCase, generators as gs};

use super::*;
use crate::session::{
    copy_cache_model::{LiveFate, ModelCache, ModelItem, ModelPin},
    message_assembler::tests::user_item,
    seeded_campaign::run_seeded_campaign,
};
use agentstudio_gateway_contract::{
    session_contract::EndpointRef,
    session_read_wire::{DecimalPosition, SessionPosition},
};

const REACH: [&str; 18] = [
    "attachment opened",
    "last detach dropped the copy",
    "late completion discarded",
    "fresh pin stored",
    "continuation stored under its pin",
    "live change retained",
    "live change folded into unsent",
    "live change on screen ignored",
    "range turned dirty by the change bound",
    "dirty range restarted the older run",
    "older run served from the copy",
    "older run off the held pin or loaded edge started again",
    "stale ticket expired the older run",
    "newer retained change won the merge",
    "older retained change lost the merge",
    "in-flight bytes charged and released",
    "oldest unsent trimmed by the session bound",
    "least recently used copy evicted",
];

fn session(index: usize) -> SessionRef {
    SessionRef {
        endpoint: EndpointRef {
            service_id: "00000000-0000-4000-8000-000000000001".into(),
            endpoint_id: "claude-local".into(),
        },
        session_id: format!("s{index}"),
    }
}

fn position(event: u64) -> SessionPosition {
    SessionPosition::SavedHistory {
        history_id: "history-1".into(),
        event: DecimalPosition(event),
    }
}

struct Ticket {
    session: usize,
    generation: u64,
    real: CopyTicket,
}

struct CopyMachine {
    cache: SessionCopyCache,
    model: ModelCache,
    sessions: usize,
    tickets: Vec<Ticket>,
    charges: Vec<(InFlightCharge, usize, u64, u64)>,
    revision: u64,
    marks: Rc<RefCell<Vec<&'static str>>>,
}

impl CopyMachine {
    fn draw_session(&self, tc: &TestCase) -> usize {
        tc.draw(gs::integers::<usize>().max_value(self.sessions - 1))
    }

    /// A place the session's copy holds (retained or unsent) most of the time, else any place,
    /// so merges and live changes meet the items they are about.
    fn draw_place(&self, tc: &TestCase, session: usize) -> u64 {
        let held: Vec<u64> = self
            .model
            .sessions
            .get(&session)
            .map_or_else(Vec::new, |copy| {
                let retained = copy.unloaded.values().map(|(_, item)| item.place);
                let unsent = copy
                    .pin
                    .iter()
                    .flat_map(|pin| pin.unsent.iter().map(|item| item.place));
                retained.chain(unsent).collect()
            });
        if !held.is_empty() && tc.draw(gs::weighted_booleans(0.6)) {
            return tc.draw(gs::sampled_from(held));
        }
        tc.draw(gs::integers::<u64>().min_value(1).max_value(70))
    }

    fn draw_ticket(&self, tc: &TestCase) -> usize {
        tc.assume(!self.tickets.is_empty());
        tc.draw(gs::integers::<usize>().max_value(self.tickets.len() - 1))
    }

    /// A user item at `place` with a body unique to this revision and a drawn size.
    fn draw_item(&mut self, tc: &TestCase, place: u64) -> (ModelItem, ViewedItem) {
        self.revision += 1;
        let pad = "p".repeat(tc.draw(gs::integers::<usize>().max_value(400)));
        let raw = user_item(
            &format!("i{place}"),
            place,
            &format!("r{}{pad}", self.revision),
        );
        let model = ModelItem {
            id: format!("i{place}"),
            place,
            bytes: raw.byte_len() as u64,
            raw: raw.as_str().to_owned(),
        };
        (model, ViewedItem::read(raw).unwrap())
    }

    fn draw_unsent(&mut self, tc: &TestCase, below: u64) -> (Vec<ModelItem>, Vec<ViewedItem>) {
        let count = tc
            .draw(gs::integers::<u64>().max_value(6))
            .min(below.saturating_sub(1));
        let mut places: Vec<u64> = (1..below).rev().collect();
        places.truncate(usize::try_from(count).unwrap());
        places
            .into_iter()
            .map(|place| self.draw_item(tc, place))
            .unzip()
    }

    fn mark(&self, label: &'static str) {
        self.marks.borrow_mut().push(label);
    }

    fn check_counters(&self) {
        assert_eq!(
            self.cache.counters(),
            self.model.counters(),
            "cache and model disagree"
        );
    }

    fn mark_bounds(&self, events: crate::session::copy_cache_model::BoundEvents) {
        if events.trimmed_unsent {
            self.mark("oldest unsent trimmed by the session bound");
        }
        if events.evicted {
            self.mark("least recently used copy evicted");
        }
    }

    fn complete(&mut self, tc: &TestCase, fresh: bool) {
        let ticket = self.draw_ticket(tc);
        let (session, generation) = self
            .tickets
            .get(ticket)
            .map(|t| (t.session, t.generation))
            .unwrap();
        let held = self
            .model
            .sessions
            .get(&session)
            .and_then(|copy| copy.pin.clone());
        let as_of = if fresh {
            tc.draw(gs::integers::<u64>().min_value(1).max_value(200))
        } else {
            held.as_ref().map_or(1, |pin| pin.as_of)
        };
        let pin_id = match (&held, fresh || tc.draw(gs::weighted_booleans(0.2))) {
            (Some(pin), false) => pin.pin_id.clone(),
            _ => format!("pin-{as_of}"),
        };
        let newest_place = tc.draw(gs::integers::<u64>().min_value(20).max_value(60));
        let loaded_oldest = tc.draw(gs::integers::<u64>().min_value(1).max_value(newest_place));
        let (unsent_model, unsent) = self.draw_unsent(tc, loaded_oldest);
        let source_exhausted = tc.draw(gs::booleans());
        let sent: Vec<String> = tc
            .draw(gs::vecs(gs::integers::<u64>().min_value(1).max_value(60)).max_size(4))
            .into_iter()
            .map(|place| format!("i{place}"))
            .collect();
        let before = self.cache.counters();
        let outcome = self.cache.complete_read(
            &self.tickets.get(ticket).unwrap().real,
            CompletedRead {
                pin_id: pin_id.clone(),
                as_of: position(as_of),
                newest_place: fresh.then_some(newest_place),
                loaded_oldest_place: Some(loaded_oldest),
                unsent_newest_first: unsent,
                source_exhausted,
                sent_item_ids: sent.clone(),
                fresh_pin: fresh,
            },
        );
        let Some(copy) = self.model.live(session, generation) else {
            assert_eq!(outcome, Err(LateCompletion));
            assert_eq!(
                self.cache.counters(),
                before,
                "a late completion changed the copy"
            );
            self.mark("late completion discarded");
            return;
        };
        assert_eq!(outcome, Ok(()));
        let continued = if fresh {
            // The new cut includes changes saved at or before it and loads its own range.
            copy.unloaded
                .retain(|_, (sequence, item)| *sequence > as_of && item.place < loaded_oldest);
            copy.dirty = false;
            copy.pin = Some(ModelPin {
                pin_id,
                as_of,
                newest_place,
                loaded_oldest: Some(loaded_oldest),
                unsent: unsent_model,
                source_exhausted,
            });
            false
        } else if let Some(pin) = copy.pin.as_mut().filter(|pin| pin.pin_id == pin_id) {
            pin.loaded_oldest = Some(
                pin.loaded_oldest
                    .map_or(loaded_oldest, |held| held.min(loaded_oldest)),
            );
            pin.unsent = unsent_model;
            pin.source_exhausted = source_exhausted;
            // Only a page sent under the held pin puts those changes on its screen.
            for id in &sent {
                copy.unloaded.remove(id);
            }
            true
        } else {
            false
        };
        let events = self.model.enforce(session);
        self.check_counters();
        self.mark_bounds(events);
        if fresh {
            self.mark("fresh pin stored");
        } else if continued {
            self.mark("continuation stored under its pin");
        }
    }
}

#[hegel::state_machine]
impl CopyMachine {
    #[rule]
    fn attach(&mut self, tc: TestCase) {
        let session = self.draw_session(&tc);
        self.cache.attach(&self::session(session));
        self.model.attach(session);
        self.check_counters();
        self.mark("attachment opened");
    }

    #[rule]
    fn detach(&mut self, tc: TestCase) {
        let session = self.draw_session(&tc);
        self.cache.detach(&self::session(session));
        let closed = self.model.detach(session);
        self.check_counters();
        if closed {
            self.mark("last detach dropped the copy");
        }
    }

    #[rule]
    fn begin_read(&mut self, tc: TestCase) {
        let session = self.draw_session(&tc);
        let real = self.cache.begin_read(&self::session(session));
        let generation = self.model.touch(session);
        if self.tickets.len() == 8 {
            self.tickets.remove(0);
        }
        self.tickets.push(Ticket {
            session,
            generation,
            real,
        });
        self.check_counters();
    }

    #[rule]
    fn complete_fresh(&mut self, tc: TestCase) {
        self.complete(&tc, true);
    }

    #[rule]
    fn complete_continuation(&mut self, tc: TestCase) {
        self.complete(&tc, false);
    }

    #[rule]
    fn live_change(&mut self, tc: TestCase) {
        let session = self.draw_session(&tc);
        let pin = self
            .model
            .sessions
            .get(&session)
            .and_then(|copy| copy.pin.clone());
        // Mostly aim after the pin and below the loaded range, where changes are retained.
        let (sequence, place) = match pin {
            Some(pin) if tc.draw(gs::weighted_booleans(0.7)) => {
                let sequence =
                    pin.as_of + tc.draw(gs::integers::<u64>().min_value(1).max_value(50));
                let below = pin.loaded_oldest.unwrap_or(1).saturating_sub(1);
                let place = if below >= 1 && tc.draw(gs::booleans()) {
                    tc.draw(gs::integers::<u64>().min_value(1).max_value(below))
                } else {
                    self.draw_place(&tc, session)
                };
                (sequence, place)
            }
            _ => (
                tc.draw(gs::integers::<u64>().min_value(1).max_value(300)),
                self.draw_place(&tc, session),
            ),
        };
        let (model, viewed) = self.draw_item(&tc, place);
        self.cache
            .apply_live(&self::session(session), sequence, &viewed.item);
        let fate = self.model.apply_live(session, sequence, model);
        self.check_counters();
        match fate {
            LiveFate::Retained => self.mark("live change retained"),
            LiveFate::FoldedIntoUnsent => self.mark("live change folded into unsent"),
            LiveFate::OnScreen => self.mark("live change on screen ignored"),
            LiveFate::RangeDirty => self.mark("range turned dirty by the change bound"),
            LiveFate::NoPin | LiveFate::OutsidePin => {}
        }
    }

    #[rule]
    fn older_run(&mut self, tc: TestCase) {
        let ticket = self.draw_ticket(&tc);
        let Ticket {
            session,
            generation,
            real,
        } = self.tickets.get(ticket).unwrap();
        let (session, generation) = (*session, *generation);
        let held = self
            .model
            .sessions
            .get(&session)
            .and_then(|copy| copy.pin.clone());
        let pin_id = match &held {
            Some(pin) if tc.draw(gs::weighted_booleans(0.8)) => pin.pin_id.clone(),
            _ => "pin-elsewhere".to_owned(),
        };
        // Mostly continue from the loaded edge, as a screen does; sometimes from anywhere.
        let edge = held.as_ref().and_then(|pin| pin.loaded_oldest);
        let before = match edge {
            Some(edge) if tc.draw(gs::weighted_booleans(0.7)) => edge,
            _ => tc.draw(gs::integers::<u64>().min_value(1).max_value(70)),
        };
        let got = self.cache.older_run(real, &pin_id, before);
        let Some(copy) = self.model.live(session, generation) else {
            assert_eq!(got, Err(StartAgainReason::PinExpired));
            self.mark("stale ticket expired the older run");
            return;
        };
        if copy.dirty {
            copy.pin = None;
            copy.unloaded.clear();
            copy.dirty = false;
            assert_eq!(got, Err(StartAgainReason::RangeDirty));
            self.check_counters();
            self.mark("dirty range restarted the older run");
            return;
        }
        let continues = |pin: &&ModelPin| pin.pin_id == pin_id && pin.loaded_oldest == Some(before);
        match copy.pin.as_ref().filter(continues) {
            Some(pin) => {
                let run = got.unwrap();
                let items: Vec<&ModelItem> = pin
                    .unsent
                    .iter()
                    .filter(|item| item.place < before)
                    .collect();
                let got_items: Vec<(u64, &str)> = run
                    .items_newest_first
                    .iter()
                    .map(|item| (item.view.order, item.item.as_str()))
                    .collect();
                let want: Vec<(u64, &str)> = items
                    .iter()
                    .map(|item| (item.place, item.raw.as_str()))
                    .collect();
                assert_eq!(got_items, want);
                let resume = items.last().map_or(before, |item| item.place);
                assert_eq!(run.source_before, (!pin.source_exhausted).then_some(resume));
                assert_eq!(run.as_of, position(pin.as_of));
                self.mark("older run served from the copy");
            }
            None => {
                assert_eq!(got, Err(StartAgainReason::PinExpired));
                self.mark("older run off the held pin or loaded edge started again");
            }
        }
    }

    #[rule]
    fn merge(&mut self, tc: TestCase) {
        let ticket = self.draw_ticket(&tc);
        let session = self.tickets.get(ticket).unwrap().session;
        let retained: Vec<(u64, u64)> =
            self.model
                .sessions
                .get(&session)
                .map_or_else(Vec::new, |copy| {
                    copy.unloaded
                        .values()
                        .map(|(sequence, item)| (*sequence, item.place))
                        .collect()
                });
        // Mostly read a retained item as of an event just before or after its change.
        let (as_of_event, place) = if !retained.is_empty() && tc.draw(gs::weighted_booleans(0.7)) {
            let (sequence, place) = tc.draw(gs::sampled_from(retained));
            let low = sequence.saturating_sub(3).max(1);
            (
                tc.draw(gs::integers::<u64>().min_value(low).max_value(sequence + 3)),
                place,
            )
        } else {
            (
                tc.draw(gs::integers::<u64>().min_value(1).max_value(300)),
                self.draw_place(&tc, session),
            )
        };
        let (_, page_body) = self.draw_item(&tc, place);
        let Ticket {
            session,
            generation,
            real,
        } = self.tickets.get(ticket).unwrap();
        let merged = self
            .cache
            .merge_retained(real, as_of_event, page_body.clone());
        let retained = self
            .model
            .live(*session, *generation)
            .and_then(|copy| copy.unloaded.get(&format!("i{place}")).cloned());
        match retained {
            Some((sequence, change)) if sequence > as_of_event => {
                assert_eq!(merged.item.as_str(), change.raw);
                self.mark("newer retained change won the merge");
            }
            Some(_) => {
                assert_eq!(merged.item.as_str(), page_body.item.as_str());
                self.mark("older retained change lost the merge");
            }
            None => assert_eq!(merged.item.as_str(), page_body.item.as_str()),
        }
    }

    #[rule]
    fn charge(&mut self, tc: TestCase) {
        let ticket = self.draw_ticket(&tc);
        let bytes = tc.draw(gs::integers::<u64>().max_value(3_000));
        let Ticket {
            session,
            generation,
            real,
        } = self.tickets.get(ticket).unwrap();
        let (session, generation) = (*session, *generation);
        let charge = self.cache.charge_in_flight(real, bytes);
        let charged = self.model.charge(session, generation, bytes);
        self.charges.push((charge, session, generation, charged));
        self.check_counters();
    }

    #[rule]
    fn release(&mut self, tc: TestCase) {
        tc.assume(!self.charges.is_empty());
        let at = tc.draw(gs::integers::<usize>().max_value(self.charges.len() - 1));
        let (charge, session, generation, charged) = self.charges.remove(at);
        drop(charge);
        self.model.release(session, generation, charged);
        self.check_counters();
        if charged > 0 {
            self.mark("in-flight bytes charged and released");
        }
    }

    /// With no read holding in-flight bytes, the copy never exceeds the global bound, and its
    /// peak never trails its current size.
    #[invariant]
    fn bounded_and_peaked(&self, _: TestCase) {
        let counters = self.cache.counters();
        assert!(counters.copy_bytes_peak >= counters.copy_bytes_current);
        if self.charges.is_empty() {
            assert!(counters.copy_bytes_current <= self.cache.limits().global_bytes);
        }
    }
}

/// Any rule sequence under any valid limits keeps the cache equal to the reference model and
/// within its bounds; late completions, dirty ranges and evictions behave as the model says.
#[test]
fn any_lifecycle_keeps_the_copy_equal_to_its_model_and_within_bounds() {
    run_seeded_campaign("copy cache model", &REACH, 150, |case, reach| {
        let session_bytes = case.draw(gs::integers::<u64>().min_value(300).max_value(5_000));
        let limits = CopyLimits {
            session_bytes,
            global_bytes: case.draw(
                gs::integers::<u64>()
                    .min_value(session_bytes)
                    .max_value(session_bytes * 3),
            ),
            unloaded_changes: case.draw(gs::integers::<u64>().min_value(1).max_value(5)),
            unloaded_change_bytes: case.draw(gs::integers::<u64>().min_value(150).max_value(2_500)),
        };
        let marks = Rc::new(RefCell::new(Vec::new()));
        let machine = CopyMachine {
            cache: SessionCopyCache::new(limits),
            model: ModelCache::new(limits),
            sessions: case.draw(gs::integers::<usize>().min_value(1).max_value(3)),
            tickets: Vec::new(),
            charges: Vec::new(),
            revision: 0,
            marks: marks.clone(),
        };
        hegel::stateful::machine(machine)
            .steps(60)
            .run(case.clone());
        for label in marks.borrow().iter() {
            reach.mark(label);
        }
    });
}
