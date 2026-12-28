use super::{
    ActionRoute, Reply, SessionRef, SwitchboardTransport, Value, action_refusal, json,
    json_response,
};
impl SwitchboardTransport {
    pub fn set_fork_editor(&self, editor: crate::opencode_transport::ForkEditor) {
        let _ = self.fork_editor.set(editor);
    }
    pub(super) async fn fork_reply(
        &self,
        parent: &SessionRef,
        ending: &Value,
        epoch: Option<u64>,
    ) -> Reply {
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
            // The host navigates unconditionally on a successful fork response.
            // When the desktop already opened it behind, end the navigation with
            // the host's declared message response and leave the prompt alone.
            if let Some(editor) = self.fork_editor.get()
                && editor(parent.session_id.clone(), Some((id.into(), epoch)))
                    .await
                    .ok()
                    .flatten()
                    .is_none()
            {
                return Err(action_refusal(ActionRoute::Fork, "Fork ready · F6"));
            }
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
