//! OpenCode step, text and content events for a projected answer.
use crate::{SwitchboardTransport, answer_labels::AnswerLabels};
use adapter_api::generated::{
    SessionMessageAssistantFinish, SessionStepEndedData, SessionTextEndedData,
    SessionTextStartedData,
};
use agstui_projection::ProjectedMessage;
use serde_json::{Value, json};

impl SwitchboardTransport {
    pub(crate) fn start_step(
        &self,
        session: &str,
        message: &ProjectedMessage,
        labels: &AnswerLabels,
    ) {
        let started = crate::transcript_rows::shown_time(
            message.seen_at_ms.map(|span| span.earliest),
            self.clock.now_unix_ms(),
        );
        self.start_step_at(session, message, labels, started);
    }

    fn start_step_at(
        &self,
        session: &str,
        message: &ProjectedMessage,
        labels: &AnswerLabels,
        started: u64,
    ) {
        self.emit(
            "session.step.started",
            json!({
                "sessionID":session, "assistantMessageID":message.stable_id,
                "agent":labels.agent,"model":labels.model(message),
                "started":started
            }),
        );
    }

    pub(crate) fn start_text(&self, session: &str, id: &str, ordinal: i64) {
        self.emit(
            "session.text.started",
            json!(SessionTextStartedData {
                session_id: session.into(),
                assistant_message_id: id.into(),
                ordinal,
            }),
        );
    }

    /// OpenCode writes a finished text to the answer's last text part.
    fn finish_last_text(&self, session: &str, id: &str, content: &[Value], started: bool) {
        let texts = content
            .iter()
            .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|part| part.get("text").and_then(Value::as_str));
        let Some((ordinal, text)) = (0..).zip(texts).last() else {
            return;
        };
        if !started {
            self.start_text(session, id, ordinal);
        }
        self.emit(
            "session.text.ended",
            json!(SessionTextEndedData {
                session_id: session.into(),
                assistant_message_id: id.into(),
                ordinal,
                text: text.to_owned(),
                native: None,
            }),
        );
    }

    // OpenCode upserts an existing step by message ID. Preserve the
    // original times, and never finish a still-streaming step.
    pub(crate) fn correct_step(
        &self,
        session: &str,
        message: &ProjectedMessage,
        labels: &AnswerLabels,
        streaming: bool,
        fallback: u64,
    ) {
        use crate::transcript_rows::shown_time;
        let start = shown_time(message.seen_at_ms.map(|s| s.earliest), fallback);
        self.start_step_at(session, message, labels, start);
        if !streaming {
            let end = shown_time(message.seen_at_ms.map(|s| s.latest), fallback).max(start);
            self.finish_step(session, message, labels, end);
        }
    }

    pub(crate) fn finish_step(
        &self,
        session: &str,
        message: &ProjectedMessage,
        labels: &AnswerLabels,
        completed: u64,
    ) {
        let id = message.stable_id.as_str();
        let usage = labels.usage.answer(message);
        let _ = self.events.send(self.timestamped_event(
            "session.step.ended",
            json!(SessionStepEndedData {
                session_id: session.into(),
                assistant_message_id: id.into(),
                finish: SessionMessageAssistantFinish::Stop,
                raw_finish: None,
                native: None,
                cost: usage.and_then(|r| r.cost).unwrap_or_default(),
                tokens: usage.and_then(|r| r.tokens()).unwrap_or_default(),
                snapshot: None,
                files: None,
            }),
            crate::UNREPORTED_FOLDER,
            completed,
        ));
    }

    // The native store handles individual tool events. A whole-content
    // update alone leaves a loaded tool spinning, or a new one absent.
    pub(crate) fn emit_tool_changes(
        &self,
        session: &str,
        message: &str,
        content: &[Value],
        previous: Option<&Value>,
    ) {
        let prior = previous
            .and_then(|row| row.get("content"))
            .and_then(Value::as_array);
        for tool in content.iter().filter(|part| part["type"] == "tool") {
            let id = &tool["id"];
            let before = prior
                .and_then(|parts| parts.iter().find(|p| p["type"] == "tool" && &p["id"] == id));
            if before == Some(tool) {
                continue;
            }
            let state = &tool["state"];
            if before.is_none() {
                self.emit(
                    "session.tool.input.started",
                    json!({
                        "sessionID":session,"assistantMessageID":message,
                        "id":id,"name":tool["name"]
                    }),
                );
            }
            if state["status"] == "streaming" {
                if before
                    .is_some_and(|old| old.pointer("/state/status").is_some_and(|s| s == "error"))
                {
                    let input = state
                        .get("input")
                        .and_then(Value::as_str)
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                        .unwrap_or_else(|| json!({}));
                    self.emit("session.tool.called",json!({"sessionID":session,"assistantMessageID":message,"id":id,"input":input,"executed":false}));
                }
                continue;
            }
            // The store takes the outcome's input from the last called event.
            // The actual command can arrive with the outcome.
            self.emit(
                "session.tool.called",
                json!({
                    "sessionID":session,"assistantMessageID":message,
                    "id":id,"input":state["input"],"executed":false
                }),
            );
            let kind = match state["status"].as_str() {
                Some("completed") => "session.tool.success",
                Some("error") => "session.tool.failed",
                _ => continue,
            };
            let mut outcome = json!({
                "sessionID":session,"assistantMessageID":message,"id":id,
                "executed":false,"content":state.get("content"),"metadata":state.get("metadata")
            });
            if let (Some(fields), Some(error)) = (outcome.as_object_mut(), state.get("error")) {
                fields.insert("error".into(), error.clone());
            }
            self.emit(kind, outcome);
        }
    }

    pub(crate) fn emit_message_change(
        &self,
        session: &str,
        labels: &AnswerLabels,
        message: &ProjectedMessage,
        previous: Option<&Value>,
        streaming: bool,
        fallback_ms: u64,
    ) {
        let Some(row) = labels.message_row(message, fallback_ms) else {
            return;
        };
        if !streaming && previous == Some(&row) {
            return;
        }
        let id = &message.stable_id;
        if let Some(content) = row.get("content").and_then(Value::as_array) {
            if !streaming && previous.is_none() {
                let started = row
                    .pointer("/time/created")
                    .and_then(Value::as_u64)
                    .unwrap_or(fallback_ms);
                self.start_step_at(session, message, labels, started);
            }
            self.finish_last_text(session, id, content, streaming);
            self.emit_tool_changes(session, id, content, previous);
            let completed = row
                .pointer("/time/completed")
                .and_then(Value::as_u64)
                .unwrap_or(fallback_ms);
            self.finish_step(session, message, labels, completed);
            self.emit(
                "session.message.content.updated",
                json!({
                    "sessionID":session,"messageID":id,"content":content
                }),
            );
        } else if previous.is_none() && row.get("type").and_then(Value::as_str) == Some("system") {
            // An inbox synthetic item can carry the saved notice ID across a reload.
            self.emit("session.inbox.enqueued",json!({
                "sessionID":session,"inboxID":id,
                "item":{"type":"synthetic","delivery":"steer","payload":{"text":row.get("text"),"description":row.get("description")}}
            }));
            self.emit(
                "session.inbox.delivered",
                json!({"sessionID":session,"inboxID":id}),
            );
        } else if previous.is_none() && row.get("type").and_then(Value::as_str) == Some("user") {
            // OpenCode moves a delivered prompt to the tail. Only new prompts belong there.
            self.emit(
                "session.inbox.enqueued",
                json!({
                    "sessionID":session, "inboxID":id,
                    "item":{"type":"user","delivery":"steer","payload":{"text":row.get("text")}}
                }),
            );
            self.emit(
                "session.inbox.delivered",
                json!({"sessionID":session,"inboxID":id}),
            );
        } else {
            self.emit(
                "switchboard.transcript.updated",
                json!({"sessionID":session,"message":row}),
            );
        }
    }
}

impl SwitchboardTransport {
    pub(crate) fn update_tool_activity(
        &self,
        a: &mut crate::attached_session::Attachment,
        connection: agstui_driving_core::ChatConnection,
    ) {
        use agstui_projection::{ProjectedItem, ProjectedToolState as State};
        let current = a.labels.tools.observed(&a.projection, !connection.live());
        if a.labels.tools == current {
            return;
        }
        let previous = std::mem::replace(&mut a.labels.tools, current);
        let mut seen = std::collections::HashSet::new();
        let first = a.first_window.iter().flat_map(|w| w.messages.messages());
        for message in a.projection.messages().iter().chain(first) {
            if !seen.insert(&message.stable_id) || previous.inactive_label(message)==a.labels.tools.inactive_label(message) ||
                !message.items.iter().any(|part|matches!(part,ProjectedItem::ToolCall(c) if matches!(c.state,State::Pending|State::Running{..}))){continue}
            if let Some(row) = a.labels.message_row(message, a.opened_at_ms)
                && let Some(content) = row.get("content").and_then(Value::as_array)
            {
                let old = crate::transcript_rows::render_row(
                    message,
                    a.opened_at_ms,
                    previous.inactive_label(message),
                    false,
                );
                self.emit_tool_changes(
                    &a.target.session_id,
                    &message.stable_id,
                    content,
                    old.as_ref(),
                );
            }
        }
        a.labels.pending_rows.borrow_mut().update_older(
            self,
            &a.target.session_id,
            &previous,
            &a.labels.tools,
            &seen,
        );
    }
}
