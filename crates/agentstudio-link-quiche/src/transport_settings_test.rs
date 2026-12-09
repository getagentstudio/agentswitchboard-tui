use super::*;

#[test]
fn the_product_profile_is_bbr_v2_with_fixed_64_kib_and_1_mib_windows() {
    let receipt = EffectiveQuicheConfigReceipt::read(
        WindowProfile::Narrow,
        &link_quic_settings(WindowProfile::Narrow),
    );
    assert!(
        receipt.is_bbr_v2_with_fixed_windows(),
        "{}",
        receipt.summary()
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
