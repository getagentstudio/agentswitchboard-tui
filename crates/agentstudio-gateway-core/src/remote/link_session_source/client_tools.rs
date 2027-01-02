//! Session tools follow the same address lookup, cancellation and ticket checks as other calls.
use super::super::link_command_owner::DirectCall;
use super::{
    CancellationToken, LinkSessionRef, LinkSessionSource, PageAnswer, PageEnd, PageQuery,
    SessionSourceError, TaskSpawner,
};
use SessionSourceError::{Denied, Unavailable};
use agentstudio_gateway_contract::session_commands_ext_wire::ClientTool as Tool;
use agentstudio_link_wire::{
    CommandArguments, CommandCallKind as Kind, RouterCallArguments, RouterReadTool as Read,
    StagePieceBytes, WireVersion, wire_limits::STAGE_PIECE_MAX_BYTES,
};
use serde_json::{Value, json};
use switchboard_session_calls::session_account::{
    SessionAccountOptionsResponse, SessionAccountSwitchResponse,
};
use switchboard_session_calls::{CommandResponse, StageResponse, session_client as client};

fn checked<T: serde::de::DeserializeOwned + serde::Serialize>(
    bytes: &[u8],
) -> Result<Value, SessionSourceError> {
    if bytes == br#"{"kind":"olderRouter"}"# {
        return Ok(json!({"kind":"olderRouter"}));
    }
    let result = serde_json::from_slice::<T>(bytes).map_err(|_| Unavailable)?;
    serde_json::to_value(result).map_err(|_| Unavailable)
}
impl<S: TaskSpawner> LinkSessionSource<S> {
    pub(super) async fn read_local_activity(
        &self,
        target: agentstudio_gateway_contract::session_contract::SessionRef,
        cancel: CancellationToken,
    ) -> agentstudio_gateway_contract::session_activity::Activity {
        use agentstudio_gateway_contract::session_activity::Activity;
        use agentstudio_link_wire::{RouterCallArguments, RouterReadTool};
        if self.version.0 < 2 {
            return Activity::Unknown;
        }
        let Some(session) = self.addresses.link_session(&target) else {
            return Activity::Unknown;
        };
        let Some(arguments) = RouterCallArguments::new(br#"{"activity":true}"#.to_vec()) else {
            return Activity::Unknown;
        };
        let query = PageQuery::RouterCall {
            tool: RouterReadTool::WaitingApprovals,
            arguments,
        };
        let Ok(PageAnswer::Published(page)) = self.pages.ask_page(session, query, &cancel).await
        else {
            return Activity::Unknown;
        };
        match page.end {
            PageEnd::Answered {
                item_count: 0,
                reply,
            } if page.items.is_empty() => {
                serde_json::from_slice(reply.as_bytes()).unwrap_or(Activity::Unknown)
            }
            _ => Activity::Unknown,
        }
    }
    #[must_use]
    pub fn with_wire_version(mut self, version: WireVersion) -> Self {
        self.version = version;
        self
    }
    async fn client_read<T: serde::de::DeserializeOwned + serde::Serialize>(
        &self,
        session: Option<LinkSessionRef>,
        tool: Read,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<Value, SessionSourceError> {
        let arguments =
            RouterCallArguments::new(params.to_string().into_bytes()).ok_or(Unavailable)?;
        let query = PageQuery::RouterCall { tool, arguments };
        match self
            .pages
            .ask(session, query, cancel)
            .await
            .map_err(super::source_error)?
        {
            PageAnswer::Published(page) if page.items.is_empty() => match page.end {
                PageEnd::Answered {
                    item_count: 0,
                    reply,
                } => checked::<T>(reply.as_bytes()),
                _ => Err(Unavailable),
            },
            PageAnswer::Ended(end) => Err(super::source_error(super::page_ending(end))),
            _ => Err(Unavailable),
        }
    }
    pub(super) async fn forward_tool(
        &self,
        tool: Tool,
        cancel: CancellationToken,
    ) -> Result<Value, SessionSourceError> {
        if self.version.0 < 2 {
            return Ok(json!({"kind":"olderRouter"}));
        }
        if self.version.0 < 3
            && matches!(
                tool,
                Tool::SessionAccountOptions { .. } | Tool::SessionAccountSwitch { .. }
            )
        {
            return Ok(json!({"kind":"olderRouter"}));
        }
        if let Tool::SessionStartOptions { workspace_id, .. } = &tool {
            return self
                .client_read::<client::StartOptionsResponse>(
                    None,
                    Read::StartOptions,
                    json!({"workspaceId":workspace_id}),
                    &cancel,
                )
                .await;
        }
        let session = self.addresses.resolve(tool.target().ok_or(Denied)?)?;
        let (kind, params) = match tool {
            // Link v2 has no side read or command discriminants.
            Tool::SessionSideQuestion { .. }
            | Tool::SessionSideQuestionCancel { .. }
            | Tool::SessionSideQuestionStatus { .. }
            | Tool::SessionSideFork { .. }
            | Tool::SessionSideKeep { .. }
            | Tool::SessionSideDispose { .. } => return Ok(json!({"kind":"olderRouter"})),
            Tool::SessionAccountOptions { .. } => {
                return self
                    .client_read::<SessionAccountOptionsResponse>(
                        Some(session),
                        Read::AccountOptions,
                        json!({}),
                        &cancel,
                    )
                    .await;
            }
            Tool::SessionAccountSwitch {
                request_id,
                target_profile_id,
                timing,
                ..
            } => (
                Kind::AccountSwitch,
                json!({"requestId": request_id, "targetProfileId": target_profile_id, "timing": timing}),
            ),
            Tool::SessionCapabilities { .. } => {
                return self
                    .client_read::<client::CapabilitiesResponse>(
                        Some(session),
                        Read::Capabilities,
                        json!({}),
                        &cancel,
                    )
                    .await;
            }
            Tool::SessionStartOptions { .. } => return Err(Denied),
            Tool::SessionFilesFind {
                query, kind, limit, ..
            } => {
                return self
                    .client_read::<client::FilesFindResponse>(
                        Some(session),
                        Read::FilesFind,
                        json!({"query":query,"kind":kind,"limit":limit}),
                        &cancel,
                    )
                    .await;
            }
            Tool::SessionSettingsChange {
                model,
                effort,
                mode,
                ..
            } => {
                let mut params = json!({});
                for (name, value) in [("model", model), ("effort", effort), ("mode", mode)] {
                    if let Some(value) = value {
                        params
                            .as_object_mut()
                            .ok_or(Unavailable)?
                            .insert(name.into(), value.into());
                    }
                }
                (Kind::SettingsChange, params)
            }
            Tool::SessionAttachmentBegin {
                request_id,
                expires_at_ms,
                encoded_len,
                sha256_hex,
                media_type,
                name,
                ..
            } => (
                Kind::StageBegin,
                json!({"requestId":request_id,"expiresAtMs":expires_at_ms,"verb":{"kind":"attachment"},"settings":{},"encodedLen":encoded_len,"sha256Hex":sha256_hex,"mediaType":media_type,"name":name,"isText":false}),
            ),
            Tool::SessionAttachmentCancel { stage_id, .. } => {
                (Kind::StageCancel, json!({"stageId":stage_id}))
            }
            Tool::SessionAttachmentFinalize { stage_id, .. } => {
                (Kind::StageFinalize, json!({"stageId":stage_id}))
            }
            Tool::SessionAttachmentAppend {
                stage_id,
                offset,
                piece,
                ..
            } => {
                return self
                    .append_attachment(session, stage_id, offset, &piece, &cancel)
                    .await;
            }
        };
        let args = CommandArguments::new(params.to_string().into_bytes()).ok_or(Unavailable)?;
        let bytes = self
            .driving
            .get()
            .ok_or(Unavailable)?
            .direct(session, DirectCall::Call(kind, args), &cancel)
            .await?;
        match kind {
            Kind::AccountSwitch => checked::<SessionAccountSwitchResponse>(&bytes),
            Kind::SettingsChange => checked::<client::SettingsChangeResponse>(&bytes),
            Kind::StageFinalize => checked::<CommandResponse>(&bytes),
            Kind::StageBegin | Kind::StageCancel => checked::<StageResponse>(&bytes),
            _ => Err(Unavailable),
        }
    }
    async fn append_attachment(
        &self,
        session: LinkSessionRef,
        stage_id: String,
        mut offset: u64,
        piece: &str,
        cancel: &CancellationToken,
    ) -> Result<Value, SessionSourceError> {
        let owner = self.driving.get().ok_or(Unavailable)?;
        let mut last = None;
        for bytes in piece.as_bytes().chunks(STAGE_PIECE_MAX_BYTES) {
            let stage_seq =
                u32::try_from(offset / STAGE_PIECE_MAX_BYTES as u64).map_err(|_| Denied)?;
            let payload = StagePieceBytes::new(bytes.to_vec()).ok_or(Denied)?;
            let call = DirectCall::Piece {
                stage_id: stage_id.clone(),
                stage_seq,
                payload,
            };
            let response = owner.direct(session.clone(), call, cancel).await?;
            let answer =
                serde_json::from_slice::<StageResponse>(&response).map_err(|_| Unavailable)?;
            offset = offset.checked_add(bytes.len() as u64).ok_or(Denied)?;
            match &answer {
                StageResponse::Staging {
                    stage_id: id,
                    received_bytes,
                    ..
                } if id.as_str() == stage_id && *received_bytes == offset => last = Some(answer),
                StageResponse::Staging { .. } => return Err(Unavailable),
                _ => return serde_json::to_value(answer).map_err(|_| Unavailable),
            }
        }
        serde_json::to_value(last.ok_or(Denied)?).map_err(|_| Unavailable)
    }
}
