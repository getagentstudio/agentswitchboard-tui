use super::*;
use crate::session::message_assembler::tests::{assistant_item, user_item};
use agentstudio_gateway_contract::{
    session_contract::EndpointRef,
    session_read_wire::{DecimalPosition, SessionPosition},
};

fn session(id: &str) -> SessionRef {
    SessionRef {
        endpoint: EndpointRef {
            service_id: "00000000-0000-4000-8000-000000000001".into(),
            endpoint_id: "claude-local".into(),
        },
        session_id: id.into(),
    }
}

fn viewed(item: RawRouterItem) -> ViewedItem {
    ViewedItem::read(item).unwrap()
}

fn position(event: u64) -> SessionPosition {
    SessionPosition::SavedHistory {
        history_id: "history-1".into(),
        event: DecimalPosition(event),
    }
}

/// A fresh pin as of event 100 with places 51..=100 loaded and `unsent` places overread.
fn fresh_newest(cache: &SessionCopyCache, target: &SessionRef, unsent: &[u64], text: &str) {
    fresh_pin(cache, target, 51, unsent, text);
}

/// A fresh pin `pin-100` as of event 100: places `loaded_oldest..=100` are on screen.
fn fresh_pin(
    cache: &SessionCopyCache,
    target: &SessionRef,
    loaded_oldest: u64,
    unsent: &[u64],
    text: &str,
) {
    let ticket = cache.begin_read(target);
    cache
        .complete_read(
            &ticket,
            CompletedRead {
                pin_id: "pin-100".into(),
                as_of: position(100),
                newest_place: Some(100),
                loaded_oldest_place: Some(loaded_oldest),
                unsent_newest_first: unsent
                    .iter()
                    .map(|place| viewed(user_item(&format!("u{place}"), *place, text)))
                    .collect(),
                source_exhausted: false,
                sent_item_ids: Vec::new(),
                fresh_pin: true,
            },
        )
        .unwrap();
}

#[test]
fn late_completion_after_close_is_discarded_and_never_refills_the_copy() {
    let cache = SessionCopyCache::new(CopyLimits::CANDIDATE);
    let target = session("s1");
    cache.attach(&target);
    let ticket = cache.begin_read(&target);
    cache.detach(&target);
    assert_eq!(cache.counters().sessions_cached, 0);

    let late = cache.complete_read(
        &ticket,
        CompletedRead {
            pin_id: "pin-100".into(),
            as_of: position(100),
            newest_place: Some(100),
            loaded_oldest_place: Some(51),
            unsent_newest_first: vec![viewed(user_item("u50", 50, "late"))],
            source_exhausted: false,
            sent_item_ids: Vec::new(),
            fresh_pin: true,
        },
    );
    assert_eq!(late, Err(LateCompletion));
    assert_eq!(cache.counters().copy_bytes_current, 0);
    assert_eq!(cache.counters().sessions_cached, 0);

    // A new read of the reopened session is not confused with the retired generation.
    let reopened = cache.begin_read(&target);
    assert_ne!(reopened, ticket);
}

#[test]
fn closing_the_last_attachment_drops_copy_bytes_at_once() {
    let cache = SessionCopyCache::new(CopyLimits::CANDIDATE);
    let target = session("s1");
    cache.attach(&target);
    cache.attach(&target);
    fresh_newest(&cache, &target, &[50, 49, 48], "overread");
    assert!(cache.counters().copy_bytes_current > 0);
    cache.detach(&target);
    assert!(
        cache.counters().copy_bytes_current > 0,
        "one attachment still open"
    );
    cache.detach(&target);
    assert_eq!(cache.counters().copy_bytes_current, 0);
}

#[test]
fn in_flight_assembly_bytes_count_until_the_read_ends() {
    let cache = SessionCopyCache::new(CopyLimits::CANDIDATE);
    let target = session("s1");
    let ticket = cache.begin_read(&target);
    let charge = cache.charge_in_flight(&ticket, 4096);
    assert_eq!(cache.counters().copy_bytes_current, 4096);
    drop(charge);
    assert_eq!(cache.counters().copy_bytes_current, 0);
    assert_eq!(cache.counters().copy_bytes_peak, 4096);
}

#[test]
fn older_run_serves_unsent_items_and_continues_the_source_below_them() {
    let cache = SessionCopyCache::new(CopyLimits::CANDIDATE);
    let target = session("s1");
    fresh_newest(&cache, &target, &[50, 49, 48], "overread");
    let ticket = cache.begin_read(&target);
    let run = cache.older_run(&ticket, "pin-100", 51).unwrap();
    let places: Vec<u64> = run
        .items_newest_first
        .iter()
        .map(|item| item.view.order)
        .collect();
    assert_eq!(places, vec![50, 49, 48]);
    assert_eq!(run.source_before, Some(48));
}

#[test]
fn retained_change_newer_than_a_late_page_wins_and_older_one_does_not() {
    let cache = SessionCopyCache::new(CopyLimits::CANDIDATE);
    let target = session("s1");
    fresh_newest(&cache, &target, &[], "x");
    // An unloaded item (place 10, below the loaded range) changes live at event 120.
    cache.apply_live(&target, 120, &user_item("u10", 10, "edited live"));
    assert_eq!(cache.counters().unloaded_changes_current, 1);

    let ticket = cache.begin_read(&target);
    let late_page_body = viewed(user_item("u10", 10, "saved before the pin"));
    let merged = cache.merge_retained(&ticket, 100, late_page_body.clone());
    assert!(merged.item.as_str().contains("edited live"));
    let newer_page = cache.merge_retained(&ticket, 130, late_page_body);
    assert!(newer_page.item.as_str().contains("saved before the pin"));
}

#[test]
fn live_change_to_a_loaded_or_new_item_is_not_retained() {
    let cache = SessionCopyCache::new(CopyLimits::CANDIDATE);
    let target = session("s1");
    fresh_newest(&cache, &target, &[], "x");
    cache.apply_live(&target, 120, &user_item("u60", 60, "loaded"));
    cache.apply_live(&target, 121, &assistant_item("a200", 200, "g", 200, "new"));
    assert_eq!(cache.counters().unloaded_changes_current, 0);
}

#[test]
fn crossing_the_unloaded_change_bound_marks_the_range_dirty_and_retires_the_pin() {
    let limits = CopyLimits::CANDIDATE;
    let cache = SessionCopyCache::new(limits);
    let target = session("s1");
    // Only places 91..=100 are on screen, so places 1..=90 are unloaded.
    fresh_pin(&cache, &target, 91, &[], "x");
    for place in 1..=limits.unloaded_changes {
        cache.apply_live(
            &target,
            100 + place,
            &user_item(&format!("u{place}"), place, "e"),
        );
    }
    assert_eq!(
        cache.counters().unloaded_changes_current,
        limits.unloaded_changes
    );
    assert_eq!(cache.counters().dirty_ranges_marked_total, 0);

    cache.apply_live(&target, 500, &user_item("u90", 90, "one too many"));
    let counters = cache.counters();
    assert_eq!(counters.dirty_ranges_marked_total, 1);
    assert_eq!(
        counters.unloaded_changes_current, 0,
        "retained changes dropped"
    );

    // The old pin cannot continue: a drop-and-advance build would page stale bodies here.
    let ticket = cache.begin_read(&target);
    assert_eq!(
        cache.older_run(&ticket, "pin-100", 91),
        Err(StartAgainReason::RangeDirty)
    );
    // A fresh cut clears the dirty range.
    fresh_newest(&cache, &target, &[], "x");
    let ticket = cache.begin_read(&target);
    assert!(cache.older_run(&ticket, "pin-100", 51).is_ok());
}

#[test]
fn per_session_bound_trims_oldest_unsent_items_and_moves_the_source_resume_place() {
    let limits = CopyLimits {
        session_bytes: 2_000,
        ..CopyLimits::CANDIDATE
    };
    let cache = SessionCopyCache::new(limits);
    let target = session("s1");
    let text = "z".repeat(300);
    fresh_newest(&cache, &target, &[50, 49, 48, 47, 46, 45, 44, 43], &text);
    let counters = cache.counters();
    assert!(counters.copy_bytes_current <= limits.session_bytes);
    assert!(counters.copy_bytes_peak <= limits.session_bytes);
    let ticket = cache.begin_read(&target);
    let run = cache.older_run(&ticket, "pin-100", 51).unwrap();
    let oldest_kept = run.items_newest_first.last().unwrap().view.order;
    assert!(oldest_kept > 43, "the oldest unsent items were trimmed");
    assert_eq!(run.source_before, Some(oldest_kept));
}

/// Found by the model campaign: a live change folded into an overread item with a larger body
/// once skipped the bounds, growing the copy past them and leaving the peak behind.
#[test]
fn a_larger_live_body_folded_into_the_overread_still_answers_to_the_bounds() {
    let limits = CopyLimits {
        session_bytes: 1_500,
        global_bytes: 1_500,
        ..CopyLimits::CANDIDATE
    };
    let cache = SessionCopyCache::new(limits);
    let target = session("s1");
    fresh_newest(&cache, &target, &[50, 49], &"a".repeat(400));
    let small = cache.counters().copy_bytes_current;
    assert!(small <= limits.session_bytes);

    cache.apply_live(&target, 120, &user_item("u50", 50, &"b".repeat(1_400)));

    let counters = cache.counters();
    assert!(
        counters.copy_bytes_current <= limits.session_bytes,
        "{counters:?}"
    );
    assert!(counters.copy_bytes_peak >= counters.copy_bytes_current);
}

/// Found by the paging campaign: a live change folded into an overread item, then trimmed away
/// by the session bound, must still reach the page that re-reads that item from the source.
#[test]
fn a_live_change_folded_into_a_trimmed_overread_item_still_reaches_its_page() {
    let limits = CopyLimits {
        session_bytes: 1_100,
        ..CopyLimits::CANDIDATE
    };
    let cache = SessionCopyCache::new(limits);
    let target = session("s1");
    fresh_newest(&cache, &target, &[50, 49], &"a".repeat(300));

    cache.apply_live(&target, 120, &user_item("u49", 49, &"live".repeat(150)));

    let ticket = cache.begin_read(&target);
    let page_body = viewed(user_item("u49", 49, "saved as of the pin"));
    let merged = cache.merge_retained(&ticket, 100, page_body);
    assert!(
        merged.item.as_str().contains("livelive"),
        "{}",
        merged.item.as_str()
    );
}

/// From the adversarial review: an older page may only continue the copy's overread from the
/// place the screen actually loaded down to; any other `before` would skip messages.
#[test]
fn an_older_read_that_does_not_continue_the_loaded_range_starts_again() {
    let cache = SessionCopyCache::new(CopyLimits::CANDIDATE);
    let target = session("s1");
    fresh_newest(&cache, &target, &[50, 49, 48], "x");
    let older = cache.begin_read(&target);
    cache
        .complete_read(
            &older,
            CompletedRead {
                pin_id: "pin-100".into(),
                as_of: position(100),
                newest_place: None,
                loaded_oldest_place: Some(49),
                unsent_newest_first: vec![viewed(user_item("u48", 48, "x"))],
                source_exhausted: false,
                sent_item_ids: vec!["u50".into(), "u49".into()],
                fresh_pin: false,
            },
        )
        .unwrap();

    let retry = cache.begin_read(&target);
    assert_eq!(
        cache.older_run(&retry, "pin-100", 51),
        Err(StartAgainReason::PinExpired)
    );
    assert_eq!(
        cache
            .older_run(&retry, "pin-100", 49)
            .map(|run| run.items_newest_first.len()),
        Ok(1)
    );
}

/// From the adversarial review: once a dirty range retired the pin, every later read under it
/// starts again; none falls back to source bodies without the dropped changes.
#[test]
fn a_pin_the_copy_no_longer_holds_always_starts_again() {
    let limits = CopyLimits {
        unloaded_changes: 1,
        ..CopyLimits::CANDIDATE
    };
    let cache = SessionCopyCache::new(limits);
    let target = session("s1");
    fresh_pin(&cache, &target, 91, &[], "x");
    cache.apply_live(&target, 101, &user_item("u1", 1, "e"));
    cache.apply_live(&target, 102, &user_item("u2", 2, "e"));
    let ticket = cache.begin_read(&target);
    assert_eq!(
        cache.older_run(&ticket, "pin-100", 91),
        Err(StartAgainReason::RangeDirty)
    );
    assert_eq!(
        cache.older_run(&ticket, "pin-100", 91),
        Err(StartAgainReason::PinExpired)
    );
}

/// From the adversarial review: a read completing under a pin the copy already replaced must
/// not drop changes retained for the newer pin.
#[test]
fn a_completion_under_a_replaced_pin_keeps_the_newer_pins_changes() {
    let cache = SessionCopyCache::new(CopyLimits::CANDIDATE);
    let target = session("s1");
    fresh_newest(&cache, &target, &[], "x");
    let stale = cache.begin_read(&target);
    let fresh = cache.begin_read(&target);
    cache
        .complete_read(
            &fresh,
            CompletedRead {
                pin_id: "pin-200".into(),
                as_of: position(200),
                newest_place: Some(100),
                loaded_oldest_place: Some(51),
                unsent_newest_first: Vec::new(),
                source_exhausted: false,
                sent_item_ids: Vec::new(),
                fresh_pin: true,
            },
        )
        .unwrap();
    cache.apply_live(&target, 250, &user_item("u10", 10, "kept for pin-200"));

    cache
        .complete_read(
            &stale,
            CompletedRead {
                pin_id: "pin-100".into(),
                as_of: position(100),
                newest_place: None,
                loaded_oldest_place: Some(10),
                unsent_newest_first: Vec::new(),
                source_exhausted: false,
                sent_item_ids: vec!["u10".into()],
                fresh_pin: false,
            },
        )
        .unwrap();

    assert_eq!(cache.counters().unloaded_changes_current, 1);
    // The change kept is u10's own live body: a page under pin-200 that later carries u10
    // reads it in place of the as-of-pin body.
    let ticket = cache.begin_read(&target);
    let merged = cache.merge_retained(&ticket, 200, viewed(user_item("u10", 10, "saved")));
    assert_eq!(merged.view.id, "u10");
    assert_eq!(
        merged.item.as_str(),
        user_item("u10", 10, "kept for pin-200").as_str()
    );
}

/// From the adversarial review: a fresh cut keeps a change saved after it to an item it did not
/// load (it arrived while the read ran) and drops one the cut already includes.
#[test]
fn a_fresh_cut_keeps_only_changes_saved_after_it() {
    let cache = SessionCopyCache::new(CopyLimits::CANDIDATE);
    let target = session("s1");
    fresh_newest(&cache, &target, &[], "x");
    cache.apply_live(&target, 110, &user_item("u10", 10, "inside the new cut"));
    cache.apply_live(&target, 150, &user_item("u11", 11, "after the new cut"));
    let fresh = cache.begin_read(&target);
    cache
        .complete_read(
            &fresh,
            CompletedRead {
                pin_id: "pin-120".into(),
                as_of: position(120),
                newest_place: Some(100),
                loaded_oldest_place: Some(51),
                unsent_newest_first: Vec::new(),
                source_exhausted: false,
                sent_item_ids: Vec::new(),
                fresh_pin: true,
            },
        )
        .unwrap();

    let ticket = cache.begin_read(&target);
    let u11 = cache.merge_retained(&ticket, 120, viewed(user_item("u11", 11, "saved")));
    let u10 = cache.merge_retained(&ticket, 120, viewed(user_item("u10", 10, "saved")));
    assert!(u11.item.as_str().contains("after the new cut"));
    assert!(u10.item.as_str().contains("saved"));
    assert_eq!(cache.counters().unloaded_changes_current, 1);
}

#[test]
fn global_bound_evicts_least_recently_used_sessions() {
    let limits = CopyLimits {
        session_bytes: 4_000,
        global_bytes: 8_000,
        ..CopyLimits::CANDIDATE
    };
    let cache = SessionCopyCache::new(limits);
    let text = "w".repeat(1_000);
    let places: Vec<u64> = (40..=50).rev().collect();
    for name in ["s1", "s2", "s3"] {
        fresh_newest(&cache, &session(name), &places, &text);
    }
    let counters = cache.counters();
    assert!(counters.copy_bytes_current <= limits.global_bytes);
    assert!(
        counters.sessions_cached < 3,
        "the least recently used copy was evicted"
    );
    let ticket = cache.begin_read(&session("s3"));
    assert!(
        !cache
            .older_run(&ticket, "pin-100", 51)
            .unwrap()
            .items_newest_first
            .is_empty(),
        "the most recent session keeps its copy"
    );
}
