use agentstudio_gateway_core::remote::person_link_settings::PersonLinkUrl;
#[test]
fn protocol_header_stays_sensitive() {
    let header = super::sensitive_protocol(b"switchboard.v1, bearer.a.b.c").unwrap();
    assert!(header.is_sensitive());
    assert_eq!(header, "switchboard.v1, bearer.a.b.c");
}
#[test]
fn r60_digest_matches_desktop_for_empty_unicode_and_multiple_chunks() {
    for input in ["".to_owned(), "body 🦀".to_owned(), "x".repeat(65537)] {
        let bytes = input.as_bytes();
        let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, bytes);
        let expected: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            crate::session::command_requests::sha256_hex(bytes),
            expected
        );
    }
}
#[test]
fn secure_url_agrees_with_the_desktop_uri_contract() {
    let suffix = "/v1/organizations/01938a3e-7c2d-7a11-8b22-334455667731/ws/cli";
    for host in [
        "central.example",
        "user@central.example",
        "localhost:80",
        "[::1]:443",
        "[2001:db8::1]",
        "localhost:65536",
        "localhost:",
        "localhost:bad",
        ":443",
        "",
    ] {
        for tail in ["", "?x", "#x", "/", "/more"] {
            let url = format!("wss://{host}{suffix}{tail}");
            let expected = url.parse::<hyper::Uri>().is_ok_and(|uri| {
                uri.scheme_str() == Some("wss")
                    && uri.path() == suffix
                    && !url.contains(['?', '#'])
                    && uri.authority().is_some_and(|a| {
                        !a.host().is_empty()
                            && !a.as_str().contains('@')
                            && a.as_str()
                                .strip_prefix(a.host())
                                .is_some_and(|port| port.is_empty() || a.port_u16().is_some())
                    })
            });
            assert_eq!(PersonLinkUrl::parse(&url).is_ok(), expected, "{url}");
        }
    }
    let local = format!("ws://127.0.0.1{suffix}");
    assert!(PersonLinkUrl::parse(&local).is_err());
    #[cfg(feature = "staged-authority")]
    {
        assert!(super::StagedLoopbackPersonLinkUrl::parse(&local).is_ok());
        assert!(
            super::StagedLoopbackPersonLinkUrl::parse(&format!("ws://central.example{suffix}"))
                .is_err()
        );
    }
}

#[cfg(feature = "staged-authority")]
#[test]
fn staged_machine_routes_use_the_configured_endpoint_only() {
    use super::StagedSessionRoutes;
    use crate::session::gateway_scope::{GatewayScope, SessionEndpointResolver};
    let scope = GatewayScope::machine(
        "01900000-0000-7000-8000-000000000060".into(),
        ["mac-one".into(), "mac-two".into()].into(),
    )
    .unwrap();
    let staged = StagedSessionRoutes {
        scope,
        session_endpoints: [("known".into(), "mac-two".into())].into(),
    };
    let routes: &dyn SessionEndpointResolver = &staged;
    assert_eq!(
        routes.endpoint_for_session_id("known").unwrap().endpoint_id,
        "mac-two"
    );
    assert_eq!(routes.endpoint_for_session_id("unknown"), None);
}

/// A staged session mapping belongs to one machine, so several machines ignore it.
#[cfg(feature = "staged-authority")]
#[test]
fn staged_routes_serve_each_machine_of_a_multi_machine_scope() {
    use super::StagedSessionRoutes;
    use crate::session::gateway_scope::{GatewayScope, MachineScope, SessionEndpointResolver};
    let machine = |last: u8| -> workspace_ids::MachineId {
        format!("01938a3e-7c2d-7a11-8b22-33445566774{last}")
            .parse()
            .unwrap()
    };
    let machines = [1, 2].map(|last| {
        let scope = MachineScope {
            service_id: format!("01900000-0000-7000-8000-00000000006{last}"),
            endpoints: ["claude-local".into(), "mapped".into()].into(),
        };
        (machine(last), scope)
    });
    let staged = StagedSessionRoutes {
        scope: GatewayScope::multi_machine(machines.into()).unwrap(),
        session_endpoints: [("s1".into(), "mapped".into())].into(),
    };
    for last in 1..=3 {
        let row = serde_json::from_value(serde_json::json!({
            "centralSessionId": "01938a3e-7c2d-7a11-8b22-3344556677c1",
            "readAddress": { "machineId": machine(last), "sessionId": "s1" },
            "attachmentGeneration": 1,
            "workspaceId": "01938a3e-7c2d-7a11-8b22-334455667755",
            "agentProgram": "claude", "title": null, "sessionState": "active",
            "registeredAt": "2026-12-10T00:00:00.000Z", "settledAt": null,
        }))
        .unwrap();
        let resolved = staged
            .endpoint_for(&row, &machine(last))
            .map(|endpoint| (endpoint.service_id, endpoint.endpoint_id));
        let served = last < 3;
        assert_eq!(staged.serves_machine(&machine(last)), served);
        assert_eq!(
            resolved,
            served.then(|| {
                (
                    format!("01900000-0000-7000-8000-00000000006{last}"),
                    "claude-local".to_owned(),
                )
            })
        );
    }
}

#[test]
fn gateway_endpoint_names_match_router_providers() {
    use agentstudio_gateway_core::session::gateway_scope::canonical_endpoint_id;
    use collaboration_protocol::ProviderKind;
    use fleet_identity_protocol::HarnessKind;
    for provider in ProviderKind::ALL {
        let harness = match provider {
            ProviderKind::Antigravity => HarnessKind::Antigravity,
            ProviderKind::ClaudeCode => HarnessKind::Claude,
            ProviderKind::Cursor => HarnessKind::Cursor,
        };
        assert_eq!(
            canonical_endpoint_id(harness),
            provider.canonical_endpoint_id()
        );
    }
    // Router host literal in codex-router-host/src/collaboration_runtime/startup_composition.rs:293.
    assert_eq!(canonical_endpoint_id(HarnessKind::Codex), "codex-local");
}

#[cfg(feature = "staged-authority")]
#[tokio::test]
async fn bad_tls_configuration_never_opens_tcp() {
    use super::{CentralTransportError, TlsConnectorFactory, TungsteniteCentralTransport};
    use crate::remote::central_person_link::{
        CentralPersonLinkClient, PersonLinkError,
        tests::{FreshCredentials, ORG},
    };
    use crate::remote::person_link_settings::{PersonLinkSettings, PersonLinkUrl};
    use std::sync::Arc;
    struct RefusedTls;
    impl TlsConnectorFactory for RefusedTls {
        fn connector(&self) -> Result<tokio_tungstenite::Connector, CentralTransportError> {
            Err(CentralTransportError::RequestRefused)
        }
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = PersonLinkUrl::parse(&format!(
        "wss://{}/v1/organizations/{ORG}/ws/cli",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let client = CentralPersonLinkClient::new(
        PersonLinkSettings {
            url,
            provider: Box::new(FreshCredentials::default()),
        },
        Arc::new(agentstudio_link_quiche::ManualLinkClock::at_unix_ms(1)),
        Arc::new(TungsteniteCentralTransport(Box::new(RefusedTls))),
        Arc::new(crate::desktop_clock::UuidV7CorrelationIssuer),
    );
    let error = client.list_person_sessions(None).await.unwrap_err();
    assert_eq!(error, PersonLinkError::RequestRefused);
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
