use super::*;
use agentstudio_link_wire::RequestId;

#[test]
fn budget_uses_peak_inclusively_and_omits_request_ids() {
    let mut stats = GatewayStats {
        tracked_bytes: 42,
        peak_tracked_bytes: 3_145_728,
        page_endings_read: 8,
        stale_frames_dropped: 1,
        outputs_refused_at_ceiling: 3,
        outputs_dropped_at_ceiling: 2,
        publications: [(RequestId(12345), 1)].into(),
        ..Default::default()
    };
    assert_eq!(
        format_gateway_stats_line(&stats),
        "gateway-stats tracked_bytes=42 peak_tracked_bytes=3145728 limit_bytes=3145728 within_budget=true \
         page_endings_read=8 stale_frames_dropped=1 outputs_refused_at_ceiling=3 outputs_dropped_at_ceiling=2"
    );
    stats.peak_tracked_bytes += 1;
    assert!(format_gateway_stats_line(&stats).contains("within_budget=false "));
}
