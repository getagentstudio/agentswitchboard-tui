use super::*;
use agentstudio_link_quiche::{LinkEndpointRole, WindowProfile, link_quic_settings};
use agentstudio_link_wire::RequestId;

fn narrow_receipt() -> EffectiveQuicheConfigReceipt {
    let profile = WindowProfile::Narrow;
    let settings = link_quic_settings(
        profile,
        LinkEndpointRole::DaemonListener {
            bind: "127.0.0.1:0".parse().unwrap(),
        },
    );
    EffectiveQuicheConfigReceipt::read(profile, &settings)
}

#[test]
fn reports_effective_settings_and_only_the_selected_counters() {
    let receipt = narrow_receipt();
    let config = format_quic_config_line(&receipt);
    assert_eq!(config, format!("daemon-quic-config {}", receipt.summary()));
    assert!(config.contains("cc=bbr2_gcongestion conn_window=1048576 stream_window=65536 "));
    let mut stats = DaemonStats {
        tracked_bytes: 12,
        peak_tracked_bytes: 4_718_592,
        streams_held: 3,
        page_sessions_held: 2,
        reads_admitted: 8,
        live_bytes_accepted: 32,
        history_bytes_accepted: [(RequestId(777), 10), (RequestId(888), 11)].into(),
        ..Default::default()
    };
    assert_eq!(
        format_daemon_stats_line(&stats, &receipt),
        "daemon-stats tracked_bytes=12 peak_tracked_bytes=4718592 limit_bytes=4718592 within_budget=true \
         control_reserve_bytes=262144 streams_held=3 page_sessions_held=2 reads_admitted=8 \
         history_bytes_accepted=21 live_bytes_accepted=32"
    );
    stats.peak_tracked_bytes += 1;
    stats
        .history_bytes_accepted
        .insert(RequestId(999), u64::MAX);
    let over = format_daemon_stats_line(&stats, &receipt);
    assert!(over.contains("within_budget=false "));
    assert!(over.contains(&format!("history_bytes_accepted={} ", u64::MAX)));
}
