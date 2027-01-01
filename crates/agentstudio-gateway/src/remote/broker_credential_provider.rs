use super::login_pause::{LoginPauseCoordinator, WakeAttemptId};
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
        self.acquire_for_wake(url, previous, None)
    }

    fn acquire_for_wake<'a>(
        &'a mut self,
        url: &'a PersonLinkUrl,
        previous: Previous,
        wake_attempt: Option<WakeAttemptId>,
    ) -> CredentialFuture<'a> {
        Box::pin(async move {
            // Sample the login-ready marker and mark broker dispatch ONLY here,
            // right before dialing `mint.sock` (after `CentralPersonLinkClient`'s
            // `dial` mutex and cached-socket reuse).
            let marker_at_attempt = self
                .marker_path
                .as_deref()
                .and_then(read_login_ready_marker);
            if let (Some(id), Some(coordinator)) = (wake_attempt, &self.login_pause) {
                coordinator.mark_renewal_wake_dispatched(id);
            }
            tokio::select! {
                biased;
                () = self.clock.sleep_until(self.clock.now().after(Duration::from_millis(MINT.deadline_ms))) => {
                    Err(Failure::ProviderUnavailable)
                }
                result = self.mint(url, previous, marker_at_attempt) => result,
            }
        })
    }
}

#[cfg(test)]
#[path = "broker_credential_provider_test.rs"]
mod tests;
