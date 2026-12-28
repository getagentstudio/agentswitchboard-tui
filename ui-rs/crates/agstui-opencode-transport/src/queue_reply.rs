use super::{
    Expected, QueueAction, Reply, SanitizedText, Value, conflict, json, json_response, refusal,
};
pub(super) fn queue_reply(expected: Expected, command_id: &str, ending: &Value) -> Reply {
    let unconfirmed = || refusal(409, agstui_projection::router_reason_words::UNKNOWN_OUTCOME);
    let change = ending.pointer("/change/kind").and_then(Value::as_str);
    match (expected, change) {
        (Expected::Queue(QueueAction::SendNow), Some("released"))
        | (Expected::Queue(QueueAction::Delete), Some("deleted"))
        | (Expected::Queue(QueueAction::Resume), Some("resumed")) => {
            Ok(json_response(204, Value::Null))
        }
        (Expected::Queue(QueueAction::PullBack), Some("pulledBack")) => {
            let parts = ending
                .pointer("/change/parts")
                .and_then(Value::as_array)
                .filter(|p| !p.is_empty())
                .ok_or_else(unconfirmed)?;
            let mut text = String::new();
            for part in parts {
                if part.get("kind").and_then(Value::as_str) == Some("attachment")
                    && serde_json::from_value::<crate::prompt_files::ReturnedFile>(part.clone())
                        .is_ok()
                {
                    continue;
                }
                if part.get("kind").and_then(Value::as_str) != Some("text") {
                    return Err(conflict("Full prompt body required"));
                }
                text.push_str(
                    part.get("text")
                        .and_then(Value::as_str)
                        .ok_or_else(unconfirmed)?,
                );
            }
            Ok(json_response(
                200,
                json!({"data":{"command_id":command_id, "text":SanitizedText::sanitize(&text).as_str()}}),
            ))
        }
        _ => Err(unconfirmed()),
    }
}
