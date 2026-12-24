//! The gateway's tracked link memory and delivery counters.
use agentstudio_link_quiche::GatewayStats;
use agentstudio_link_wire::wire_limits::GATEWAY_TRACKED_MEMORY_BYTES;

pub fn format_gateway_stats_line(stats: &GatewayStats) -> String {
    format!(
        "gateway-stats tracked_bytes={} peak_tracked_bytes={} limit_bytes={} within_budget={} \
         page_endings_read={} stale_frames_dropped={} outputs_refused_at_ceiling={} outputs_dropped_at_ceiling={}",
        stats.tracked_bytes,
        stats.peak_tracked_bytes,
        GATEWAY_TRACKED_MEMORY_BYTES,
        stats.peak_tracked_bytes <= GATEWAY_TRACKED_MEMORY_BYTES,
        stats.page_endings_read,
        stats.stale_frames_dropped,
        stats.outputs_refused_at_ceiling,
        stats.outputs_dropped_at_ceiling,
    )
}

#[cfg(test)]
#[path = "gateway_telemetry_test.rs"]
mod tests;
