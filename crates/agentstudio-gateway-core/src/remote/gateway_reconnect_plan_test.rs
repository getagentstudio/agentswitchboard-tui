use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use agentstudio_link_core::{DirectoryFeedEvent, PeerIdentityAlgorithm, PeerIdentityRecord};
use agentstudio_link_wire::ConnectionNumber;
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::{TestCase, generators as gs};
use uuid::Uuid;
use workspace_capability_ticket::ML_DSA_65_PUBLIC_KEY_BYTES;

use super::{
    FIRST_REDIAL_BACKOFF, MAX_REDIAL_BACKOFF, PeerReloadAction, PeerReloadRefusal,
    ReconnectAction as Action, ReconnectEvent as Event, ReconnectMachine, ReconnectState as State,
    evaluate_peer_reload,
};

fn id(tag: u8) -> Uuid {
    let mut bytes = [tag; 16];
    bytes[6] = 0x70;
    bytes[8] = 0x80;
    Uuid::from_bytes(bytes)
}

fn peer(generation: u64) -> PeerIdentityRecord {
    PeerIdentityRecord {
        algorithm: PeerIdentityAlgorithm::MlDsa65,
        public_key: vec![42; ML_DSA_65_PUBLIC_KEY_BYTES],
        identity_key_id: id(1),
        generation,
        machine_id: id(2),
        organization_id: id(3),
        address: ([127, 0, 0, 1], 4000).into(),
        not_after_unix_ms: 1000,
    }
}

#[test]
fn reload_pins_the_original_target_and_the_highest_applied_generation() {
    let original = peer(1);
    let current = peer(3);
    let reload = |next: &PeerIdentityRecord| evaluate_peer_reload(&original, &current, next, 8);
    assert_eq!(reload(&current), Ok(PeerReloadAction::Unchanged));
    assert_eq!(
        reload(&peer(2)),
        Err(PeerReloadRefusal::GenerationRegressed {
            current: 3,
            received: 2
        })
    );
    for changed in [
        PeerIdentityRecord {
            machine_id: id(4),
            ..peer(2)
        },
        PeerIdentityRecord {
            organization_id: id(5),
            ..peer(4)
        },
    ] {
        assert_eq!(reload(&changed), Err(PeerReloadRefusal::TargetChanged));
        assert_eq!(
            evaluate_peer_reload(&original, &changed, &changed, 1),
            Err(PeerReloadRefusal::TargetChanged)
        );
    }
    assert_eq!(
        reload(&peer(4)),
        Ok(PeerReloadAction::Delta(
            DirectoryFeedEvent::PeerIdentityChanged {
                cursor: 9,
                record: peer(4),
            }
        ))
    );
    for next in [
        PeerIdentityRecord {
            address: ([127, 0, 0, 1], 4001).into(),
            ..peer(3)
        },
        PeerIdentityRecord {
            not_after_unix_ms: 2000,
            ..peer(3)
        },
    ] {
        assert_eq!(
            reload(&next),
            Ok(PeerReloadAction::Snapshot(DirectoryFeedEvent::Snapshot {
                cursor: 9,
                records: vec![next],
            }))
        );
    }
    assert_eq!(
        PeerReloadRefusal::TargetChanged.to_string(),
        "the peer identity target changed"
    );
    assert_eq!(
        PeerReloadRefusal::GenerationRegressed {
            current: 3,
            received: 2
        }
        .to_string(),
        "the peer generation regressed"
    );
}

fn draw_candidate(case: &TestCase, current: &PeerIdentityRecord) -> PeerIdentityRecord {
    let mut next = current.clone();
    match case.draw(gs::integers::<u8>().max_value(10)) {
        0 => {}
        1 => next.generation = next.generation.saturating_add(1),
        2 => next.generation = next.generation.saturating_sub(1),
        3 => next.address.set_port(case.draw(gs::integers::<u16>())),
        4 => next.not_after_unix_ms = case.draw(gs::integers::<u64>()),
        5 => next.identity_key_id = id(case.draw(gs::integers::<u8>())),
        6 => next.public_key.fill(case.draw(gs::integers::<u8>())),
        kind => {
            next.generation = case.draw(gs::integers::<u64>());
            next.public_key.fill(case.draw(gs::integers::<u8>()));
            next.address = (
                std::net::Ipv6Addr::LOCALHOST,
                case.draw(gs::integers::<u16>()),
            )
                .into();
            if kind == 7 || kind == 9 {
                next.machine_id = id(7);
            }
            if kind == 8 || kind == 9 {
                next.organization_id = id(8);
            }
        }
    }
    next
}

#[test]
fn hegel_peer_reload_invariants() {
    let mut reach = ReachTracker::new(&["target", "rollback", "unchanged", "delta", "snapshot"]);
    hegel::Hegel::new(|case| {
        let initial = peer(case.draw(gs::integers::<u64>()));
        let mut current = initial.clone();
        let mut cursor = match case.draw(gs::integers::<u8>().max_value(3)) {
            0 => 0,
            1 => u64::MAX - 1,
            2 => u64::MAX,
            _ => case.draw(gs::integers::<u64>()),
        };
        for _ in 0..case.draw(gs::integers::<usize>().min_value(1).max_value(24)) {
            let next = draw_candidate(&case, &current);
            let result = evaluate_peer_reload(&initial, &current, &next, cursor);
            let same_target = (next.machine_id, next.organization_id)
                == (initial.machine_id, initial.organization_id);
            match result {
                Err(PeerReloadRefusal::TargetChanged) => {
                    assert!(!same_target);
                    reach.mark("target");
                }
                Err(PeerReloadRefusal::GenerationRegressed {
                    current: floor,
                    received,
                }) => {
                    assert!(same_target && received < floor);
                    assert_eq!((floor, received), (current.generation, next.generation));
                    reach.mark("rollback");
                }
                Ok(PeerReloadAction::Unchanged) => {
                    assert!(same_target && next == current);
                    reach.mark("unchanged");
                }
                Ok(action) => {
                    assert!(same_target && next != current);
                    cursor = cursor.saturating_add(1);
                    let label = if next.generation == current.generation {
                        assert_eq!(
                            action,
                            PeerReloadAction::Snapshot(DirectoryFeedEvent::Snapshot {
                                cursor,
                                records: vec![next.clone()],
                            })
                        );
                        assert_eq!(format!("{action:?}"), "Snapshot(<peer>)");
                        "snapshot"
                    } else {
                        assert!(next.generation > current.generation);
                        assert_eq!(
                            action,
                            PeerReloadAction::Delta(DirectoryFeedEvent::PeerIdentityChanged {
                                cursor,
                                record: next.clone(),
                            })
                        );
                        assert_eq!(format!("{action:?}"), "Delta(<peer>)");
                        "delta"
                    };
                    current = next;
                    assert_eq!(
                        evaluate_peer_reload(&initial, &current, &current, cursor),
                        Ok(PeerReloadAction::Unchanged)
                    );
                    reach.mark(label);
                }
            }
        }
    })
    .settings(campaign_settings("peer reload", 1000))
    .run();
    eprintln!("{reach:?}");
    reach.assert_all_reached();
}

#[test]
fn refusals_retry_the_ticket_until_loss_and_acceptance_resets_the_delay() {
    let first = ConnectionNumber(1);
    let second = ConnectionNumber(2);
    let last = ConnectionNumber(u64::MAX);
    let mut machine = ReconnectMachine::connected(first);
    let wait = |seconds| Action::WaitBackoff(Duration::from_secs(seconds));
    assert_eq!(FIRST_REDIAL_BACKOFF, Duration::from_secs(1));
    assert_eq!(MAX_REDIAL_BACKOFF, Duration::from_secs(30));
    assert_eq!(machine.apply(Event::LinkLost(first)), Action::DialNow);
    assert_eq!(machine.apply(Event::DialFailed), wait(1));
    assert_eq!(machine.apply(Event::BackoffElapsed), Action::DialNow);
    assert_eq!(machine.apply(Event::DialSucceeded(second)), Action::Idle);
    assert_eq!(machine.apply(Event::TicketRefused(second)), wait(2));
    for seconds in [4, 8, 16, 30, 30] {
        assert_eq!(
            machine.apply(Event::BackoffElapsed),
            Action::PresentTicketNow
        );
        assert_eq!(machine.apply(Event::TicketTimedOut(second)), wait(seconds));
    }
    assert_eq!(
        machine.apply(Event::WakeImmediate),
        Action::PresentTicketNow
    );
    assert_eq!(machine.apply(Event::TicketRefused(second)), wait(1));
    assert_eq!(machine.apply(Event::LinkLost(second)), wait(2));
    assert_eq!(machine.apply(Event::DialSucceeded(second)), Action::Idle);
    assert_eq!(machine.apply(Event::WakeImmediate), Action::DialNow);
    assert_eq!(machine.apply(Event::DialFailed), wait(1));
    assert_eq!(machine.apply(Event::DialSucceeded(last)), Action::Idle);
    assert_eq!(machine.apply(Event::TicketRefused(last)), wait(2));
    assert_eq!(machine.apply(Event::TicketAccepted(last)), Action::Idle);
    assert_eq!(machine.apply(Event::WakeImmediate), Action::Idle);
    assert_eq!(machine.apply(Event::LinkLost(last)), Action::DialNow);
    assert_eq!(
        machine.apply(Event::DialSucceeded(ConnectionNumber(0))),
        Action::Idle
    );
    assert_eq!(machine.apply(Event::DialFailed), wait(1));
}

// The oracle counts consecutive failed attempts. It holds the most recent dial and loss,
// and whether the daemon has admitted the open dial, independently of the production enum.
#[derive(Clone, Copy)]
struct History {
    latest: ConnectionNumber,
    lost: Option<ConnectionNumber>,
    admitted: bool,
    failures: usize,
}

impl History {
    fn delay(self) -> Duration {
        Duration::from_secs([1, 2, 4, 8, 16, 30][self.failures.min(5)])
    }

    fn expected_state(self) -> State {
        if self.admitted {
            State::Connected {
                connection: self.latest,
            }
        } else if self.lost == Some(self.latest) {
            State::Disconnected {
                last_lost: self.latest,
                backoff: self.delay(),
            }
        } else {
            State::AwaitingTicket {
                connection: self.latest,
                last_lost: self.lost.unwrap(),
                backoff: self.delay(),
            }
        }
    }

    fn observe(&mut self, event: Event) -> (Action, &'static str) {
        let down = self.lost == Some(self.latest);
        let pending = !down && !self.admitted;
        let wait = Action::WaitBackoff(self.delay());
        let label = match event {
            Event::LinkLost(c) if !down && c == self.latest => {
                self.lost = Some(c);
                if self.admitted {
                    self.admitted = false;
                    return (Action::DialNow, "connected/loss");
                }
                "pending/loss"
            }
            Event::LinkLostWhilePaused {
                connection: c,
                delay,
            } if !down && c == self.latest => {
                self.lost = Some(c);
                if self.admitted {
                    self.admitted = false;
                    return (Action::WaitBackoff(delay), "connected/loss_paused");
                }
                return (Action::WaitBackoff(delay), "pending/loss_paused");
            }
            Event::LoginPausedUntil(delay) if !self.admitted => {
                return (
                    Action::WaitBackoff(delay),
                    if down {
                        "down/login_paused"
                    } else {
                        "pending/login_paused"
                    },
                );
            }
            Event::DialFailed if down => "down/failure",
            Event::DialSucceeded(c) if down && c > self.latest => {
                self.latest = c;
                return (Action::Idle, "down/open");
            }
            Event::TicketAccepted(c) if pending && c == self.latest => {
                self.admitted = true;
                self.failures = 0;
                return (Action::Idle, "pending/accept");
            }
            Event::TicketRefused(c) if pending && c == self.latest => "pending/refuse",
            Event::TicketTimedOut(c) if pending && c == self.latest => "pending/timeout",
            Event::WakeImmediate | Event::BackoffElapsed if !self.admitted => {
                let wake = event == Event::WakeImmediate;
                if wake {
                    self.failures = 0;
                }
                return match (down, wake) {
                    (true, true) => (Action::DialNow, "down/wake"),
                    (true, false) => (Action::DialNow, "down/elapsed"),
                    (false, true) => (Action::PresentTicketNow, "pending/wake"),
                    (false, false) => (Action::PresentTicketNow, "pending/elapsed"),
                };
            }
            _ => return (Action::Idle, self.ignored_label(event)),
        };
        self.failures += 1;
        (wait, label)
    }

    fn ignored_label(self, event: Event) -> &'static str {
        let labels = if self.admitted {
            CONNECTED_IGNORED
        } else if self.lost == Some(self.latest) {
            DOWN_IGNORED
        } else {
            PENDING_IGNORED
        };
        labels[match event {
            Event::LinkLost(_) => 0,
            Event::DialSucceeded(_) => 1,
            Event::TicketAccepted(_) => 2,
            Event::TicketRefused(_) => 3,
            Event::TicketTimedOut(_) => 4,
            Event::DialFailed => 5,
            Event::WakeImmediate => 6,
            Event::BackoffElapsed => 7,
            Event::LinkLostWhilePaused { .. } => 8,
            Event::LoginPausedUntil(_) => 9,
        }]
    }
}

const CONNECTED_IGNORED: &[&str] = &[
    "connected/stale loss",
    "connected/dial",
    "connected/accept",
    "connected/refuse",
    "connected/timeout",
    "connected/failure",
    "connected/wake",
    "connected/elapsed",
    "connected/stale loss paused",
    "connected/login paused",
];
const DOWN_IGNORED: &[&str] = &[
    "down/loss",
    "down/stale dial",
    "down/accept",
    "down/refuse",
    "down/timeout",
    "down/unused_failure",
    "down/unused_wake",
    "down/unused_elapsed",
    "down/loss paused",
    "down/unused_login_paused",
];
const PENDING_IGNORED: &[&str] = &[
    "pending/stale loss",
    "pending/dial",
    "pending/stale accept",
    "pending/stale refuse",
    "pending/stale timeout",
    "pending/failure",
    "pending/unused_wake",
    "pending/unused_elapsed",
    "pending/stale loss paused",
    "pending/unused_login_paused",
];

#[derive(Clone, Copy)]
struct Comparison {
    history: History,
    machine: ReconnectMachine,
}

impl Comparison {
    fn new(first: ConnectionNumber) -> Self {
        let history = History {
            latest: first,
            lost: None,
            admitted: true,
            failures: 0,
        };
        let machine = ReconnectMachine::connected(first);
        assert_eq!(machine.state(), history.expected_state());
        Self { history, machine }
    }

    fn check(&mut self, event: Event) -> &'static str {
        let (expected, label) = self.history.observe(event);
        assert_eq!(self.machine.apply(event), expected, "{event:?}");
        assert_eq!(
            self.machine.state(),
            self.history.expected_state(),
            "{event:?}"
        );
        label
    }
}

#[test]
fn walk_every_pair_of_events_from_each_recovery_phase() {
    let first = ConnectionNumber(2);
    let connected = Comparison::new(first);
    let mut down = connected;
    down.check(Event::LinkLost(first));
    down.check(Event::DialFailed);
    let mut pending = down;
    pending.check(Event::DialSucceeded(ConnectionNumber(3)));
    let mut events = vec![
        Event::DialFailed,
        Event::WakeImmediate,
        Event::BackoffElapsed,
        Event::LoginPausedUntil(Duration::from_secs(60)),
    ];
    for number in [0, 1, 2, 3, 4, u64::MAX] {
        let c = ConnectionNumber(number);
        events.extend([
            Event::LinkLost(c),
            Event::LinkLostWhilePaused {
                connection: c,
                delay: Duration::from_secs(40),
            },
            Event::DialSucceeded(c),
            Event::TicketAccepted(c),
            Event::TicketRefused(c),
            Event::TicketTimedOut(c),
        ]);
    }
    for start in [connected, down, pending] {
        for &one in &events {
            for &two in &events {
                let mut sequence = start;
                sequence.check(one);
                sequence.check(two);
            }
        }
    }
}

struct RecoveryCampaign {
    comparison: Comparison,
    reach: Rc<RefCell<ReachTracker>>,
}

#[hegel::state_machine]
impl RecoveryCampaign {
    #[rule]
    fn next_event(&mut self, case: TestCase) {
        let latest = self.comparison.history.latest;
        let number = match case.draw(gs::integers::<u8>().max_value(5)) {
            0 | 1 => latest,
            2 => ConnectionNumber(latest.0.saturating_add(1)),
            3 => ConnectionNumber(latest.0.saturating_sub(1)),
            4 => ConnectionNumber(case.draw(gs::integers::<u64>())),
            _ => ConnectionNumber(u64::MAX),
        };
        let delay = Duration::from_secs(case.draw(gs::integers::<u64>().max_value(300)));
        let event = match case.draw(gs::integers::<u8>().max_value(11)) {
            0 => Event::LinkLost(latest),
            1 => Event::DialSucceeded(ConnectionNumber(latest.0.saturating_add(1))),
            2 => Event::DialFailed,
            3 => Event::TicketAccepted(number),
            4 => Event::TicketRefused(number),
            5 => Event::TicketTimedOut(number),
            6 => Event::WakeImmediate,
            7 => Event::BackoffElapsed,
            8 => Event::LinkLost(number),
            9 => Event::DialSucceeded(number),
            10 => Event::LinkLostWhilePaused {
                connection: number,
                delay,
            },
            _ => Event::LoginPausedUntil(delay),
        };
        let label = self.comparison.check(event);
        self.reach.borrow_mut().mark(label);
    }
}

#[test]
fn hegel_reconnect_machine_invariants() {
    let required = [
        CONNECTED_IGNORED,
        &[
            "down/loss",
            "down/stale dial",
            "down/accept",
            "down/refuse",
            "down/timeout",
            "down/loss paused",
            "down/login_paused",
        ],
        &[
            "pending/stale loss",
            "pending/dial",
            "pending/stale accept",
            "pending/stale refuse",
            "pending/stale timeout",
            "pending/failure",
            "pending/stale loss paused",
            "pending/login_paused",
        ],
        &[
            "connected/loss",
            "connected/loss_paused",
            "down/open",
            "down/failure",
            "down/wake",
            "down/elapsed",
            "pending/accept",
            "pending/refuse",
            "pending/timeout",
            "pending/loss",
            "pending/loss_paused",
            "pending/wake",
            "pending/elapsed",
        ],
    ]
    .concat();
    let reach = Rc::new(RefCell::new(ReachTracker::new(&required)));
    hegel::Hegel::new(|case| {
        let first = ConnectionNumber(case.draw(gs::integers::<u64>()));
        let campaign = RecoveryCampaign {
            comparison: Comparison::new(first),
            reach: reach.clone(),
        };
        hegel::stateful::machine(campaign).steps(50).run(case);
    })
    .settings(campaign_settings("reconnect machine", 1000))
    .run();
    eprintln!("{reach:?}");
    reach.borrow().assert_all_reached();
}
