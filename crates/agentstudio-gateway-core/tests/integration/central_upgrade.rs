use agentstudio_gateway_core::{
    ports::{
        central_transport::{
            CentralSocketError, CentralTextSocket, CentralTransportError, CentralUpgradeResponse,
            CentralWebSocketTransport,
        },
        id_issuer::CorrelationIdIssuer,
    },
    remote::{
        central_person_link::{CentralPersonLinkClient, PersonLinkError},
        person_link_settings::{
            CredentialAcquisitionError, CredentialFuture, PersonBearerToken, PersonLinkSettings,
            PersonLinkUrl, PersonUpgradeCredential, PersonUpgradeCredentialProvider,
            UpgradeAttemptOutcome,
        },
    },
};
use central_link_protocol::CorrelationId;
use futures_util::future::BoxFuture;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use zeroize::Zeroizing;
struct Provider;
impl PersonUpgradeCredentialProvider for Provider {
    fn acquire<'a>(
        &'a mut self,
        url: &'a PersonLinkUrl,
        _: UpgradeAttemptOutcome,
    ) -> CredentialFuture<'a> {
        Box::pin(async move {
            let bearer = PersonBearerToken::parse("abc")
                .map_err(|_| CredentialAcquisitionError::ProviderUnavailable)?;
            Ok(PersonUpgradeCredential::new(url.clone(), bearer))
        })
    }
}
struct Issuer;
impl CorrelationIdIssuer for Issuer {
    fn next_correlation_id(&self, ms: u64) -> CorrelationId {
        CorrelationId::mint(uuid::Timestamp::from_unix(uuid::NoContext, ms / 1000, 0))
    }
}
struct Transport {
    status: u16,
    headers: Vec<Vec<u8>>,
    calls: AtomicUsize,
    sends: Arc<AtomicUsize>,
}
struct Socket(Arc<AtomicUsize>);
impl CentralTextSocket for Socket {
    fn send_text(&mut self, _: String) -> BoxFuture<'_, Result<(), CentralSocketError>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
    fn recv_text(&mut self) -> BoxFuture<'_, Result<String, CentralSocketError>> {
        Box::pin(async { Err(CentralSocketError::Closed) })
    }
}
impl CentralWebSocketTransport for Transport {
    fn connect<'a>(
        &'a self,
        _: &'a str,
        header: Zeroizing<Vec<u8>>,
        _: &'a agentstudio_gateway_core::ports::central_transport::DialStageSlot,
    ) -> BoxFuture<'a, Result<CentralUpgradeResponse, CentralTransportError>> {
        assert_eq!(header.as_slice(), b"switchboard.v1, bearer.abc");
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            Ok(CentralUpgradeResponse {
                status_code: self.status,
                subprotocol_headers: self.headers.clone(),
                socket: Box::new(Socket(self.sends.clone())),
            })
        })
    }
}
fn client(
    status: u16,
    headers: Vec<Vec<u8>>,
) -> Result<(CentralPersonLinkClient, Arc<Transport>), Box<dyn std::error::Error>> {
    let url = PersonLinkUrl::parse(
        "wss://central.example/v1/organizations/01938a3e-7c2d-7a11-8b22-334455667731/ws/cli",
    )?;
    let transport = Arc::new(Transport {
        status,
        headers,
        calls: AtomicUsize::new(0),
        sends: Arc::default(),
    });
    Ok((
        CentralPersonLinkClient::new(
            PersonLinkSettings {
                url,
                provider: Box::new(Provider),
            },
            Arc::new(super::Clock::default()),
            transport.clone(),
            Arc::new(Issuer),
        ),
        transport,
    ))
}
#[tokio::test]
async fn upgrade_requires_101_and_one_exact_echo_before_sending() {
    let good = b"switchboard.v1".to_vec();
    for (status, headers) in [
        (200, vec![good.clone()]),
        (101, vec![]),
        (101, vec![good.clone(), good.clone()]),
        (101, vec![b"switchboard.v1 ".to_vec()]),
        (101, vec![b"wrong".to_vec()]),
    ] {
        let (reader, transport) = client(status, headers).unwrap();
        assert_eq!(
            reader.list_person_sessions(None).await.unwrap_err(),
            PersonLinkError::SubprotocolNotEchoed
        );
        assert_eq!(transport.sends.load(Ordering::SeqCst), 0);
    }
    let (reader, transport) = client(101, vec![good]).unwrap();
    assert_eq!(
        reader.list_person_sessions(None).await.unwrap_err(),
        PersonLinkError::Closed
    );
    assert_eq!(transport.sends.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn a_refused_upgrade_spends_the_sha512_digest_before_redial() {
    use sha2::{Digest, Sha512};
    let (reader, transport) = client(101, vec![]).unwrap();
    let credential = Provider
        .acquire(reader.target(), UpgradeAttemptOutcome::Initial)
        .await
        .unwrap();
    assert_eq!(
        credential.digest().as_slice(),
        Sha512::digest(b"abc").as_slice()
    );
    assert_eq!(
        reader.list_person_sessions(None).await.unwrap_err(),
        PersonLinkError::SubprotocolNotEchoed
    );
    assert_eq!(
        reader.list_person_sessions(None).await.unwrap_err(),
        PersonLinkError::Credential(CredentialAcquisitionError::AlreadySpent)
    );
    assert_eq!(transport.calls.load(Ordering::SeqCst), 1);
}
#[test]
fn plaintext_loopback_is_always_refused_in_core() {
    assert!(
        PersonLinkUrl::parse(
            "ws://127.0.0.1/v1/organizations/01938a3e-7c2d-7a11-8b22-334455667731/ws/cli"
        )
        .is_err()
    );
}

#[tokio::test]
async fn approval_listing_never_turns_a_refused_upgrade_into_an_empty_list() {
    use agentstudio_gateway_core::approvals::{
        central_approval_source::CentralPersonLinkApprovalSource,
        session_approval_source::{ApprovalSourceError, SessionApprovalSource},
    };
    let (reader, transport) = client(101, vec![]).unwrap();
    let source = CentralPersonLinkApprovalSource::new(
        Arc::new(reader),
        "01938a3e-7c2d-7a11-8b22-334455667741".parse().unwrap(),
        Default::default(),
    );
    let result = source
        .list_waiting_approvals(&super::service_calls::target())
        .await;
    assert!(matches!(
        result,
        Err(ApprovalSourceError::Unavailable { .. })
    ));
    assert_eq!(transport.calls.load(Ordering::SeqCst), 1);
    assert_eq!(transport.sends.load(Ordering::SeqCst), 0);
}
