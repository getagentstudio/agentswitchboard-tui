use agentstudio_daemon::router_http_client::{
    FollowReply, FollowStreamEvent, ReaderSessionId, RouterCredential, RouterHttpClient,
    RouterReadTool, RouterTransport,
};
use agentstudio_router_broker::peer_transport::FixtureUidAuthenticator;
use std::{os::unix::fs::PermissionsExt, sync::Arc};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixListener,
};

#[tokio::test]
async fn unary_follow_and_close_use_authenticated_unix_http()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().canonicalize()?.join("mcp-session.sock");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))?;
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    let client = RouterHttpClient::with_transport(RouterTransport::UnixSocket {
        path,
        authenticator: Arc::new(FixtureUidAuthenticator),
    });
    let server = async {
        for method in ["session_read_page", "session_read_follow", "close"] {
            let (mut stream, _) = listener.accept().await?;
            let mut buf = Vec::new();
            while !buf.ends_with(b"\r\n\r\n") && buf.len() < 4096 {
                buf.push(stream.read_u8().await?);
            }
            let request = String::from_utf8(buf)?.to_ascii_lowercase();
            let verb = if method == "close" { "delete" } else { "post" };
            if !request.starts_with(&format!("{verb} /mcp/session http/1.1\r\n")) {
                return Err("wrong verb or path".into());
            }
            for header in [
                "host: localhost",
                "authorization: switchboardticket test",
                "mcp-session-id: reader",
            ] {
                if !request.contains(header) {
                    return Err("missing ticket or reader header".into());
                }
            }
            if method == "close" {
                stream.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").await?;
                continue;
            }
            let length = request
                .lines()
                .find_map(|h| h.strip_prefix("content-length: "))
                .ok_or("length")?
                .parse::<usize>()?;
            if length > 4096 {
                return Err("oversized call".into());
            }
            let mut body = vec![0; length];
            stream.read_exact(&mut body).await?;
            let call: serde_json::Value = serde_json::from_slice(&body)?;
            if call
                .pointer("/params/name")
                .and_then(serde_json::Value::as_str)
                != Some(method)
            {
                return Err("wrong tool".into());
            }
            let (kind, body) = if method == "session_read_page" {
                (
                    "application/json",
                    r#"{"jsonrpc":"2.0","id":1,"result":{"structuredContent":{"page":1}}}"#,
                )
            } else {
                (
                    "text/event-stream",
                    "data: {\"method\":\"notifications/switchboard/session_follow_frame\",\"params\":{\"frame\":{\"ordinal\":1}}}\n\n",
                )
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await?;
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    let ticket = RouterCredential::from_ticket_bytes(b"test").ok_or("ticket")?;
    let reader = ReaderSessionId::new("reader".into()).ok_or("reader")?;
    tokio::try_join!(server, async {
        let args = serde_json::json!({});
        let page = client
            .call(RouterReadTool::Page, &args, &ticket, &reader)
            .await?;
        if page.as_str() != r#"{"page":1}"# {
            return Err("wrong page".into());
        }
        let FollowReply::Stream(mut follow) = client.follow(&args, &ticket, &reader).await? else {
            return Err("missing SSE".into());
        };
        if !matches!(follow.next_event().await?,Some(FollowStreamEvent::Frame(frame)) if frame.get()==r#"{"ordinal":1}"#)
        {
            return Err("wrong event".into());
        }
        client
            .close_reader(&ticket, &reader)
            .await
            .map_err(Into::into)
    })?;
    Ok(())
}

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
use agentstudio_daemon::{
    broker_authority_client::DaemonMachineLinkAuthorityClient,
    broker_peer_registration::DaemonPeerRegistrationClient,
    router_workspace_binding::RouterWorkspaceBindingClient,
    session_workspace_directory::SessionWorkspaceDirectory,
};
use agentstudio_link_quiche::{DaemonAuthority, MlDsa65DaemonIdentity};
use agentstudio_link_wire::SessionRef;
use agentstudio_router_broker::broker_wire::{
    Binding, BrokerOpeningRequest, PeerDirectoryBrokerEvent as Event, read_feed, write_control,
};
use workspace_capability_ticket::{MachineId, OrganizationId, ValidatedTicketKeySet};
type Check = Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn lease_renewal_withdrawal_and_subscription_loss() -> Check {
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
    let binding = Binding {
        service_id: machine.to_string(),
        endpoint_id: "codex-local".into(),
        session_id: "sample".into(),
        attachment_generation: 1,
        workspace_id: Some(organization),
    };
    config.bindings.push(binding.clone());
    let (broker, listeners) = FixtureBroker::bind(&root, config, fixture_clock(&clock))?;
    let server = tokio::spawn(broker.clone().serve(listeners));
    let endpoint = BrokerEndpoint {
        path: root.join("broker.sock"),
        authenticator: Arc::new(FixtureUidAuthenticator),
    };
    let authority = DaemonAuthority::new(
        Arc::new(clock.clone()),
        MachineId::from_bytes(*machine.as_bytes()).map_err(|_| "machine")?,
        OrganizationId::from_bytes(*organization.as_bytes()).map_err(|_| "organization")?,
        ValidatedTicketKeySet::try_new(0, [])?,
        Default::default(),
    );
    let mut notices = authority.subscribe();
    let client = DaemonMachineLinkAuthorityClient {
        endpoint: endpoint.clone(),
        machine_id: machine,
        authority: authority.clone(),
    };
    let feed = tokio::spawn(async move { client.subscribe_once().await });
    while authority.fence().feed_epoch.is_none() {
        notices.changed().await?;
    }
    let directory = RouterWorkspaceBindingClient::default();
    let mut changes = directory.subscribe_changes().ok_or("wake")?;
    let session = SessionRef {
        session_id: "sample".into(),
        history: 1,
    };
    let subscriber = directory.clone();
    let address = endpoint.clone();
    let time = clock.clone();
    let table =
        tokio::spawn(async move { subscriber.subscribe_once(&address, machine, &time).await });
    while directory.workspace_of(&session).is_none() {
        changes.changed().await?;
    }
    if directory.workspace_of(&session).map(|w| *w.as_bytes()) != Some(*organization.as_bytes()) {
        return Err("wrong workspace".into());
    }
    broker.change_binding(Binding {
        workspace_id: None,
        ..binding.clone()
    })?;
    while directory.workspace_of(&session).is_some() {
        changes.changed().await?;
    }
    broker.change_binding(binding)?;
    while directory.workspace_of(&session).is_none() {
        changes.changed().await?;
    }
    let mut socket = endpoint.connect().await?;
    write_control(
        &mut socket,
        &BrokerOpeningRequest::SubscribePeerDirectory {
            protocol_version: 1,
            target_machine_id: machine,
        },
    )
    .await?;
    if !matches!(read_feed(&mut socket).await?,Event::Snapshot{cursor:1,entries,..} if entries.is_empty())
    {
        return Err("nonempty initial directory".into());
    }
    let registration = DaemonPeerRegistrationClient {
        endpoint,
        machine_id: machine,
        organization_id: organization,
    };
    let identity = MlDsa65DaemonIdentity::generate_ephemeral()?;
    let lease = registration
        .register(&identity, "127.0.0.1:43000".parse()?, &authority)
        .await?;
    let Event::PeerIdentityChanged {
        cursor: 2, entry, ..
    } = read_feed(&mut socket).await?
    else {
        return Err("missing registration".into());
    };
    if entry.serving_generation != lease.serving_generation()
        || authority.fence().daemon_identity_generation != entry.serving_generation
    {
        return Err("generation fence".into());
    }
    clock.advance(Duration::from_secs(150));
    if !matches!(read_feed(&mut socket).await?,Event::PeerLeaseRenewed{cursor:3,identity_key_id,serving_generation,not_after_unix_ms,..} if identity_key_id==entry.identity_key_id && serving_generation==entry.serving_generation && not_after_unix_ms==entry.not_after_unix_ms+150000)
    {
        return Err("bad renewal".into());
    }
    drop(lease);
    if !matches!(read_feed(&mut socket).await?,Event::PeerWithdrawn{cursor:4,machine_id,..} if machine_id==machine)
    {
        return Err("missing withdrawal".into());
    }
    let next = registration
        .register(&identity, "127.0.0.1:43000".parse()?, &authority)
        .await?;
    if next.serving_generation() <= entry.serving_generation {
        return Err("generation reused".into());
    }
    if authority.fence().feed_epoch.is_some() {
        return Err("dropped lease left authority live".into());
    }

    // The lease loss fenced the first feed. Require an independent Ready
    // before disconnecting so a missing EOF fence cannot pass this check.
    feed.abort();
    let _ = feed.await;
    let client = DaemonMachineLinkAuthorityClient {
        endpoint: registration.endpoint.clone(),
        machine_id: machine,
        authority: authority.clone(),
    };
    let feed = tokio::spawn(async move { client.subscribe_once().await });
    while authority.fence().feed_epoch.is_none() {
        notices.changed().await?;
    }
    server.abort();
    let _ = server.await;
    if table.await?.is_ok() || directory.workspace_of(&session).is_some() {
        return Err("binding survived EOF".into());
    }
    if feed.await?.is_ok() || authority.fence().feed_epoch.is_some() {
        return Err("authority survived EOF".into());
    }
    drop(next);
    Ok(())
}

#[cfg(debug_assertions)]
#[test]
fn broker_launch_advertises_the_bound_daemon_until_stop() -> Check {
    // As in the CLI, the runtime that owns tokio-quiche's UDP router ends
    // after the daemon has drained its accept loop and withdrawn its lease.
    let address = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(registered_daemon_lifetime())?;
    let _rebound = std::net::UdpSocket::bind(address)?;
    Ok(())
}

#[cfg(debug_assertions)]
async fn registered_daemon_lifetime() -> Result<std::net::SocketAddr, Box<dyn std::error::Error>> {
    use agentstudio_daemon::{
        daemon_bridge_server::{DaemonBridgeServer, RegisteredDaemonConfig},
        daemon_cli_config::{DaemonLaunchMode, parse_daemon_config},
    };
    use agentstudio_gateway::remote::{
        broker_peer_directory_feed::{BrokerPeerDirectoryFeed, wait_for_initial_peer},
        remote_cli_config::{GatewayLinkMode, parse_remote_link_config},
    };
    use agentstudio_link_quiche::{NegativeControls, PeerDirectory, WindowProfile};
    use tokio::sync::oneshot;

    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let leaf = root.join("broker");
    std::fs::create_dir(&leaf)?;
    for path in [&root, &leaf] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    let clock = ManualLinkClock::at_unix_ms(1_796_691_000_000);
    let machine = fresh_id(clock.now_unix_ms());
    let organization = fresh_id(clock.now_unix_ms());
    let person = fresh_id(clock.now_unix_ms());
    let url = format!("wss://central.example/v1/organizations/{organization}/ws/cli");
    let daemon = parse_daemon_config(
        &serde_json::json!({
            "bind":"127.0.0.1:0","machine_id":machine,"organization_id":organization,
            "router_broker":{"router_root":root}
        })
        .to_string(),
    )?;
    let gateway=parse_remote_link_config(&serde_json::json!({
        "socket":root.join("gateway.sock"),"machine_id":machine,
        "endpoint":{"service_id":machine,"endpoint_id":"codex-local"},
        "router_broker":{"router_root":root,"person_id":person},"central_person_link":{"url":url}
    }).to_string())?;
    let DaemonLaunchMode::RouterBroker(settings) = &daemon.mode else {
        return Err("direct mode".into());
    };
    let GatewayLinkMode::RouterBroker { broker, .. } = gateway.mode else {
        return Err("file pin".into());
    };
    assert_eq!(broker.person_id, person);
    let paths = agentstudio_router_broker::peer_transport::broker_socket_paths_for_router_root(
        broker
            .router_root
            .as_deref()
            .ok_or("missing isolated root")?,
    )?;
    let config = FixtureConfig {
        enrollment: None,
        machine,
        organization,
        person,
        url,
        authorized_targets: Default::default(),
        bearers: Default::default(),
        bindings: vec![],
        keys: vec![],
        floors: vec![],
    };
    let (broker, listeners) = FixtureBroker::bind(&leaf, config, fixture_clock(&clock))?;
    let endpoint = |path| BrokerEndpoint {
        path,
        authenticator: Arc::new(FixtureUidAuthenticator),
    };
    let registration = DaemonPeerRegistrationClient {
        endpoint: endpoint(settings.socket_paths()?.broker),
        machine_id: uuid::Uuid::from_bytes(*daemon.machine_id.as_bytes()),
        organization_id: uuid::Uuid::from_bytes(*daemon.organization_id.as_bytes()),
    };
    let (keys, fence) = daemon.starting_authority()?;
    let authority = DaemonAuthority::new(
        Arc::new(clock.clone()),
        daemon.machine_id,
        daemon.organization_id,
        keys,
        fence,
    );
    let listener = RegisteredDaemonConfig {
        bind: daemon.bind,
        machine_id: daemon.machine_text(),
        authority: authority.clone(),
        profile: WindowProfile::Narrow,
        controls: NegativeControls::none(),
    };
    let identity = MlDsa65DaemonIdentity::generate_ephemeral()?;
    let (ready_tx, ready_rx) = oneshot::channel();
    let (stop_tx, stop_rx) = oneshot::channel();
    let (dump_stats, stats_dump) = tokio::sync::watch::channel(0);
    let (report, mut reported) = tokio::sync::mpsc::unbounded_channel();
    let serving = DaemonBridgeServer::serve_registered_with_telemetry(
        listener,
        &identity,
        registration,
        async {
            let _ = stop_rx.await;
        },
        stats_dump,
        |line| {
            let _ = report.send(line.to_string());
        },
        |address| {
            let _ = ready_tx.send(address);
        },
    );
    let directory = PeerDirectory::new();
    let feed = BrokerPeerDirectoryFeed::new(
        endpoint(paths.broker),
        uuid::Uuid::from_bytes(*gateway.machine_id.as_bytes()),
        Arc::new(clock.clone()),
        directory.clone(),
    );
    let observe = async {
        let address = ready_rx.await?;
        assert!(address.ip().is_loopback());
        assert_ne!(address.port(), 0);
        assert!(
            matches!(std::net::UdpSocket::bind(address),Err(e) if e.kind()==std::io::ErrorKind::AddrInUse)
        );
        wait_for_initial_peer(&directory, gateway.machine_id, &clock).await?;
        let pin = directory
            .dial_target(gateway.machine_id, clock.now_unix_ms())
            .map_err(|_| "no peer")?;
        assert_eq!(pin.address(), address);
        assert_eq!(pin.public_key(), identity.raw_public_key());
        assert_eq!(
            pin.generation(),
            authority.fence().daemon_identity_generation
        );
        assert_ne!(pin.generation(), 0);
        // A counter report on request leaves the registration and the listener as they are.
        assert!(reported.try_recv()?.starts_with("daemon-quic-config "));
        for request in 1..=2 {
            dump_stats.send(request)?;
            let line = reported.recv().await.ok_or("daemon ended")?;
            assert!(line.starts_with("daemon-stats tracked_bytes="), "{line}");
        }
        assert_eq!(
            directory
                .dial_target(gateway.machine_id, clock.now_unix_ms())
                .map_err(|_| "the report withdrew the daemon")?
                .address(),
            address
        );
        assert!(reported.try_recv().is_err());
        let mut changes = directory.subscribe();
        stop_tx
            .send(())
            .map_err(|()| "daemon stopped before signal")?;
        while directory
            .dial_target(gateway.machine_id, clock.now_unix_ms())
            .is_ok()
        {
            changes.changed().await?;
        }
        assert!(
            directory.cursor().is_some(),
            "subscription lost instead of withdrawal"
        );
        let last = reported.recv().await.ok_or("no closing report")?;
        assert!(last.starts_with("daemon-stats tracked_bytes="), "{last}");
        Ok::<_, Box<dyn std::error::Error>>(address)
    };
    let run = async {
        let ((), address) = tokio::try_join!(
            async { serving.await.map_err(Box::<dyn std::error::Error>::from) },
            observe
        )?;
        assert_eq!(authority.fence().daemon_identity_generation, 0);
        assert!(authority.fence().feed_epoch.is_none());
        Ok(address)
    };
    tokio::select! {
        result=broker.serve(listeners)=>Err(format!("broker stopped early: {result:?}").into()),
        ()=feed.run()=>Err("peer feed stopped early".into()),
        result=run=>result,
    }
}
