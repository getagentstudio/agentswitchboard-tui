use super::*;
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::generators as gs;

const WINDOW: usize = 4096;

fn credential(target: &PersonLinkUrl, token: u64) -> PersonUpgradeCredential {
    PersonUpgradeCredential::new(
        target.clone(),
        PersonBearerToken::parse(&token.to_string()).unwrap(),
    )
}

#[test]
fn spent_bearer_ledger_matches_bounded_fifo_reference_model() {
    let targets = ["first", "second"].map(|host| {
        PersonLinkUrl::parse(&format!(
            "wss://{host}.example/v1/organizations/01938a3e-7c2d-7a11-8b22-334455667731/ws/cli"
        ))
        .unwrap()
    });
    let mut reach = ReachTracker::new(&[
        "fresh_insert",
        "duplicate_rejected",
        "fifo_eviction",
        "evicted_reaccepted",
    ]);
    hegel::Hegel::new(|case| {
        let mut ledger = SpentBearerLedger::default();
        // The model stores token values, independently of the ledger's digests.
        let mut recent = VecDeque::new();
        let mut evicted = Vec::new();
        let mut next = case.draw(gs::integers::<u64>());
        let prefix = match case.draw(gs::integers::<u8>().max_value(5)) {
            0 => 0,
            1 => 1,
            2 => WINDOW - 1,
            3 => WINDOW,
            _ => case.draw(gs::integers::<usize>().max_value(WINDOW)),
        };
        // Consecutive distinct values build a real near-capacity history without
        // quadratic membership scans during setup.
        for _ in 0..prefix {
            drop(
                ledger
                    .reserve_for_dial(credential(&targets[0], next))
                    .unwrap(),
            );
            recent.push_back(next);
            next = next.wrapping_add(1);
        }
        for _ in 0..case.draw(gs::integers::<usize>().min_value(1).max_value(64)) {
            let url = &targets[case.draw(gs::integers::<usize>().max_value(1))];
            let token = match case.draw(gs::integers::<u8>().max_value(6)) {
                0 if !recent.is_empty() => recent[0],
                1 if !recent.is_empty() => *recent.back().unwrap(),
                2 if !recent.is_empty() => {
                    recent[case.draw(gs::integers::<usize>().max_value(recent.len() - 1))]
                }
                3 if !evicted.is_empty() => {
                    evicted[case.draw(gs::integers::<usize>().max_value(evicted.len() - 1))]
                }
                _ => {
                    let fresh = next;
                    next = next.wrapping_add(1);
                    fresh
                }
            };
            let candidate = credential(url, token);
            let digest = candidate.digest;
            assert_eq!(ledger.contains(&digest), recent.contains(&token));
            let result = ledger.reserve_for_dial(candidate);
            if recent.contains(&token) {
                assert!(matches!(
                    result,
                    Err(CredentialAcquisitionError::AlreadySpent)
                ));
                assert!(ledger.contains(&digest));
                reach.mark("duplicate_rejected");
            } else {
                let (actual_url, bearer) = result.unwrap().into_parts();
                assert_eq!(&actual_url, url);
                assert_eq!(bearer.0.as_slice(), token.to_string().as_bytes());
                drop(bearer);
                assert!(ledger.contains(&digest));
                recent.push_back(token);
                let replay = evicted.contains(&token);
                if recent.len() > WINDOW {
                    let oldest = recent.pop_front().unwrap();
                    assert!(!ledger.contains(&credential(url, oldest).digest));
                    evicted.push(oldest);
                    reach.mark("fifo_eviction");
                }
                reach.mark(if replay {
                    "evicted_reaccepted"
                } else {
                    "fresh_insert"
                });
            }
            assert_eq!(ledger.seen.len(), recent.len());
            assert_eq!(ledger.order.len(), recent.len());
        }
        let expected: VecDeque<_> = recent
            .iter()
            .map(|&token| credential(&targets[0], token).digest)
            .collect();
        assert_eq!(ledger.order, expected);
        assert!(expected.iter().all(|digest| ledger.contains(digest)));
    })
    .settings(campaign_settings("spent bearer FIFO", 256))
    .run();
    eprintln!("{reach:?}");
    reach.assert_all_reached();
}

#[test]
fn dial_outcome_503_transition_never_livelocks() {
    let mut reach = ReachTracker::new(&[
        "connected_resets_503",
        "first_503_reported",
        "repeat_503_falls_back_initial",
        "other_http_refusal",
        "transport_error",
    ]);
    hegel::Hegel::new(|case| {
        let mut reported = false;
        let mut history = Vec::new();
        for _ in 0..case.draw(gs::integers::<usize>().min_value(1).max_value(64)) {
            let attempt = match case.draw(gs::integers::<u8>().max_value(7)) {
                0 => DialAttemptResult::Connected,
                1 | 2 => DialAttemptResult::RefusedStatus(503),
                3 => DialAttemptResult::RefusedStatus(401),
                4 => DialAttemptResult::RefusedStatus(403),
                5 => DialAttemptResult::RefusedStatus(500),
                6 => DialAttemptResult::RefusedStatus(case.draw(gs::integers::<u16>())),
                _ => DialAttemptResult::TransportError,
            };
            // Derive the oracle from the history suffix rather than a second mutable flag.
            let prior_503 = history
                .iter()
                .rev()
                .take_while(|&&event| event != DialAttemptResult::Connected)
                .any(|event| *event == DialAttemptResult::RefusedStatus(503));
            let outcome = record_dial_outcome(&mut reported, attempt);
            match attempt {
                DialAttemptResult::Connected => {
                    assert_eq!(outcome, UpgradeAttemptOutcome::LinkLost);
                    assert!(!reported);
                    if prior_503 {
                        reach.mark("connected_resets_503");
                    }
                }
                DialAttemptResult::RefusedStatus(503) => {
                    assert!(reported);
                    if prior_503 {
                        assert_eq!(outcome, UpgradeAttemptOutcome::Initial);
                        reach.mark("repeat_503_falls_back_initial");
                    } else {
                        assert_eq!(outcome, UpgradeAttemptOutcome::CentralUnavailable503);
                        reach.mark("first_503_reported");
                    }
                }
                DialAttemptResult::RefusedStatus(status) => {
                    assert_eq!(outcome, UpgradeAttemptOutcome::UpgradeRefused { status });
                    assert_eq!(reported, prior_503);
                    reach.mark("other_http_refusal");
                }
                DialAttemptResult::TransportError => {
                    assert_eq!(outcome, UpgradeAttemptOutcome::TransportOrTimeout);
                    assert_eq!(reported, prior_503);
                    reach.mark("transport_error");
                }
            }
            history.push(attempt);
        }
    })
    .settings(campaign_settings("503 until connected", 1000))
    .run();
    eprintln!("{reach:?}");
    reach.assert_all_reached();
}
