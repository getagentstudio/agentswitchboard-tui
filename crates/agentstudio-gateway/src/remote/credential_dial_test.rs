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
use agentstudio_link_quiche::ManualLinkClock;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

#[derive(Default)]
struct Provider {
    target: Option<PersonLinkUrl>,
    fresh: bool,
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
        let n = if self.fresh { outcomes.len() } else { 0 };
        let target = self.target.as_ref().unwrap_or(url).clone();
        Box::pin(async move {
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
                accepted=listener.accept()=>accepted.unwrap(),
            }
        })
        .await;
        if timeout {
            clock.advance(CONNECT_LIMIT);
            assert_eq!(
                bounded("timeout", &mut first).await.unwrap_err(),
                PersonLinkError::TimedOut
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
