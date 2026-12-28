use super::{
    ActionRoute, Reply, SessionRef, SwitchboardTransport, Value, action_refusal, json,
    json_response,
};
impl SwitchboardTransport {
    pub(super) async fn fork_reply(&self, parent: &SessionRef, ending: &Value) -> Reply {
        let id = ending
            .pointer("/child/sessionId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && *id != parent.session_id)
            .ok_or_else(|| {
                action_refusal(
                    ActionRoute::Fork,
                    agstui_projection::router_reason_words::UNKNOWN_OUTCOME,
                )
            })?;
        if self.refresh_sessions().await
            && let Ok((target, session)) = self.listed(id)
            && target.endpoint == parent.endpoint
        {
            self.remember_fork(parent, target);
            return Ok(json_response(
                200,
                json!({"data":self.listed_info(&session)}),
            ));
        }
        Err(action_refusal(
            ActionRoute::Fork,
            "Fork created, refresh sessions to open it",
        ))
    }
}
