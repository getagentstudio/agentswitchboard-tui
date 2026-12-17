//! Pure Person-Link retry decisions. The driver owns timers, credentials and I/O.
use crate::person_authority_settings::UpgradeAttemptOutcome;

const BASE_BACKOFF_MS: u64 = 1_000;
const MAX_BACKOFF_MS: u64 = 30_000;
const STABLE_READY_WINDOW_MS: u64 = 30_000;
const MAX_429_COOLDOWN_MS: u64 = 300_000;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum PersonAuthorityState {
    Initial,
    Dialing,
    Syncing,
    Ready {
        ready_since_ms: u64,
        ready_epoch: u64,
        backoff_reset: bool,
    },
    Backoff {
        delay_ms: u64,
        min_cooldown_ms: u64,
    },
    WaitingForFreshCredential,
    LoginRequired,
    HaltedNotPermitted,
    HaltedScopeMismatch,
    HaltedTargetMismatch,
    Stopped,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum PersonAuthorityEvent {
    Start,
    CredentialIssued,
    CredentialWaitingForFresh,
    CredentialAlreadySpent,
    CredentialLoginRequired,
    CredentialProviderUnavailable,
    CredentialTargetMismatch,
    ProviderUpdated,
    ProviderClosed,
    UpgradeSucceeded,
    UpgradeRefused401,
    UpgradeRefused503,
    UpgradeRefused429 { retry_after_ms: Option<u64> },
    UpgradeRefusedOther { status: u16 },
    DialTransportOrTimeout,
    ReadyReached { now_ms: u64 },
    ReadyStabilityElapsed { epoch: u64 },
    Close1011ResyncOrUnavailable,
    Close4001PersonReconnect,
    Close1008Policy,
    CloseOtherOrTransportError,
    TicketAuthorityRefusedNotPermitted,
    ScopePersonMismatch,
    BackoffElapsed,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum PersonAuthorityAction {
    FailClosed,
    AcquireCredential {
        previous_outcome: UpgradeAttemptOutcome,
    },
    Dial,
    StartSync,
    ScheduleStabilityTimer {
        epoch: u64,
        delay_ms: u64,
    },
    ScheduleBackoff {
        delay_ms: u64,
    },
    Stop,
}

use PersonAuthorityAction as Action;
use PersonAuthorityEvent as Event;
use PersonAuthorityState as State;
use UpgradeAttemptOutcome as Outcome;

#[derive(Clone, Debug)]
pub struct PersonAuthorityReconnectPlan {
    state: State,
    acquiring: bool,
    attempt_count: u32,
    pending_outcome: Outcome,
    next_ready_epoch: u64,
    entropy: u64,
}

impl PersonAuthorityReconnectPlan {
    pub fn new(seed: u64) -> Self {
        Self {
            state: State::Initial,
            acquiring: false,
            attempt_count: 0,
            pending_outcome: Outcome::Initial,
            next_ready_epoch: 0,
            entropy: seed,
        }
    }
    pub fn state(&self) -> State {
        self.state
    }
    pub fn admitting(&self) -> bool {
        matches!(self.state, State::Ready { .. })
    }

    // SplitMix64 supplies reproducible jitter only, never keys or credentials.
    fn next_random_u64(&mut self) -> u64 {
        self.entropy = self.entropy.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.entropy;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn jitter(&mut self) -> u64 {
        let base = (BASE_BACKOFF_MS << self.attempt_count.min(5)).min(MAX_BACKOFF_MS);
        self.attempt_count = self.attempt_count.saturating_add(1);
        let (low, high) = if base == MAX_BACKOFF_MS {
            (24_000, MAX_BACKOFF_MS)
        } else {
            (base, base + base / 4)
        };
        let width = high - low + 1;
        loop {
            let sample = self.next_random_u64();
            if sample >= width.wrapping_neg() % width {
                return low + sample % width;
            }
        }
    }
    fn retry(&mut self, outcome: Outcome, cooldown: u64) -> Action {
        self.pending_outcome = outcome;
        let min_cooldown_ms = cooldown.min(MAX_429_COOLDOWN_MS);
        let delay_ms = self.jitter().max(min_cooldown_ms);
        self.state = State::Backoff {
            delay_ms,
            min_cooldown_ms,
        };
        Action::ScheduleBackoff { delay_ms }
    }
    fn acquire(&mut self) -> Action {
        self.state = State::Initial;
        self.acquiring = true;
        Action::AcquireCredential {
            previous_outcome: std::mem::replace(&mut self.pending_outcome, Outcome::Initial),
        }
    }
    fn credential_result(&mut self, event: Event) -> Vec<Action> {
        self.state = match event {
            Event::CredentialIssued => State::Dialing,
            Event::CredentialWaitingForFresh | Event::CredentialAlreadySpent => {
                State::WaitingForFreshCredential
            }
            Event::CredentialLoginRequired => State::LoginRequired,
            Event::CredentialTargetMismatch => State::HaltedTargetMismatch,
            Event::CredentialProviderUnavailable => {
                self.acquiring = false;
                return vec![self.retry(self.pending_outcome, 0)];
            }
            _ => return vec![],
        };
        self.acquiring = false;
        if self.state == State::Dialing {
            vec![Action::Dial]
        } else {
            vec![]
        }
    }
    #[must_use]
    pub fn step(&mut self, event: Event) -> Vec<Action> {
        match (self.state, event) {
            (State::Stopped, _) => vec![],
            (state, Event::ProviderClosed) => {
                self.state = State::Stopped;
                self.acquiring = false;
                if matches!(state, State::Ready { .. } | State::Syncing) {
                    vec![Action::FailClosed, Action::Stop]
                } else {
                    vec![Action::Stop]
                }
            }
            (State::Initial, Event::Start) if !self.acquiring => vec![self.acquire()],
            (State::Initial, _) if self.acquiring => self.credential_result(event),
            (State::Backoff { .. }, Event::BackoffElapsed) => vec![self.acquire()],
            (
                State::Backoff {
                    min_cooldown_ms: 0, ..
                }
                | State::WaitingForFreshCredential
                | State::LoginRequired
                | State::HaltedNotPermitted
                | State::HaltedScopeMismatch
                | State::HaltedTargetMismatch,
                Event::ProviderUpdated,
            ) => {
                self.attempt_count = 0;
                vec![self.acquire()]
            }
            (State::Dialing, Event::UpgradeSucceeded) => {
                self.state = State::Syncing;
                vec![Action::StartSync]
            }
            (State::Dialing, Event::UpgradeRefused401) => {
                vec![self.retry(Outcome::UpgradeRefused { status: 401 }, 0)]
            }
            (State::Dialing, Event::UpgradeRefused503) => {
                vec![self.retry(Outcome::CentralUnavailable503, 0)]
            }
            (State::Dialing, Event::UpgradeRefused429 { retry_after_ms }) => vec![self.retry(
                Outcome::UpgradeRefused { status: 429 },
                retry_after_ms.unwrap_or(0),
            )],
            (State::Dialing, Event::UpgradeRefusedOther { status }) => {
                vec![self.retry(Outcome::UpgradeRefused { status }, 0)]
            }
            (State::Dialing, Event::DialTransportOrTimeout) => {
                vec![self.retry(Outcome::TransportOrTimeout, 0)]
            }
            (State::Syncing, Event::ReadyReached { now_ms }) => {
                self.next_ready_epoch = self.next_ready_epoch.wrapping_add(1);
                let epoch = self.next_ready_epoch;
                self.state = State::Ready {
                    ready_since_ms: now_ms,
                    ready_epoch: epoch,
                    backoff_reset: false,
                };
                vec![Action::ScheduleStabilityTimer {
                    epoch,
                    delay_ms: STABLE_READY_WINDOW_MS,
                }]
            }
            (
                State::Ready {
                    ready_epoch,
                    ready_since_ms,
                    backoff_reset: false,
                },
                Event::ReadyStabilityElapsed { epoch },
            ) if epoch == ready_epoch => {
                self.attempt_count = 0;
                self.state = State::Ready {
                    ready_since_ms,
                    ready_epoch,
                    backoff_reset: true,
                };
                vec![]
            }
            (
                State::Syncing | State::Ready { .. },
                Event::Close1011ResyncOrUnavailable
                | Event::Close4001PersonReconnect
                | Event::CloseOtherOrTransportError,
            ) => vec![Action::FailClosed, self.retry(Outcome::LinkLost, 0)],
            (
                State::Syncing | State::Ready { .. },
                Event::Close1008Policy | Event::TicketAuthorityRefusedNotPermitted,
            ) => {
                self.state = State::HaltedNotPermitted;
                vec![Action::FailClosed]
            }
            (State::Syncing | State::Ready { .. }, Event::ScopePersonMismatch) => {
                self.state = State::HaltedScopeMismatch;
                vec![Action::FailClosed]
            }
            _ => vec![],
        }
    }
}

#[cfg(test)]
#[path = "person_authority_reconnect_plan_test.rs"]
mod tests;
