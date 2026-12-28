//! A side question starts in the confirmed child through the ordinary chat routes.
use crate::{SwitchboardTransport, opencode_route_table::ActionRoute};
use agstui_projection::router_reason_words::{REQUEST_FAILED, request_reason};
use futures_util::StreamExt;
use serde_json::json;

pub(crate) async fn reason(mut error: adapter_api::transport::Response) -> String {
    let Some(Ok(body)) = error.body.next().await else {
        return REQUEST_FAILED.into();
    };
    request_reason(&String::from_utf8_lossy(&body))
}

impl SwitchboardTransport {
    pub async fn send_fork_question(
        &self,
        child: &str,
        question: &str,
    ) -> Result<Option<String>, String> {
        let rename = json!({"title":format!("btw: {question}")}).to_string();
        let warning = match self
            .session_action(child, ActionRoute::Rename, rename.as_bytes())
            .await
        {
            Ok(_) => None,
            Err(error) => Some(reason(error).await),
        };
        let body = json!({"text":question}).to_string();
        match self.command(child, Some(body.as_bytes())).await {
            Ok(_) => Ok(warning),
            Err(error) => Err(reason(error).await),
        }
    }
}
