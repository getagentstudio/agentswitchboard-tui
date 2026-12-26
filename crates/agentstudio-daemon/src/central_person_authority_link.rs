//! One subscription per daemon. Every attempt consumes a fresh reserved bearer.
use agentstudio_link_quiche::{DaemonAuthority, LinkClock};
use hyper::header::{RETRY_AFTER, SEC_WEBSOCKET_PROTOCOL};
use std::time::Duration;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::{Error, client::IntoClientRequest as _};

use crate::central_authority_feed::{FeedViolation, fail_closed};
use crate::central_authority_session::{
    CONNECT_LIMIT, CentralSocket, FeedScopeExpectation, LinkLoss, PERSON_RECONNECT_CLOSE_CODE,
    SessionProgress, install_tls_provider, random_seed, run_session, socket_config,
};
use crate::person_authority_reconnect_plan::{
    PersonAuthorityAction as Action, PersonAuthorityEvent as Event, PersonAuthorityReconnectPlan,
    PersonAuthorityState as State,
};
use crate::person_authority_settings::{
    CredentialAcquisitionError as Acquisition, PersonAuthoritySettings,
    PersonUpgradeCredentialProvider, ReservedUpgradeCredential, SpentBearerLedger,
};

fn retry_after_ms(value: &hyper::header::HeaderValue) -> Option<u64> {
    let seconds = value.to_str().ok()?.trim();
    if seconds.is_empty() || !seconds.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(
        seconds
            .parse::<u64>()
            .unwrap_or(u64::MAX)
            .saturating_mul(1000),
    )
}

async fn open_person_authority_socket(
    credential: ReservedUpgradeCredential,
) -> Result<CentralSocket, Event> {
    install_tls_provider();
    let (url, bearer) = credential.into_parts();
    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|_| Event::DialTransportOrTimeout)?;
    request.headers_mut().insert(
        SEC_WEBSOCKET_PROTOCOL,
        bearer
            .protocol_header()
            .map_err(|_| Event::DialTransportOrTimeout)?,
    );
    drop(bearer);
    // tokio-tungstenite performs one TLS/WebSocket handshake. Never follow Location.
    match tokio_tungstenite::connect_async_tls_with_config(
        request,
        Some(socket_config()),
        false,
        Some(
            crate::central_tls::central_tls_connector()
                .map_err(|_| Event::DialTransportOrTimeout)?,
        ),
    )
    .await
    {
        Ok((socket, response)) => {
            let mut protocols = response.headers().get_all(SEC_WEBSOCKET_PROTOCOL).iter();
            if response.status() == 101
                && protocols.next().is_some_and(|p| p == "switchboard.v1")
                && protocols.next().is_none()
            {
                Ok(socket)
            } else {
                Err(Event::DialTransportOrTimeout)
            }
        }
        Err(Error::Http(response)) => Err(match response.status().as_u16() {
            401 => Event::UpgradeRefused401,
            503 => Event::UpgradeRefused503,
            429 => Event::UpgradeRefused429 {
                retry_after_ms: response.headers().get(RETRY_AFTER).and_then(retry_after_ms),
            },
            status => Event::UpgradeRefusedOther { status },
        }),
        Err(_) => Err(Event::DialTransportOrTimeout),
    }
}

fn credential_event(error: Acquisition) -> Event {
    match error {
        Acquisition::WaitingForFreshCredential => Event::CredentialWaitingForFresh,
        Acquisition::AlreadySpent => Event::CredentialAlreadySpent,
        Acquisition::ProviderUnavailable => Event::CredentialProviderUnavailable,
        Acquisition::LoginRequired => Event::CredentialLoginRequired,
        Acquisition::TargetMismatch => Event::CredentialTargetMismatch,
        Acquisition::ProviderClosed => Event::ProviderClosed,
    }
}

fn session_event(loss: &LinkLoss) -> Event {
    match loss {
        LinkLoss::CloseCode(1011) => Event::Close1011ResyncOrUnavailable,
        LinkLoss::CloseCode(PERSON_RECONNECT_CLOSE_CODE) => Event::Close4104PersonReconnect,
        LinkLoss::CloseCode(1008) => Event::Close1008Policy,
        LinkLoss::ScopePersonMismatch => Event::ScopePersonMismatch,
        LinkLoss::Violation(FeedViolation::Refused("not-permitted")) => {
            Event::TicketAuthorityRefusedNotPermitted
        }
        _ => Event::CloseOtherOrTransportError,
    }
}

fn log_refusal(event: Event) {
    let status = match event {
        Event::UpgradeRefused401 => 401,
        Event::UpgradeRefused503 => 503,
        Event::UpgradeRefused429 { .. } => 429,
        Event::UpgradeRefusedOther { status } => status,
        _ => {
            crate::status_line!("daemon-central-authority-lost reason=transport-or-timeout");
            return;
        }
    };
    crate::status_line!("daemon-central-authority-lost reason=upgrade-refused-{status}");
}

struct PersonAuthorityDialer<P> {
    provider: P,
    ledger: SpentBearerLedger,
    plan: PersonAuthorityReconnectPlan,
    settings: PersonAuthoritySettings,
    authority: DaemonAuthority,
}

async fn wait_backoff(
    clock: &dyn LinkClock,
    updates: &mut watch::Receiver<()>,
    delay_ms: u64,
    server_cooldown: bool,
) -> Event {
    let deadline = clock.now().after(Duration::from_millis(delay_ms));
    loop {
        tokio::select! {
            biased;
            () = clock.sleep_until(deadline) => return Event::BackoffElapsed,
            update = updates.changed() => match update {
                Err(_) => return Event::ProviderClosed,
                Ok(()) if !server_cooldown => return Event::ProviderUpdated,
                Ok(()) => crate::status_line!("daemon-reload-skipped reason=person-authority-cooldown"),
            }
        }
    }
}

impl<P: PersonUpgradeCredentialProvider> PersonAuthorityDialer<P> {
    async fn attempt(
        &mut self,
        outcome: crate::person_authority_settings::UpgradeAttemptOutcome,
    ) -> Event {
        #[cfg(feature = "staged-bearer-file")]
        crate::status_line!("daemon-central-acquire previous={outcome:?}");
        let reserved = self
            .provider
            .acquire(&self.settings, outcome)
            .await
            .and_then(|cred| {
                if !cred.matches_target(&self.settings) {
                    return Err(Acquisition::TargetMismatch);
                }
                self.ledger.reserve_for_dial(cred)
            });
        let credential = match reserved {
            Ok(c) => c,
            Err(error) => {
                crate::status_line!("daemon-central-credential reason={error}");
                return credential_event(error);
            }
        };
        if self.plan.step(Event::CredentialIssued) != [Action::Dial] {
            return Event::ProviderClosed;
        }
        let clock = self.authority.clock();
        let opened = tokio::select! {
            biased;
            () = clock.sleep_until(clock.now().after(CONNECT_LIMIT)) => Err(Event::DialTransportOrTimeout),
            result = Box::pin(open_person_authority_socket(credential)) => result,
        };
        let socket = match opened {
            Err(event) => {
                log_refusal(event);
                return event;
            }
            Ok(socket) => socket,
        };
        if self.plan.step(Event::UpgradeSucceeded) != [Action::StartSync] {
            return Event::ProviderClosed;
        }
        let result = run_session(
            socket,
            &self.settings.target_machine_id,
            &self.authority,
            FeedScopeExpectation::SinglePerson(self.settings.person_id),
            |progress| {
                match progress {
                    SessionProgress::Ready(sync) => {
                        let actions = self.plan.step(Event::ReadyReached {
                            now_ms: clock.now().as_millis(),
                        });
                        crate::status_line!("daemon-central-authority-ready sync={sync}");
                        if let [Action::ScheduleStabilityTimer { epoch, delay_ms }] =
                            actions.as_slice()
                        {
                            return Some((*epoch, *delay_ms));
                        }
                    }
                    SessionProgress::Stable(epoch) => {
                        let _ = self.plan.step(Event::ReadyStabilityElapsed { epoch });
                    }
                }
                None
            },
        )
        .await;
        let loss = result.err().unwrap_or(LinkLoss::Closed);
        let event = session_event(&loss);
        match loss {
            LinkLoss::Violation(FeedViolation::Refused(reason)) => {
                crate::status_line!("daemon-central-authority-lost reason={reason}")
            }
            LinkLoss::Violation(_) => {
                crate::status_line!("daemon-central-authority-lost reason=feed-violation")
            }
            _ => crate::status_line!("daemon-central-authority-lost reason={loss}"),
        }
        event
    }

    async fn run(mut self, mut updates: watch::Receiver<()>) {
        fail_closed(&self.authority);
        let mut event = Event::Start;
        loop {
            let actions = self.plan.step(event);
            if actions.first() == Some(&Action::FailClosed) {
                fail_closed(&self.authority)
            }
            event = match actions.last() {
                Some(Action::Stop) => return,
                Some(Action::AcquireCredential { previous_outcome }) => {
                    tokio::select! {
                        biased;
                        // Discard updates during an attempt, but stop on provider closure.
                        _ = updates.wait_for(|_| false) => Event::ProviderClosed,
                        result = Box::pin(self.attempt(*previous_outcome)) => result,
                    }
                }
                Some(Action::ScheduleBackoff { delay_ms }) => {
                    let protected = matches!(
                        self.plan.state(),
                        State::Backoff {
                            min_cooldown_ms: 1..,
                            ..
                        }
                    );
                    wait_backoff(
                        self.authority.clock().as_ref(),
                        &mut updates,
                        *delay_ms,
                        protected,
                    )
                    .await
                }
                None | Some(Action::FailClosed) => {
                    if updates.changed().await.is_ok() {
                        Event::ProviderUpdated
                    } else {
                        Event::ProviderClosed
                    }
                }
                Some(Action::StartSync | Action::Dial | Action::ScheduleStabilityTimer { .. }) => {
                    Event::ProviderClosed
                }
            };
        }
    }
}

pub async fn run_person_authority_link(
    settings: PersonAuthoritySettings,
    authority: DaemonAuthority,
    updates: watch::Receiver<()>,
    provider: impl PersonUpgradeCredentialProvider,
) {
    let Some(seed) = random_seed() else {
        fail_closed(&authority);
        crate::status_line!("daemon-central-authority-lost reason=entropy-unavailable");
        return;
    };
    PersonAuthorityDialer {
        settings,
        authority,
        provider,
        plan: PersonAuthorityReconnectPlan::new(seed),
        ledger: SpentBearerLedger::default(),
    }
    .run(updates)
    .await;
}

#[cfg(test)]
#[path = "central_person_authority_link_test.rs"]
mod tests;
