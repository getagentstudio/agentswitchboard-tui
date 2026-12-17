use super::*;

#[test]
fn the_product_profile_is_bbr_v2_with_fixed_64_kib_and_1_mib_windows() {
    let receipt = EffectiveQuicheConfigReceipt::read(
        WindowProfile::Narrow,
        &link_quic_settings(WindowProfile::Narrow, LinkEndpointRole::GatewayDialer),
    );
    assert!(
        receipt.is_bbr_v2_with_fixed_windows(),
        "{}",
        receipt.summary()
    );
    assert_eq!(
        link_quic_settings(WindowProfile::Narrow, LinkEndpointRole::GatewayDialer)
            .handshake_timeout,
        Some(Duration::from_secs(5))
    );
    assert_eq!(receipt.max_stream_window, 64 * 1024);
    assert_eq!(receipt.max_connection_window, 1024 * 1024);
    assert_eq!(receipt.initial_max_streams_bidi, 32);
    assert_eq!(receipt.alpn, vec![LINK_ALPN.to_vec()]);
    assert!(receipt.control_reserve_bytes >= i64::try_from(PRODUCT_RESERVE_FLOOR_BYTES).unwrap());
}

#[test]
fn the_tight_shared_profile_leaves_no_reserve() {
    assert!(WindowProfile::TightShared.control_reserve_bytes() <= 0);
    assert!(
        WindowProfile::Wide.control_reserve_bytes() < WindowProfile::Narrow.control_reserve_bytes()
    );
}

#[test]
fn only_loopback_listeners_skip_retry_and_all_roles_disable_early_data_and_logs() {
    let check = |role, skip_retry| {
        let settings = link_quic_settings(WindowProfile::Narrow, role);
        assert_eq!(settings.disable_client_ip_validation, skip_retry);
        assert!(!settings.enable_early_data);
        assert_eq!(settings.handshake_timeout, Some(Duration::from_secs(5)));
        assert_eq!(settings.listen_backlog, 64);
        assert!(settings.qlog_dir.is_none() && settings.keylog_file.is_none());
    };
    check(LinkEndpointRole::GatewayDialer, false);
    for (address, skip) in [
        ("127.0.0.1:0", true),
        ("[::1]:0", true),
        ("0.0.0.0:0", false),
        ("192.0.2.1:4433", false),
        ("[::]:0", false),
    ] {
        check(
            LinkEndpointRole::DaemonListener {
                bind: address.parse().unwrap(),
            },
            skip,
        );
    }
}
