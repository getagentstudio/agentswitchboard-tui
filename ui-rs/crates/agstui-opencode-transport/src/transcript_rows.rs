//! OpenCode message rows for projected messages: their text, their times and the idle
//! markers that end each turn. OpenCode's footer times a turn from its first prompt after
//! the previous idle marker, so every saved turn needs one once any marker exists.
use agstui_projection::{ProjectedItem, ProjectedMessage, UnsupportedRole};
use serde_json::{Value, json};

/// Saved times before this (2001-09-09 UTC) were never reported, such as a `0` written
/// before the Router recorded first-seen times.
const MIN_REPORTED_EPOCH_MS: u64 = 1_000_000_000_000;

/// A saved time as OpenCode should show it. An unreported time takes `fallback_ms` (when the
/// attachment opened), so a duration never spans back to 1970. A clock that itself reads
/// before 2001 (tests) keeps every nonzero report.
fn shown_time(reported: Option<u64>, fallback_ms: u64) -> u64 {
    match reported {
        Some(at)
            if at >= MIN_REPORTED_EPOCH_MS || (fallback_ms < MIN_REPORTED_EPOCH_MS && at > 0) =>
        {
            at
        }
        _ => fallback_ms,
    }
}

fn startup_notice(text: &str) -> bool {
    let text = text.trim();
    text.is_empty()
        || (text.starts_with('{')
            && text.ends_with('}')
            && [
                "\"availableCommands\"",
                "\"configOptions\"",
                "\"currentModeId\"",
                "\"modes\"",
                "\"commands\"",
            ]
            .iter()
            .any(|key| text.contains(key)))
}

/// A provider's session metadata record. Its title already reaches the session list.
fn session_metadata(role: &UnsupportedRole, source_kind: &str) -> bool {
    source_kind == "sessionInfo"
        && match role {
            UnsupportedRole::Session => true,
            UnsupportedRole::Unknown(kind) => kind.as_str() == "session",
            UnsupportedRole::Assistant => false,
        }
}

pub(crate) fn message_row(message: &ProjectedMessage, fallback_ms: u64) -> Option<Value> {
    let mut text = Vec::new();
    let mut assistant = false;
    let mut user = false;
    for item in &message.items {
        let line = match item {
            ProjectedItem::UserMessage { text, .. } => {
                user = true;
                text.text.as_str().to_owned()
            }
            ProjectedItem::AssistantMessage { text, .. }
            | ProjectedItem::AssistantThinking { text, .. } => {
                assistant = true;
                text.text.as_str().to_owned()
            }
            ProjectedItem::ToolCall(call) => {
                assistant = true;
                call.title
                    .as_ref()
                    .or(call.source_name.as_ref())
                    .map_or("Tool call", |v| v.text.as_str())
                    .to_owned()
            }
            ProjectedItem::Plan { entries, .. } => entries
                .iter()
                .map(|p| p.text.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            ProjectedItem::SessionNotice { text, .. }
            | ProjectedItem::SettingChange { text, .. } => {
                if startup_notice(text.as_str()) {
                    continue;
                }
                text.as_str().to_owned()
            }
            ProjectedItem::OversizedNotice { full_bytes, .. } => {
                format!("Oversized message ({full_bytes} bytes)")
            }
            ProjectedItem::Unsupported {
                role, source_kind, ..
            } => {
                if session_metadata(role, source_kind.as_str()) {
                    continue;
                }
                format!("Unsupported item ({})", source_kind.as_str())
            }
            ProjectedItem::Usage { .. } => continue,
        };
        text.push(line);
    }
    if text.is_empty() {
        return None;
    }
    let body = text.join("\n");
    let span = message.seen_at_ms;
    let created = shown_time(span.map(|s| s.earliest), fallback_ms);
    Some(if assistant {
        // OpenCode re-fetches every unfinished answer when rejoining the tail.
        let completed = shown_time(span.map(|s| s.latest), fallback_ms).max(created);
        json!({
            "id":message.stable_id, "type":"assistant", "agent":"switchboard",
            "model":{"id":"gateway","providerID":"switchboard"},
            "time":{"created":created,"completed":completed}, "content":[{"type":"text","text":body}]
        })
    } else if user {
        json!({"id":message.stable_id,"type":"user","time":{"created":created},"text":body})
    } else {
        let summary: String = body
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())?
            .chars()
            .take(240)
            .collect();
        json!({"id":message.stable_id,"type":"system","time":{"created":created},"text":body,"description":summary})
    })
}

fn turn_end_marker(answer: &Value) -> Value {
    let id = answer.get("id").and_then(Value::as_str).unwrap_or_default();
    let completed = answer.pointer("/time/completed").cloned();
    json!({
        "id":format!("{id}:idle"), "type":"idle", "outcome":"succeeded",
        "time":{"created":completed}
    })
}

/// Rows newest first for the messages `keep` selects, in `window` order (oldest first).
/// A turn ends where a prompt follows an answer. The marker goes with any page that keeps
/// either side, since pages arrive in either order and OpenCode skips an ID it already holds.
/// The newest answer ends a turn only when the transcript is `settled`: complete at its
/// newest edge with no running turn.
pub(crate) fn transcript_rows(
    window: &[ProjectedMessage],
    fallback_ms: u64,
    settled: bool,
    keep: impl Fn(usize, &ProjectedMessage) -> bool,
) -> Vec<Value> {
    let mut rows = Vec::new();
    let mut open_answer: Option<(Value, bool)> = None;
    for (index, message) in window.iter().enumerate() {
        let Some(row) = message_row(message, fallback_ms) else {
            continue;
        };
        let kept = keep(index, message);
        match row.get("type").and_then(Value::as_str) {
            Some("user") => {
                if let Some((marker, answer_kept)) = open_answer.take()
                    && (answer_kept || kept)
                {
                    rows.push(marker);
                }
            }
            Some("assistant") => open_answer = Some((turn_end_marker(&row), kept)),
            _ => {}
        }
        if kept {
            rows.push(row);
        }
    }
    if settled && let Some((marker, true)) = open_answer {
        rows.push(marker);
    }
    rows.reverse();
    rows
}

#[cfg(test)]
#[path = "transcript_rows_test.rs"]
mod tests;
