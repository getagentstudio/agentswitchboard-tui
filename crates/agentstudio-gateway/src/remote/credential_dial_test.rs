#![cfg(feature = "staged-authority")]
use super::tests::{ORG, bounded};
use super::*;
use crate::remote::person_link_settings::{
    CredentialAcquisitionError, PersonLinkSettings, PersonUpgradeCredentialProvider,
    UpgradeAttemptOutcome,
};
use crate::remote::person_link_settings::{
    CredentialFuture, PersonBearerToken, PersonUpgradeCredential,
};
use agentstudio_link_quiche::{LinkClock, ManualLinkClock};
use std::sync::Mutex as StdMutex;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

#[derive(Default)]
struct Provider {
    target: Option<PersonLinkUrl>,
    fresh: bool,
    stall_first: bool,
    /// The credential arrives only once this clock has moved on by this much.
    slow: Option<(ManualLinkClock, Duration)>,
    outcomes: Arc<StdMutex<Vec<UpgradeAttemptOutcome>>>,
}
impl PersonUpgradeCredentialProvider<crate::remote::person_link_settings::PersonLinkUrl>
    for Provider
{
    fn acquire<'a>(
        &'a mut self,
        url: &'a PersonLinkUrl,
        previous: UpgradeAttemptOutcome,
    ) -> CredentialFuture<'a> {
        let mut outcomes = self.outcomes.lock().unwrap();
        outcomes.push(previous);
        if self.stall_first && outcomes.len() == 1 {
            return Box::pin(std::future::pending());
        }
        let n = if self.fresh { outcomes.len() } else { 0 };
        let target = self.target.as_ref().unwrap_or(url).clone();
        let arrives = self
            .slow
            .as_ref()
            .map(|(clock, wait)| clock.sleep_until(clock.now().after(*wait)));
        Box::pin(async move {
            if let Some(arrives) = arrives {
                arrives.await;
            }
            Ok(PersonUpgradeCredential::new(
                target,
                PersonBearerToken::parse(&format!("test.{n}.jwt")).unwrap(),
            ))
        })
    }
}
fn reader(
    listener: &TcpListener,
    provider: Provider,
    clock: ManualLinkClock,
) -> CentralPersonLinkClient {
    let url = PersonLinkUrl::parse(&format!(
        "ws://{}/v1/organizations/{ORG}/ws/cli",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    crate::desktop_central_transport::desktop_client(
        PersonLinkSettings {
            url,
            provider: Box::new(provider),
        },
        Arc::new(clock),
    )
}
async fn refused_before_connect(
    reader: &CentralPersonLinkClient,
    listener: &TcpListener,
    reason: CredentialAcquisitionError,
) {
    tokio::select! {
        biased;
        _=listener.accept()=>panic!("unexpected TCP connection"),
        result=reader.list_person_sessions(None)=>assert_eq!(result.unwrap_err(),PersonLinkError::Credential(reason)),
    }
}
#[tokio::test]
async fn wrong_url_never_opens_a_socket() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = PersonLinkUrl::parse(&format!(
        "wss://other.example/v1/organizations/{ORG}/ws/cli"
    ))
    .unwrap();
    let client = reader(
        &listener,
        Provider {
            target: Some(target),
            ..Provider::default()
        },
        ManualLinkClock::at_unix_ms(1),
    );
    refused_before_connect(
        &client,
        &listener,
        CredentialAcquisitionError::TargetMismatch,
    )
    .await;
}
#[tokio::test]
async fn cancellation_and_timeout_leave_the_reserved_digest_spent() {
    for timeout in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let clock = ManualLinkClock::at_unix_ms(1);
        let client = reader(&listener, Provider::default(), clock.clone());
        let mut first = Box::pin(client.list_person_sessions(None));
        let _held = bounded("first dial", async {
            tokio::select! {
                result=&mut first=>panic!("unexpected result {result:?}"),
                peer=async {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let mut prefix = [0; 4];
                    stream.read_exact(&mut prefix).await.unwrap();
                    assert_eq!(&prefix, b"GET ");
                    stream
                } => peer,
            }
        })
        .await;
        if timeout {
            clock.advance(CONNECT_LIMIT);
            assert_eq!(
                bounded("timeout", &mut first).await.unwrap_err(),
                PersonLinkError::DialTimedOut {
                    stage: DialStage::WebSocketUpgrade
                }
            );
        }
        drop(first);
        refused_before_connect(&client, &listener, CredentialAcquisitionError::AlreadySpent).await;
    }
}
#[tokio::test]
async fn repeated_503_is_reported_to_the_provider_once_and_redirect_is_not_followed() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = Provider {
        fresh: true,
        ..Provider::default()
    };
    let outcomes = provider.outcomes.clone();
    let client = reader(&listener, provider, ManualLinkClock::at_unix_ms(1));
    for status in [503, 503, 302] {
        let answer = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = [0; 2048];
            assert!(stream.read(&mut bytes).await.unwrap() > 0);
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 {status} Refused\r\nLocation: {}\r\nContent-Length: 0\r\n\r\n",
                        client.target().as_str()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        };
        let ((), result) = bounded(
            "HTTP refusal",
            Box::pin(async { tokio::join!(answer, client.list_person_sessions(None)) }),
        )
        .await;
        assert_eq!(
            result.unwrap_err(),
            PersonLinkError::UpgradeRefused { status }
        );
    }
    assert_eq!(
        *outcomes.lock().unwrap(),
        [
            UpgradeAttemptOutcome::Initial,
            UpgradeAttemptOutcome::CentralUnavailable503,
            UpgradeAttemptOutcome::Initial
        ]
    );
}

#[tokio::test]
async fn acquisition_timeout_leaves_the_same_credential_usable() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let clock = ManualLinkClock::at_unix_ms(1);
    let provider = Provider {
        stall_first: true,
        ..Provider::default()
    };
    let client = reader(&listener, provider, clock.clone());
    let mut first = Box::pin(client.list_person_sessions(None));
    // Still waiting at the handshake's limit, the broker's own 20 s and just before 21 s.
    for step_ms in [0, 10_000, 10_000, 999] {
        clock.advance(Duration::from_millis(step_ms));
        assert!(futures_util::poll!(&mut first).is_pending());
    }
    clock.advance(Duration::from_millis(1));
    assert_eq!(
        bounded("acquisition timeout", first).await.unwrap_err(),
        PersonLinkError::DialTimedOut {
            stage: DialStage::AcquireCredential
        }
    );
    let (result, _peer) = bounded("retry after acquisition", async {
        tokio::join!(client.list_person_sessions(None), async {
            let (mut peer, _) = listener.accept().await.unwrap();
            let mut request = [0; 2048];
            assert!(peer.read(&mut request).await.unwrap() > 0);
            peer.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
            peer
        })
    })
    .await;
    assert_eq!(
        result.unwrap_err(),
        PersonLinkError::UpgradeRefused { status: 403 }
    );
}

#[tokio::test]
async fn a_credential_that_takes_sixteen_seconds_still_reaches_central() {
    use futures_util::StreamExt;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let clock = ManualLinkClock::at_unix_ms(1);
    let provider = Provider {
        slow: Some((clock.clone(), Duration::from_secs(16))),
        ..Provider::default()
    };
    let client = reader(&listener, provider, clock.clone());
    let mut call = Box::pin(client.list_person_sessions(None));
    assert!(futures_util::poll!(&mut call).is_pending());
    clock.advance(Duration::from_secs(16));
    bounded("call after a slow credential", async {
        tokio::select! {
            result = &mut call => panic!("unexpected result {result:?}"),
            () = async {
                let (stream, _) = listener.accept().await.unwrap();
                stream.readable().await.unwrap();
                clock.advance(Duration::from_secs(1));
                let mut socket = tokio_tungstenite::accept_hdr_async(stream, EchoProtocol).await.unwrap();
                assert!(socket.next().await.unwrap().unwrap().is_text());
            } => {},
        }
    })
    .await;
}

#[tokio::test]
async fn a_peer_that_never_answers_client_hello_spends_the_credential() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let clock = ManualLinkClock::at_unix_ms(1);
    let provider = Provider::default();
    let outcomes = provider.outcomes.clone();
    let client = crate::desktop_central_transport::desktop_client(
        PersonLinkSettings {
            url: PersonLinkUrl::parse(&format!(
                "wss://{}/v1/organizations/{ORG}/ws/cli",
                listener.local_addr().unwrap()
            ))
            .unwrap(),
            provider: Box::new(provider),
        },
        Arc::new(clock.clone()),
    );
    let mut first = Box::pin(client.list_person_sessions(None));
    let _held = bounded("client hello", async {
        tokio::select! {
            result = &mut first => panic!("unexpected result {result:?}"),
            peer = async {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut prefix = [0; 6];
                stream.read_exact(&mut prefix).await.unwrap();
                assert_eq!((prefix[0], prefix[5]), (22, 1));
                stream
            } => peer,
        }
    })
    .await;
    clock.advance(CONNECT_LIMIT);
    assert_eq!(
        bounded("TLS timeout", first).await.unwrap_err(),
        PersonLinkError::DialTimedOut {
            stage: DialStage::TlsHandshake
        }
    );
    refused_before_connect(&client, &listener, CredentialAcquisitionError::AlreadySpent).await;
    assert_eq!(
        *outcomes.lock().unwrap(),
        [
            UpgradeAttemptOutcome::Initial,
            UpgradeAttemptOutcome::TransportOrTimeout
        ]
    );
}

#[tokio::test]
async fn a_stall_after_upgrade_only_hits_the_call_limit() {
    use futures_util::StreamExt;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let clock = ManualLinkClock::at_unix_ms(1);
    let client = reader(&listener, Provider::default(), clock.clone());
    let mut call = Box::pin(client.list_person_sessions(None));
    let _held = bounded("first call", async {
        tokio::select! {
            result = &mut call => panic!("unexpected result {result:?}"),
            peer = async {
                let (stream, _) = listener.accept().await.unwrap();
                let mut socket = tokio_tungstenite::accept_hdr_async(stream, EchoProtocol).await.unwrap();
                assert!(socket.next().await.unwrap().unwrap().is_text());
                socket
            } => peer,
        }
    }).await;
    clock.advance(CONNECT_LIMIT);
    assert!(futures_util::poll!(&mut call).is_pending());
    clock.advance(CALL_LIMIT - CONNECT_LIMIT);
    assert_eq!(
        bounded("call timeout", call).await.unwrap_err(),
        PersonLinkError::TimedOut
    );
}

struct EchoProtocol;
use tokio_tungstenite::tungstenite::handshake::server::{
    Callback, ErrorResponse, Request, Response,
};
impl Callback for EchoProtocol {
    fn on_request(self, _: &Request, mut response: Response) -> Result<Response, ErrorResponse> {
        response.headers_mut().insert(
            hyper::header::SEC_WEBSOCKET_PROTOCOL,
            hyper::header::HeaderValue::from_static(LINK_SUBPROTOCOL),
        );
        Ok(response)
    }
}
