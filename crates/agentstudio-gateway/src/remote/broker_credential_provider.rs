use super::login_pause::{BrokerDialPermit, LoginPauseCoordinator};
use super::person_link_settings::{
    CredentialAcquisitionError as Failure, CredentialFuture, PersonBearerToken, PersonLinkUrl,
    PersonUpgradeCredential, PersonUpgradeCredentialProvider, UpgradeAttemptOutcome as Previous,
};
use super::person_login_watch::read_login_ready_marker;
use agentstudio_link_quiche::LinkClock;
use agentstudio_router_broker::{
    MINT,
    broker_wire::{
        BrokerUpgradeAttemptOutcome as Outcome, MintBearerRequest, MintBearerResponse,
        MintRefusalReason as Reason, read_secret_frame, write_control,
    },
    peer_transport::BrokerEndpoint,
};
use std::{path::PathBuf, sync::Arc, time::Duration};
use uuid::Uuid;
use zeroize::Zeroizing;

pub struct SignedRouterBrokerProvider {
    pub endpoint: BrokerEndpoint,
    pub person_id: Uuid,
    pub target_machine_id: Uuid,
    pub clock: Arc<dyn LinkClock>,
    pub marker_path: Option<PathBuf>,
    pub login_pause: Option<Arc<LoginPauseCoordinator>>,
}

fn refusal(
    reason: Reason,
    retry_after_ms: Option<u64>,
    marker_at_attempt: Option<Uuid>,
) -> Failure {
    match reason {
        Reason::LoginRequired => Failure::LoginRequired { marker_at_attempt },
        Reason::RateLimited => Failure::RateLimited {
            retry_after_ms: retry_after_ms.unwrap_or(1000).clamp(1, 300_000),
        },
        Reason::AlreadySpent => Failure::AlreadySpent,
        Reason::WaitingForFreshCredential => Failure::WaitingForFreshCredential,
        Reason::TargetMismatch => Failure::TargetMismatch,
        Reason::ProviderUnavailable => Failure::ProviderUnavailable,
    }
}

impl SignedRouterBrokerProvider {
    async fn mint(
        &self,
        pinned: &PersonLinkUrl,
        previous: Previous,
        marker_at_attempt: Option<Uuid>,
    ) -> Result<PersonUpgradeCredential, Failure> {
        let previous = match previous {
            Previous::Initial => Outcome::Initial {},
            Previous::TransportOrTimeout => Outcome::TransportOrTimeout {},
            Previous::CentralUnavailable503 => Outcome::CentralUnavailable503 {},
            Previous::UpgradeRefused { status } => Outcome::UpgradeRefused { status },
            Previous::LinkLost => Outcome::LinkLost {},
        };
        let request = MintBearerRequest::MintPersonUpgradeBearer {
            protocol_version: 1,
            target_machine_id: self.target_machine_id,
            previous,
        };
        let mut socket = self
            .endpoint
            .connect()
            .await
            .map_err(|_| Failure::ProviderUnavailable)?;
        write_control(&mut socket, &request)
            .await
            .map_err(|_| Failure::ProviderUnavailable)?;
        match read_secret_frame(&mut socket)
            .await
            .map_err(|_| Failure::ProviderUnavailable)?
        {
            MintBearerResponse::Refused {
                reason,
                retry_after_ms,
                ..
            } => Err(refusal(reason, retry_after_ms, marker_at_attempt)),
            MintBearerResponse::Minted {
                url,
                organization_id,
                person_id,
                target_machine_id,
                bearer,
            } => {
                let parsed = PersonLinkUrl::parse(&url).map_err(|_| Failure::TargetMismatch)?;
                if &parsed != pinned
                    || organization_id.to_string() != pinned.organization().as_str()
                    || person_id != self.person_id
                    || target_machine_id != self.target_machine_id
                    || ![organization_id, person_id, target_machine_id]
                        .into_iter()
                        .all(agentstudio_router_broker::is_v7)
                {
                    return Err(Failure::TargetMismatch);
                }
                let token =
                    PersonBearerToken::from_bytes(Zeroizing::new(bearer.as_bytes().to_vec()))
                        .map_err(|_| Failure::ProviderUnavailable)?;
                Ok(PersonUpgradeCredential::new(parsed, token))
            }
        }
    }
}

impl PersonUpgradeCredentialProvider<crate::remote::person_link_settings::PersonLinkUrl>
    for SignedRouterBrokerProvider
{
    fn acquire<'a>(
        &'a mut self,
        url: &'a PersonLinkUrl,
        previous: Previous,
    ) -> CredentialFuture<'a> {
        self.acquire_with_permit(url, previous, BrokerDialPermit::Ordinary)
    }

    fn acquire_with_permit<'a>(
        &'a mut self,
        url: &'a PersonLinkUrl,
        previous: Previous,
        permit: BrokerDialPermit,
    ) -> CredentialFuture<'a> {
        Box::pin(async move {
            // Re-check pause state INSIDE `CentralPersonLinkClient::dial.lock()` before
            // dialing `mint.sock` so concurrent loops queued behind a first refusal or
            // stale probe short-circuit with 0 broker calls (F3).
            if let Some(coordinator) = &self.login_pause {
                match permit {
                    BrokerDialPermit::Ordinary => {
                        if coordinator.is_paused() {
                            return Err(Failure::LoginRequired {
                                marker_at_attempt: None,
                            });
                        }
                    }
                    BrokerDialPermit::PausedProbe(expected) => {
                        if coordinator.pause_generation() != Some(expected) {
                            return Err(Failure::LoginRequired {
                                marker_at_attempt: None,
                            });
                        }
                    }
                    BrokerDialPermit::Wake(id) => {
                        coordinator.mark_renewal_wake_dispatched(id);
                    }
                }
            }
            // Sample the login-ready marker ONLY here, right before dialing `mint.sock`.
            let marker_at_attempt = self
                .marker_path
                .as_deref()
                .and_then(read_login_ready_marker);
            let result = tokio::select! {
                biased;
                () = self.clock.sleep_until(self.clock.now().after(Duration::from_millis(MINT.deadline_ms))) => {
                    Err(Failure::ProviderUnavailable)
                }
                result = self.mint(url, previous, marker_at_attempt) => result,
            };
            // Enter/advance pause BEFORE releasing `dial.lock()` so any sibling queued on
            // `dial.lock()` sees `Paused` immediately and never dispatches a second mint (F3).
            if let (Err(Failure::LoginRequired { marker_at_attempt }), Some(coordinator)) =
                (&result, &self.login_pause)
            {
                let expected_gen = match permit {
                    BrokerDialPermit::PausedProbe(generation) => Some(generation),
                    BrokerDialPermit::Ordinary | BrokerDialPermit::Wake(_) => None,
                };
                let _ = coordinator.enter_or_advance_pause_from(
                    expected_gen,
                    self.clock.now(),
                    *marker_at_attempt,
                );
            }
            result
        })
    }
}

#[cfg(test)]
#[path = "broker_credential_provider_test.rs"]
mod tests;
