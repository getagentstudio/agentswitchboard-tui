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
    assert_eq!(routes.endpoint_for("known").unwrap().endpoint_id, "mac-two");
    assert_eq!(routes.endpoint_for("unknown"), None);
}
