//! Link counters only. The daemon retains the largest per-connection peak,
//! admitted read count and accepted live bytes. The budget checks a single
//! connection. Current gauges describe the last publisher and the history
//! sum covers only retained requests.

use agentstudio_link_quiche::{DaemonStats, EffectiveQuicheConfigReceipt};
use agentstudio_link_wire::wire_limits::DAEMON_TRACKED_MEMORY_BYTES;

pub fn format_quic_config_line(receipt: &EffectiveQuicheConfigReceipt) -> String {
    format!("daemon-quic-config {}", receipt.summary())
}

pub fn format_daemon_stats_line(
    stats: &DaemonStats,
    receipt: &EffectiveQuicheConfigReceipt,
) -> String {
    let history = stats
        .history_bytes_accepted
        .values()
        .copied()
        .fold(0, u64::saturating_add);
    format!(
        "daemon-stats tracked_bytes={} peak_tracked_bytes={} limit_bytes={} within_budget={} \
         control_reserve_bytes={} streams_held={} page_sessions_held={} reads_admitted={} \
         history_bytes_accepted={history} live_bytes_accepted={}",
        stats.tracked_bytes,
        stats.peak_tracked_bytes,
        DAEMON_TRACKED_MEMORY_BYTES,
        stats.peak_tracked_bytes <= DAEMON_TRACKED_MEMORY_BYTES,
        receipt.control_reserve_bytes,
        stats.streams_held,
        stats.page_sessions_held,
        stats.reads_admitted,
        stats.live_bytes_accepted,
    )
}

#[cfg(test)]
#[path = "daemon_telemetry_test.rs"]
mod tests;
