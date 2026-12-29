//! OpenCode message rows for projected messages: their text, their times and the idle
//! markers that end each turn. OpenCode's footer times a turn from its first prompt after
//! the previous idle marker, so every saved turn needs one once any marker exists.
use crate::{
    assistant_content::assistant_content,
    plain_rows::{message_words, plain_line},
    tool_parts::CallTime,
};
use agstui_projection::{ProjectedItem, ProjectedMessage};
use serde_json::{Value, json};

/// Saved times before this (2001-09-09 UTC) were never reported, such as a `0` written
/// before the Router recorded first-seen times.
const MIN_REPORTED_EPOCH_MS: u64 = 1_000_000_000_000;

/// A saved time as OpenCode should show it. An unreported time takes `fallback_ms` (when the
/// attachment opened), so a duration never spans back to 1970. A clock that itself reads
/// before 2001 (tests) keeps every nonzero report.
pub(crate) fn shown_time(reported: Option<u64>, fallback_ms: u64) -> u64 {
    match reported {
        Some(at)
            if at >= MIN_REPORTED_EPOCH_MS || (fallback_ms < MIN_REPORTED_EPOCH_MS && at > 0) =>
        {
            at
        }
        _ => fallback_ms,
    }
}

// OpenCode resolves this disabled reference to the program name.
pub(crate) fn unreported_model() -> Value {
    json!({"id":"unreported","providerID":"switchboard"})
}

#[cfg(test)]
pub(crate) fn message_row(message: &ProjectedMessage, fallback_ms: u64) -> Option<Value> {
    render_row(message, fallback_ms, None, false)
}

impl crate::answer_labels::AnswerLabels {
    pub(crate) fn message_row(
        &self,
        message: &ProjectedMessage,
        fallback_ms: u64,
    ) -> Option<Value> {
        let inactive = self.tools.inactive_label(message);
        let compact = message
            .turn_id
            .as_ref()
            .is_some_and(|id| self.compactions.contains(id));
        let mut row = render_row(message, fallback_ms, inactive, compact)?;
        if let Some(reading) = self.usage.answer(message)
            && let Some(fields) = row.as_object_mut()
        {
            if let Some(tokens) = reading.tokens() {
                fields.insert("tokens".into(), json!(tokens));
            }
            if let Some(cost) = reading.cost {
                fields.insert("cost".into(), cost.into());
            }
        }
        self.pending_rows.borrow_mut().remember(message, inactive);
        Some(row)
    }
}
pub(crate) fn render_row(
    message: &ProjectedMessage,
    fallback_ms: u64,
    inactive: Option<&'static str>,
    compact: bool,
) -> Option<Value> {
    let span = message.seen_at_ms;
    let created = shown_time(span.map(|s| s.earliest), fallback_ms);
    let answer = message.items.iter().any(|item| {
        matches!(
            item,
            ProjectedItem::AssistantMessage { .. }
                | ProjectedItem::AssistantThinking { .. }
                | ProjectedItem::ToolCall(_)
                | ProjectedItem::Plan { .. }
        )
    });
    if answer {
        // OpenCode re-fetches every unfinished answer when rejoining the tail.
        let completed = shown_time(span.map(|s| s.latest), fallback_ms).max(created);
        let time = CallTime {
            created: epoch_ms(created),
            inactive,
            compact,
            completed: epoch_ms(completed),
        };
        use adapter_api::generated::SessionMessageAssistantContentItem as Part;
        let mut content = assistant_content(&message.items, time);
        content.retain(|part| match part {
            Part::Text(body) => !body.text.trim().is_empty(),
            Part::Reasoning(body) => !body.text.trim().is_empty(),
            Part::Tool(_) | Part::Unknown(_) => true,
        });
        if content.is_empty() {
            return None;
        }
        if content
            .iter()
            .all(|part| matches!(part, Part::Reasoning(_)))
        {
            for part in &mut content {
                if let Part::Reasoning(body) = part {
                    *part = crate::plain_rows::text_part(std::mem::take(&mut body.text));
                }
            }
        }
        return Some(json!({
            "id":message.stable_id, "type":"assistant", "agent":"Agent",
            "model":unreported_model(),
            "time":{"created":created,"completed":completed},
            "content":content
        }));
    }
    let mut user = false;
    let mut lines = Vec::new();
    for item in &message.items {
        if let ProjectedItem::UserMessage { text, .. } = item {
            user = true;
            lines.push(message_words(text));
        } else {
            lines.extend(plain_line(item));
        }
    }
    if lines.is_empty() {
        return None;
    }
    let body = lines.join("\n");
    Some(if user {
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

/// OpenCode's own type for a time. Milliseconds since 1970 stay whole in it.
fn epoch_ms(at: u64) -> f64 {
    Value::from(at).as_f64().unwrap_or_default()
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
    labels: &crate::answer_labels::AnswerLabels,
    fallback_ms: u64,
    settled: bool,
    keep: impl Fn(usize, &ProjectedMessage) -> bool,
) -> Vec<Value> {
    let mut rows = Vec::new();
    let mut open_answer: Option<(Value, bool)> = None;
    for (index, message) in window.iter().enumerate() {
        let Some(mut row) = labels.message_row(message, fallback_ms) else {
            continue;
        };
        labels.label(&mut row, message);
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

#[cfg(test)]
#[path = "assistant_content_test.rs"]
mod assistant_content_tests;
