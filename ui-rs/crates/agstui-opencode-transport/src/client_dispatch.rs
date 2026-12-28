use crate::{
    SwitchboardTransport,
    opencode_route_table::{MessageRoute, Route, json_response, route},
    opencode_transport::Reply,
    page_cursors::PageQuery,
};
use adapter_api::transport::Request;
use serde_json::{Value, json};
impl SwitchboardTransport {
    // Only the submit sequence (agent, model, prompt) may finish on the
    // retired ID. It can never select or reopen a chat.
    fn admission_id(&self, id: &str) -> String {
        let screen = self.lock();
        if let Some((alias, target)) = &screen.selection.admission_alias
            && alias == id
            && screen.focused.as_ref() == Some(target)
        {
            return target.session_id.clone();
        }
        screen.selection.resolve(id)
    }

    pub(crate) async fn dispatch(&self, request: Request) -> Reply {
        if request.method == "GET" && request.url.path() == "/api/fs/find" {
            return self.find_mentions(&request.url).await;
        }
        if request.method == "GET"
            && let Some(path) = request.url.path().strip_prefix("/api/")
            && matches!(
                path,
                "agent" | "model" | "model/default" | "provider" | "command" | "skill"
            )
            && let Some(reply) = self.catalog_response(path, &request.url).await
        {
            return Ok(reply);
        }
        if request.method == "POST" && self.relay_is_closed() {
            return Err(crate::client_catalog::denied(
                agstui_projection::router_reason_words::DISCONNECTED,
            ));
        }
        let body = request.body.as_deref().unwrap_or_default();
        if request.url.path() == "/api/switchboard/folder" {
            return self.folders(body).await;
        }
        let starting = request.method == "POST" && request.url.path() == "/api/session";
        let route = route(request.method, request.url.path());
        if (starting
            || matches!(
                &route,
                Route::Prompt(_) | Route::Command(_) | Route::Action(..) | Route::FormAnswer { .. }
            ))
            && let Some(dismiss) = self
                .before_action
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        {
            dismiss();
        }
        if starting {
            return self.start_session(body).await;
        }
        match route {
            Route::Static(response) => Ok(response),
            Route::Events => Ok(self.event_stream()),
            Route::Sessions if request.url.query_pairs().any(|(key, _)| key == "parentID") => {
                // The directory has no parent links. Report only known family
                // members, without turning a family sync into a picker refresh.
                let state = self.lock();
                let parent = request
                    .url
                    .query_pairs()
                    .find(|(key, _)| key == "parentID")
                    .map(|(_, id)| id);
                let rows = match state.core.session_list() {
                    agstui_driving_core::SessionListViewState::Loaded { sessions, .. } => sessions
                        .iter()
                        .map(|session| state.listed_info(session))
                        .filter(|info| {
                            info.get("parentID").and_then(Value::as_str) == parent.as_deref()
                        })
                        .collect::<Vec<_>>(),
                    _ => Vec::new(),
                };
                Ok(json_response(
                    200,
                    json!({"data":rows,"cursor":{},"partial":true}),
                ))
            }
            Route::Sessions => self.sessions().await,
            Route::ActiveSessions => self.active_sessions(),
            Route::SessionMetadata(id) => self.session_metadata(id).await,
            Route::View(id) => self.view_session(id, body),
            Route::Messages(id) => {
                let (MessageRoute::Page(session) | MessageRoute::Message(session, _)) = &id;
                if self.is_starting(session) {
                    return Ok(json_response(200, json!({"data":[],"cursor":{}})));
                }
                self.wait_for_focus(session).await;
                // Only explicit navigation changes focus. The page checks the active session.
                self.page(id, PageQuery::from_url(&request.url)).await
            }
            Route::SwitchAgent(id) => self.set_selection(&self.admission_id(id), body, true).await,
            Route::SwitchModel(id) => {
                self.set_selection(&self.admission_id(id), body, false)
                    .await
            }
            Route::Command(id) | Route::Prompt(id) => {
                let is_command = request.url.path().ends_with("/command");
                let real = self.admission_id(id);
                let refresh = {
                    let screen = self.lock();
                    use agentstudio_gateway_contract::session_commands_ext_wire::client::AgentLoadState;
                    screen
                        .selection
                        .current
                        .as_ref()
                        .filter(|(_, caps)| matches!(caps.state, AgentLoadState::NotLoaded))
                        .map(|(target, _)| target.clone())
                };
                let reply = self.command(&real, Some(body)).await?;
                self.announce_created(id);
                if let Some(target) = refresh {
                    self.refresh_choices(target, true).await;
                }
                if is_command {
                    Ok(json_response(204, Value::Null))
                } else {
                    Ok(reply)
                }
            }
            Route::Inbox(id) => self.inbox(id),
            Route::Action(id, action) => self.session_action(id, action, body).await,
            Route::Approvals { form } => self.approvals(form).await,
            Route::FormAnswer { session, request } => {
                self.answer_form(session, request, body).await
            }
        }
    }
}
