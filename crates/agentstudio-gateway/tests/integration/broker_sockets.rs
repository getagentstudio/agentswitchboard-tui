use agentstudio_link_quiche::{LinkClock, ManualLinkClock};
use agentstudio_router_broker::{
    fixture_broker::{FixtureBroker, FixtureClock, FixtureConfig},
    fresh_id,
    peer_transport::BrokerEndpoint,
};
use std::time::Duration;
fn fixture_clock(clock: &ManualLinkClock) -> FixtureClock {
    let now = clock.clone();
    let wait = clock.clone();
    FixtureClock {
        now_ms: Box::new(move || now.now_unix_ms()),
        wait_ms: Box::new(move |ms| wait.sleep_until(wait.now().after(Duration::from_millis(ms)))),
    }
}
use agentstudio_gateway::remote::{
    broker_credential_provider::SignedRouterBrokerProvider,
    broker_peer_directory_feed::BrokerPeerDirectoryFeed,
    person_link_settings::{
        CredentialAcquisitionError as Failure, PersonLinkUrl, PersonUpgradeCredentialProvider,
        UpgradeAttemptOutcome as Previous,
    },
};
use agentstudio_link_quiche::PeerDirectory;
use agentstudio_router_broker::peer_transport::FixtureUidAuthenticator;
use std::{os::unix::fs::PermissionsExt, sync::Arc};
#[tokio::test]
async fn remote_mint_is_pinned_and_broker_loss_invalidates_directory()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))?;
    let root = dir.path().canonicalize()?;
    let clock = ManualLinkClock::at_unix_ms(1_796_691_000_000);
    let machine = fresh_id(clock.now_unix_ms());
    let organization = fresh_id(clock.now_unix_ms());
    let person = fresh_id(clock.now_unix_ms());
    let url = format!("wss://central.example/v1/organizations/{organization}/ws/cli");
    let mut config = FixtureConfig {
        enrollment: None,
        machine,
        organization,
        person,
        url: url.clone(),
        authorized_targets: Default::default(),
        bearers: Default::default(),
        bindings: vec![],
        keys: vec![],
        floors: vec![],
    };
    let remote = fresh_id(clock.now_unix_ms());
    config.authorized_targets.insert(remote);
    config.bearers = ["one", "one", "two"]
        .into_iter()
        .map(|s| zeroize::Zeroizing::new(s.into()))
        .collect();
    let (broker, listeners) = FixtureBroker::bind(&root, config, fixture_clock(&clock))?;
    let server = tokio::spawn(broker.serve(listeners));
    let endpoint = |name: &str| BrokerEndpoint {
        path: root.join(name),
        authenticator: Arc::new(FixtureUidAuthenticator),
    };
    let mut provider = SignedRouterBrokerProvider {
        endpoint: endpoint("mint.sock"),
        person_id: person,
        target_machine_id: remote,
        clock: Arc::new(clock.clone()),
        marker_path: None,
        login_pause: None,
    };
    let pinned = PersonLinkUrl::parse(&url)?;
    let credential = provider.acquire(&pinned, Previous::Initial).await?;
    if !credential.matches_url(&pinned) {
        return Err("pin".into());
    }
    if !matches!(
        provider.acquire(&pinned, Previous::LinkLost).await,
        Err(Failure::AlreadySpent)
    ) {
        return Err("replayed bearer".into());
    }
    provider.person_id = machine;
    if !matches!(
        provider
            .acquire(&pinned, Previous::CentralUnavailable503)
            .await,
        Err(Failure::TargetMismatch)
    ) {
        return Err("wrong person accepted".into());
    }
    let directory = PeerDirectory::new();
    let mut changes = directory.subscribe();
    let mut subscription = BrokerPeerDirectoryFeed::new(
        endpoint("broker.sock"),
        machine,
        Arc::new(clock),
        directory.clone(),
    );
    let task = tokio::spawn(async move { subscription.subscribe_once().await });
    while directory.cursor() != Some(1) {
        changes.changed().await?;
    }
    server.abort();
    let _ = server.await;
    if task.await?.is_ok() || directory.cursor().is_some() {
        return Err("directory survived broker loss".into());
    }
    Ok(())
}
