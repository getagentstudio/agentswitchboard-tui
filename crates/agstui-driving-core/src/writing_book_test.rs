use super::*;
use crate::fixtures::{other, target};
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::generators as gs;

#[test]
fn wrong_editor_or_stale_receipt_never_consumes_a_return() {
    let mut book = WritingBook::default();
    let dest = Destination::Chat(target());
    let id = book
        .offer(dest.clone(), "item".into(), "old".into(), None)
        .unwrap();
    assert!(!book.confirm(&Destination::Chat(other()), id, "old"));
    assert!(!book.confirm(&dest, id, "different"));
    assert_eq!(book.waiting(&dest).unwrap().text, "old");
    assert!(book.confirm(&dest, id, "old"));
    assert!(!book.confirm(&dest, id, "old"));
    assert_eq!(
        book.offer(dest.clone(), "item".into(), "old".into(), None),
        None
    );
    assert!(book.waiting(&dest).is_none());
}

#[test]
fn two_identical_returns_have_separate_receipts_and_do_not_steal_the_editor() {
    let mut book = WritingBook::default();
    let dest = Destination::Chat(target());
    let first = book
        .offer(dest.clone(), "pull-1".into(), "text".into(), None)
        .unwrap();
    let second = book
        .offer(dest.clone(), "pull-2".into(), "text".into(), None)
        .unwrap();
    assert!(
        !book.confirm(&dest, second, "text"),
        "only the offered revision can be acknowledged"
    );
    assert_eq!(book.waiting(&dest).unwrap().revision, first);
    assert!(book.confirm(&dest, first, "text"));
    assert_eq!(book.waiting(&dest).unwrap().revision, second);
    assert!(!book.confirm(&dest, first, "text"));
    assert!(book.confirm(&dest, second, "text"));
}

#[test]
fn reopening_keeps_the_active_draft_ahead_of_a_waiting_pull_back() {
    let mut book = WritingBook::default();
    let dest = Destination::Chat(target());
    let pulled = book
        .offer(dest.clone(), "pull".into(), "older".into(), None)
        .unwrap();
    let parked = book
        .park(
            dest.clone(),
            EditorDraft {
                prompt: serde_json::json!({"text":"still typing"}),
                cursor: 3,
            },
        )
        .unwrap();
    assert_eq!(book.waiting(&dest).unwrap().revision, parked);
    assert!(!book.confirm(&dest, pulled, "older"));
    assert!(book.confirm(&dest, parked, "still typing"));
    assert!(book.confirm(&dest, pulled, "older"));
}

#[test]
fn generated_history_preserves_each_text_in_one_destination() {
    let mut reach = ReachTracker::new(&[
        "writing",
        "held",
        "submitted",
        "uncertain",
        "accepted",
        "refused",
        "returned",
        "restored",
        "switch",
        "covered",
        "pull",
        "other editor",
    ]);
    hegel::Hegel::new(|case| {
        let destinations = [
            Destination::Home,
            Destination::Chat(target()),
            Destination::Chat(other()),
        ];
        let mut current = 0;
        let mut covered = false;
        let mut book = WritingBook::default();
        let mut expected = Vec::new();
        let mut trace = Vec::new();
        let count = case.draw(gs::integers::<usize>().min_value(1).max_value(80));
        for turn in 0..count {
            let action = case.draw(gs::integers::<u8>().max_value(10));
            let dest = destinations[current].clone();
            let index =
                case.draw(gs::integers::<usize>().max_value(expected.len().saturating_sub(1)));
            let text = format!("draft-{turn}-{}", case.draw(gs::integers::<u64>()));
            let operation = format!("request-{turn}");
            trace.push((action, index, current, covered));
            match action {
                0 | 1 => {
                    let revision = book.begin(dest.clone(), text.clone());
                    expected.push((revision, dest, text, Phase::Writing));
                }
                2 => {
                    let revision = book
                        .offer(dest.clone(), operation, text.clone(), None)
                        .unwrap();
                    expected.push((revision, dest, text, Phase::Returned));
                    reach.mark("pull");
                }
                3 => {
                    current = (current + 1) % 3;
                    reach.mark("switch");
                }
                4 => {
                    covered = !covered;
                    if covered {
                        reach.mark("covered");
                    }
                }
                5 => {
                    current = (current + 2) % 3;
                    reach.mark("other editor");
                }
                _ => {
                    let offered = expected
                        .iter()
                        .find(|(_, where_, _, state)| where_ == &dest && *state == Phase::Returned)
                        .map(|(revision, _, _, _)| *revision);
                    if let Some((revision, owner, body, phase)) = expected.get_mut(index) {
                        let transition = match (*phase, action) {
                            (Phase::Writing, 6) => Some((Change::Hold, Phase::Held)),
                            (Phase::Held, 7) => Some((Change::Send, Phase::Submitted)),
                            (Phase::Submitted, 8) => Some((Change::LoseReply, Phase::Uncertain)),
                            (Phase::Submitted | Phase::Uncertain, 9) => {
                                Some((Change::Accept, Phase::Accepted))
                            }
                            (Phase::Submitted | Phase::Uncertain, 10) => {
                                Some((Change::Refuse, Phase::Refused))
                            }
                            (Phase::Refused, _) => Some((Change::Return, Phase::Returned)),
                            (Phase::Returned, _) => {
                                if !covered {
                                    let delivered = book.confirm(&dest, *revision, body);
                                    assert_eq!(
                                        delivered,
                                        owner == &dest && offered == Some(*revision),
                                        "{trace:?}"
                                    );
                                    if delivered {
                                        *phase = Phase::Restored;
                                    }
                                }
                                None
                            }
                            _ => None,
                        };
                        if let Some((event, next)) = transition {
                            assert!(book.change(*revision, event), "{trace:?}");
                            *phase = next;
                        }
                    }
                }
            }
            assert_eq!(expected.len(), book.records.len(), "{trace:?}");
            for (revision, owner, body, state) in &expected {
                let record = book.records.get(revision).unwrap();
                assert_eq!(
                    (&record.destination, record.phase),
                    (owner, *state),
                    "{trace:?}"
                );
                if matches!(state, Phase::Accepted | Phase::Restored) {
                    assert!(record.text.is_empty(), "{trace:?}");
                } else {
                    assert_eq!(&record.text, body, "{trace:?}");
                }
                reach.mark(state.state_tag());
            }
        }
    })
    .settings(campaign_settings("agstui_driving_core", 2048))
    .run();
    eprintln!("{reach:?}");
    reach.assert_all_reached();
}

// Unlike the transition-table campaign, follow the actual API used by the
// transport. A restored row no longer owns text. Its editor must now own it.
#[test]
fn every_unaccepted_body_is_in_one_editor_or_one_recoverable_transfer() {
    let mut reach = ReachTracker::new(&[
        "type",
        "send",
        "park",
        "cover",
        "blocked retry",
        "accept",
        "refuse",
        "pull",
        "read back",
    ]);
    hegel::Hegel::new(|case| {
        let mut expected = BTreeMap::new();
        let mut book = WritingBook::default();
        let mut pending: Vec<(SessionRef, String, String)> = Vec::new();
        let mut editor: Option<String> = None;
        let mut active = target();
        let mut covered = false;
        let mut history = Vec::new();
        // Bound materialized work per generated history, including per-step inventory.
        let steps = case.draw(gs::integers::<u8>()).min(80);
        for step in 0..steps {
            let action = case.draw(gs::integers::<u8>().max_value(8));
            let dest = Destination::Chat(active.clone());
            let operation = format!("operation-{step}");
            let body = format!("draft-{step}-{}", case.draw(gs::integers::<u64>()));
            history.push((step, action, covered));
            match action {
                0 | 1 if editor.is_none() && !covered => {
                    expected.insert(body.clone(), dest);
                    editor = Some(body);
                    reach.mark("type");
                }
                2 if !covered => {
                    if let Some(text) = editor.take() {
                        assert!(book.submit(active.clone(), operation.clone(), text.clone()));
                        pending.push((active.clone(), operation, text));
                        reach.mark("send");
                    }
                }
                3 => {
                    if let Some(text) = editor.take() {
                        book.park(
                            dest,
                            EditorDraft {
                                prompt: serde_json::json!({"text": text}),
                                cursor: 0,
                            },
                        )
                        .unwrap();
                        reach.mark("park");
                    }
                    active = if active == target() {
                        other()
                    } else {
                        target()
                    };
                }
                4 => {
                    covered = !covered;
                    if covered {
                        reach.mark("cover");
                    }
                }
                5 => {
                    expected.insert(body.clone(), dest.clone());
                    book.offer(dest, operation, body, None).unwrap();
                    reach.mark("pull");
                }
                6..=8 if !pending.is_empty() => {
                    let index = case.draw(gs::integers::<usize>().max_value(pending.len() - 1));
                    let (owner, id, text) = pending.swap_remove(index);
                    match action {
                        6 => {
                            book.settle(&owner, &id, Delivery::Uncertain);
                            assert!(
                                !book.submit(owner.clone(), operation, text.clone()),
                                "{history:?}"
                            );
                            pending.push((owner, id, text));
                            reach.mark("blocked retry");
                        }
                        7 => {
                            book.settle(&owner, &id, Delivery::Accepted);
                            assert_eq!(expected.remove(&text), Some(Destination::Chat(owner)));
                            reach.mark("accept");
                        }
                        _ => {
                            book.settle(&owner, &id, Delivery::Refused);
                            book.offer(Destination::Chat(owner), id, text, Some("refused".into()))
                                .unwrap();
                            reach.mark("refuse");
                        }
                    }
                }
                _ => {}
            }
            let dest = Destination::Chat(active.clone());
            if !covered
                && editor.is_none()
                && let Some(row) = book.waiting(&dest).cloned()
            {
                assert!(book.confirm(&dest, row.revision, &row.text), "{history:?}");
                editor = Some(row.text);
                reach.mark("read back");
            }
            let mut missing = expected.clone();
            if let Some(text) = &editor {
                assert_eq!(missing.remove(text), Some(dest), "{history:?}");
            }
            for row in book.records.values().filter(|r| !r.text.is_empty()) {
                assert_eq!(
                    missing.remove(&row.text).as_ref(),
                    Some(&row.destination),
                    "{history:?}"
                );
                match row.phase {
                    Phase::Submitted | Phase::Uncertain => {
                        assert!(
                            pending
                                .iter()
                                .any(|(owner, id, text)| row.operation.as_ref() == Some(id)
                                    && text == &row.text
                                    && row.destination == Destination::Chat(owner.clone())),
                            "{history:?}"
                        );
                    }
                    Phase::Returned => assert!(book.waiting(&row.destination).is_some()),
                    other => panic!("stranded in {other:?}: {history:?}"),
                }
            }
            assert!(missing.is_empty(), "{missing:?}: {history:?}");
        }
    })
    .settings(campaign_settings("writing transfers", 2048))
    .run();
    eprintln!("{reach:?}");
    reach.assert_all_reached();
}
