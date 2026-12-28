//! One prompt owns its pieces until all their handles can be submitted together.
use crate::{
    SwitchboardTransport,
    client_catalog::denied,
    client_selection::{CatalogNotice, program},
    prompt_files::{ActiveUpload, ReturnedFiles, UploadFile, basename, encoded_bytes},
};
use adapter_api::{generated::PromptInputFileAttachment, transport::Response};
use agentstudio_gateway_contract::{
    session_commands_ext_wire::{
        ATTACHMENT_PIECE_BYTES, ClientTool, CommandResponse, Routed, StageResponse,
        client::{ActionAvailability, ActionReason, SessionCapabilities},
    },
    session_contract::SessionRef,
};
use agstui_driving_core::{METADATA_CALL_BUDGET, run_with_budget};
use agstui_projection::router_reason_words as words;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::watch;

pub struct PdfRefusal {
    pub message: String,
    pub local: bool,
}

pub const UPLOAD_CANCELLED: &str = "Upload cancelled. Your text is still here.";
fn cut_off() -> String {
    words::refusal("stageRetired")
}
fn mb(bytes: u64) -> String {
    let tenths = bytes.saturating_add(50_000) / 100_000;
    if tenths.is_multiple_of(10) {
        format!("{} MB", tenths / 10)
    } else {
        format!("{}.{} MB", tenths / 10, tenths % 10)
    }
}
fn refused_by_type(media: &str, caps: &SessionCapabilities) -> bool {
    matches!(
        caps.can.attach,
        ActionAvailability::Yes(_) | ActionAvailability::No(ActionReason::NotLoaded)
    ) && !caps.attachments.media_types.iter().any(|m| m == media)
}

fn validate(name: &str, media: &str, bytes: u64, caps: &SessionCapabilities) -> Result<(), String> {
    let agent = program(caps.agent_program).1;
    let shown = words::file_name(name);
    if let ActionAvailability::No(reason) = caps.can.attach
        && reason != ActionReason::NotLoaded
    {
        if reason == ActionReason::AgentCannot {
            return Err(format!(r#"{agent} can't take "{shown}"."#));
        }
        return Err(words::file_notice(name, &words::action(reason, agent)));
    }
    if !matches!(
        media,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "application/pdf"
    ) {
        return Err(words::file_notice(name, words::FILE_TYPE));
    }
    if refused_by_type(media, caps) {
        return Err(words::unsupported_attachment(agent, media));
    }
    if bytes > caps.attachments.max_bytes {
        return Err(words::file_size_notice(
            name,
            &mb(bytes),
            agent,
            &mb(caps.attachments.max_bytes),
        ));
    }
    Ok(())
}

pub(crate) struct Batch<'a> {
    transport: &'a SwitchboardTransport,
    target: SessionRef,
    id: String,
    cancel: watch::Receiver<bool>,
    stage: Option<String>,
    taken: Option<ReturnedFiles>,
    pub ids: Vec<String>,
    accepted: bool,
}
impl Drop for Batch<'_> {
    fn drop(&mut self) {
        if let Some(stage_id) = self.stage.take() {
            let backend = self.transport.backend.clone();
            let clock = self.transport.clock.clone();
            let target = self.target.clone();
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    let _ = run_with_budget(
                        clock.as_ref(),
                        METADATA_CALL_BUDGET,
                        backend
                            .client_tool(ClientTool::SessionAttachmentCancel { target, stage_id }),
                    )
                    .await;
                });
            }
        }
        let mut screen = self.transport.lock();
        let state = &mut screen.selection.files;
        if state
            .active
            .as_ref()
            .is_some_and(|active| active.id == self.id)
        {
            state.active = None;
            state.finished = Some((self.target.clone(), self.accepted));
            if self.accepted
                && let Some(taken) = &self.taken
                && state
                    .returned
                    .get(&self.target)
                    .is_some_and(|old| old.command == taken.command)
            {
                state.returned.remove(&self.target);
            }
        }
        drop(screen);
        self.transport.notify_change();
    }
}
impl SwitchboardTransport {
    pub fn with_attachment_digest(self, digest: fn(&[u8]) -> String) -> Self {
        self.lock().selection.files.digest = Some(digest);
        self
    }
    // Installed by key capture before OpenCode clears its composer.
    pub fn hold_for_draft(&self, session: String) -> watch::Sender<bool> {
        let (ready, restored) = watch::channel(false);
        let mut screen = self.lock();
        let draft = &mut screen.selection.files.draft;
        let cancelled = draft
            .as_ref()
            .is_some_and(|old| old.session == session && old.cancelled);
        *draft = Some(crate::prompt_files::PendingDraft {
            session,
            restored,
            cancelled,
        });
        ready
    }
    pub fn cancel_upload(&self) -> bool {
        self.lock().selection.files.cancel()
    }
    /// Only an explicit directory entry for the focused session can make a path useful.
    pub fn pdf_refusal(&self, session: &str) -> Option<PdfRefusal> {
        let screen = self.lock();
        let target = screen
            .focused
            .as_ref()
            .filter(|t| t.session_id == session)?;
        let (_, caps) = screen
            .selection
            .current
            .as_ref()
            .filter(|(active, _)| active == target)?;
        if !refused_by_type("application/pdf", caps) {
            return None;
        }
        Some(PdfRefusal {
            message: words::unsupported_attachment(
                program(caps.agent_program).1,
                "application/pdf",
            ),
            local: self.target_is_local(&screen, target),
        })
    }

    fn target_is_local(
        &self,
        screen: &crate::opencode_transport::Screen,
        target: &SessionRef,
    ) -> bool {
        self.listed_on(screen, &target.session_id)
            .ok()
            .filter(|(listed, _)| listed == target)
            .is_some_and(|(_, row)| {
                screen.selection.machines.as_ref().is_some_and(|machines| {
                    machines
                        .iter()
                        .any(|machine| machine.this_mac && machine.machine_id == row.machine_id)
                })
            })
    }

    /// A failed first prompt may have returned to Home. Only its original
    /// creation attempt can claim that session's path replacement.
    pub fn take_local_pdf_retry(&self, session: Option<&str>) -> bool {
        let mut screen = self.lock();
        let Some(target) = screen.selection.files.refused_local_pdf.take() else {
            return false;
        };
        match session {
            Some(id) => screen.focused.as_ref() == Some(&target) && target.session_id == id,
            None => {
                screen
                    .selection
                    .attempt
                    .as_ref()
                    .and_then(|attempt| attempt.created.as_ref())
                    == Some(&target)
            }
        }
    }

    pub fn take_file_refusal(&self) -> bool {
        std::mem::take(&mut self.lock().selection.files.refused)
    }
    pub fn uploading(&self) -> bool {
        self.lock().selection.files.active.is_some()
    }
    pub fn file_line(&self) -> Option<String> {
        let screen = self.lock();
        let target = screen.focused.as_ref()?;
        let state = &screen.selection.files;
        if let Some(active) = state.active.as_ref().filter(|a| &a.target == target) {
            return Some(active.progress.clone());
        }
        Some(state.returned.get(target)?.line(self.clock.now_unix_ms()))
    }
    pub fn clear_returned_files(&self) {
        self.update_screen(|screen| {
            if let Some(target) = &screen.focused
                && screen.selection.files.active.is_none()
            {
                screen.selection.files.returned.remove(target);
            }
        });
    }
    pub fn take_upload_result(&self) -> Option<(String, bool)> {
        self.lock()
            .selection
            .files
            .finished
            .take()
            .map(|(target, ok)| (target.session_id, ok))
    }

    pub(crate) async fn prepare_files<'a>(
        &'a self,
        id: &str,
        command: &str,
        text: &str,
        files: &[PromptInputFileAttachment],
    ) -> Result<Option<Batch<'a>>, Response> {
        self.lock().selection.files.refused_local_pdf = None;
        let mut pending = Vec::new();
        for file in files {
            if crate::file_mentions::text_reference(file, text) {
                continue;
            }
            let name = basename(file.name.as_deref().unwrap_or("attachment"))
                .ok_or_else(|| denied(words::FILE_TYPE))?;
            let invalid = || denied(&words::file_notice(&name, words::FILE_TYPE));
            let (media_type, encoded) = file
                .uri
                .strip_prefix("data:")
                .and_then(|data| data.split_once(";base64,"))
                .ok_or_else(invalid)?;
            let bytes = encoded_bytes(encoded).ok_or_else(invalid)?;
            pending.push(UploadFile {
                name,
                media_type,
                bytes,
                encoded,
            });
        }
        let mut handoff = {
            let screen = self.lock();
            let state = &screen.selection.files;
            state
                .draft
                .as_ref()
                .filter(|d| {
                    d.session == id
                        && (!files.is_empty()
                            || screen
                                .focused
                                .as_ref()
                                .is_some_and(|target| state.returned.contains_key(target)))
                })
                .map(|d| d.restored.clone())
        };

        if let Some(ready) = &mut handoff
            && ready.wait_for(|done| *done).await.is_err()
        {
            return Err(denied(UPLOAD_CANCELLED));
        }
        let (mut batch, digest) = {
            let mut screen = self.lock();
            // Keep cancellation available through the handoff. The same lock
            // protects removing the draft and installing the active upload.
            if let Some(ready) = handoff {
                let Some(draft) = screen
                    .selection
                    .files
                    .draft
                    .take_if(|d| d.restored.same_channel(&ready))
                else {
                    return Err(denied(UPLOAD_CANCELLED));
                };
                if draft.cancelled {
                    return Err(denied(UPLOAD_CANCELLED));
                }
            }
            if pending.is_empty()
                && screen.selection.files.returned.is_empty()
                && screen.selection.files.active.is_none()
            {
                return Ok(None);
            }
            let target = screen
                .focused
                .clone()
                .filter(|t| t.session_id == id)
                .ok_or_else(|| denied(words::DISCONNECTED))?;
            if screen.archived.contains(&target) {
                return Err(denied(words::ARCHIVED));
            }
            if screen.relay_lost.is_some()
                || screen.attachment.as_ref().is_some_and(|a| {
                    a.target == target && (a.lost_at_ms.is_some() || a.projection.revoked())
                })
            {
                return Err(denied(words::DISCONNECTED));
            }
            if let Some(reason) = screen.selection.send_block(&target) {
                return Err(denied(reason));
            }
            let local = pending.iter().any(|f| f.media_type == "application/pdf")
                && self.target_is_local(&screen, &target);
            let selection = &mut screen.selection;
            let taken = selection.files.returned.get(&target).cloned();
            if selection.files.active.is_some() {
                return Err(denied("A prompt is already uploading."));
            }
            if pending.is_empty() && taken.is_none() {
                return Ok(None);
            }
            let Some((_, caps)) = selection.current.as_ref().filter(|(t, _)| t == &target) else {
                let reason = match &selection.catalog_notice {
                    Some(CatalogNotice::OlderRouter(reason)) => reason.clone(),
                    _ => pending
                        .first()
                        .map_or_else(|| words::FILE_TYPE.into(), |f| words::refused_file(&f.name)),
                };
                return Err(denied(&reason));
            };
            let count = pending.len() + taken.as_ref().map_or(0, |f| f.files.len());
            if count > 32 || !u32::try_from(count).is_ok_and(|n| n <= caps.attachments.max_count) {
                return Err(denied(words::TOO_MANY_FILES));
            }
            let mut ids = vec![];
            if let Some(old) = &taken {
                if self.clock.now_unix_ms() >= old.until {
                    return Err(denied("The files have expired. Attach them again."));
                }
                for file in &old.files {
                    validate(&file.name, &file.media_type, file.bytes, caps)
                        .map_err(|msg| denied(&msg))?;
                    ids.push(file.attachment_id.clone());
                }
            }
            for file in &pending {
                if let Err(message) = validate(&file.name, file.media_type, file.bytes, caps) {
                    if local
                        && file.media_type == "application/pdf"
                        && refused_by_type(file.media_type, caps)
                    {
                        selection.files.refused_local_pdf = Some(target);
                    }
                    return Err(denied(&message));
                }
            }
            let (tx, cancel) = watch::channel(false);
            selection.files.finished = None;
            selection.files.active = Some(ActiveUpload {
                target: target.clone(),
                id: command.into(),
                progress: "Preparing files…".into(),
                cancel: tx,
                committing: false,
            });
            (
                Batch {
                    transport: self,
                    target,
                    id: command.into(),
                    cancel,
                    stage: None,
                    taken,
                    ids,
                    accepted: false,
                },
                selection.files.digest,
            )
        };
        self.notify_change();
        let total = pending.len();
        for (index, file) in pending.iter().enumerate() {
            let digest = digest.ok_or_else(|| denied(crate::READ_FAILED))?;
            let key = self.fresh_id()?;
            let hash = digest(file.encoded.as_bytes());
            let stored = batch
                .upload(file, key, hash, index + 1, total)
                .await
                .map_err(|msg| denied(&msg))?;
            batch.ids.push(stored);
        }
        Ok(Some(batch))
    }
}

enum Failure {
    Unknown,
    Stopped(String),
}
impl Batch<'_> {
    pub(crate) fn commit(
        &self,
        screen: &mut crate::opencode_transport::Screen,
    ) -> Result<(), Response> {
        let Some(active) = screen
            .selection
            .files
            .active
            .as_mut()
            .filter(|u| u.id == self.id)
        else {
            return Err(denied(UPLOAD_CANCELLED));
        };
        if *self.cancel.borrow() || screen.focused.as_ref() != Some(&self.target) {
            return Err(denied(UPLOAD_CANCELLED));
        }
        active.committing = true;
        active.progress = "Sending prompt…".into();
        Ok(())
    }
    pub(crate) fn accepted(&mut self) {
        self.accepted = true;
    }
    async fn call<T: DeserializeOwned>(&mut self, tool: ClientTool) -> Result<T, Failure> {
        if *self.cancel.borrow() {
            return Err(Failure::Stopped(UPLOAD_CANCELLED.into()));
        }
        // Begin carries no file body. If cancellation races its response,
        // keep the bounded read so Drop can retire the assigned stage.
        let beginning = matches!(tool, ClientTool::SessionAttachmentBegin { .. });
        let read = run_with_budget(
            self.transport.clock.as_ref(),
            METADATA_CALL_BUDGET,
            self.transport.backend.client_tool(tool),
        );
        let result=tokio::select! {
            biased;
            _ = self.cancel.changed(), if !beginning => return Err(Failure::Stopped(UPLOAD_CANCELLED.into())),
            answer = read => answer,
        }.map_err(|_| Failure::Unknown)?;
        match serde_json::from_value::<Routed<T>>(result).map_err(|_| Failure::Unknown)? {
            Routed::Older(_) => Err(Failure::Stopped(words::older(
                &self.transport.session_mac(&self.target),
            ))),
            Routed::Reply(reply) => Ok(reply),
        }
    }
    async fn upload(
        &mut self,
        file: &UploadFile<'_>,
        request_id: String,
        sha256_hex: String,
        number: usize,
        total: usize,
    ) -> Result<String, String> {
        let begin = ClientTool::SessionAttachmentBegin {
            target: self.target.clone(),
            request_id,
            expires_at_ms: self.transport.clock.now_unix_ms().saturating_add(600_000),
            encoded_len: u64::try_from(file.encoded.len()).map_err(|_| cut_off())?,
            sha256_hex,
            media_type: file.media_type.into(),
            name: file.name.clone(),
        };
        // A lost append resumes at the acknowledged offset. After a lost
        // finalize, begin returns the stored handle for the original request.
        for _ in 0..2 {
            match self.transfer(file, begin.clone(), number, total).await {
                Ok(stored) => {
                    self.stage = None;
                    return Ok(stored);
                }
                Err(Failure::Unknown) => continue,
                Err(Failure::Stopped(message)) => return Err(message),
            }
        }
        Err(cut_off())
    }
    async fn transfer(
        &mut self,
        file: &UploadFile<'_>,
        begin: ClientTool,
        number: usize,
        total: usize,
    ) -> Result<String, Failure> {
        let broken = || Failure::Stopped(cut_off());
        let (stage, mut offset) = match self.call::<StageResponse>(begin).await? {
            StageResponse::AttachmentStored {
                attachment_id,
                bytes,
                ..
            } if bytes == file.bytes => return Ok(attachment_id.as_str().into()),
            StageResponse::Staging {
                stage_id,
                received_bytes,
                ..
            } => (
                stage_id.as_str().to_owned(),
                usize::try_from(received_bytes).map_err(|_| broken())?,
            ),
            StageResponse::Command { response } => return stored(response, file),
            _ => return Err(broken()),
        };
        self.stage = Some(stage.clone());
        if !offset.is_multiple_of(4) || offset > file.encoded.len() {
            return Err(broken());
        }
        while offset < file.encoded.len() {
            self.transport.update_screen(|screen| {
                if let Some(active) = &mut screen.selection.files.active {
                    active.progress = format!(
                        "Uploading {number} of {total} · {}% · Esc Cancel",
                        offset.saturating_mul(100) / file.encoded.len()
                    );
                }
            });
            let end = offset
                .saturating_add(ATTACHMENT_PIECE_BYTES)
                .min(file.encoded.len());
            let piece = file.encoded.get(offset..end).ok_or_else(broken)?;
            let append = ClientTool::SessionAttachmentAppend {
                target: self.target.clone(),
                stage_id: stage.clone(),
                offset: u64::try_from(offset).map_err(|_| broken())?,
                piece: piece.into(),
            };
            match self.call::<StageResponse>(append).await? {
                StageResponse::Staging {
                    stage_id,
                    received_bytes,
                    ..
                } if stage_id.as_str() == stage && usize::try_from(received_bytes) == Ok(end) => {
                    offset = end
                }
                StageResponse::Command { response } => return stored(response, file),
                _ => return Err(broken()),
            }
        }
        let finish = ClientTool::SessionAttachmentFinalize {
            target: self.target.clone(),
            stage_id: stage,
        };
        stored(self.call(finish).await?, file)
    }
}
fn stored(reply: CommandResponse, file: &UploadFile<'_>) -> Result<String, Failure> {
    match reply {
        CommandResponse::AttachmentStored {
            attachment_id,
            bytes,
            ..
        } if bytes == file.bytes => Ok(attachment_id.as_str().into()),
        CommandResponse::Answered { ending, .. } => {
            let value = serde_json::to_value(ending).map_err(|_| Failure::Stopped(cut_off()))?;
            let message = value
                .get("reason")
                .and_then(Value::as_str)
                .map_or_else(cut_off, words::refusal);
            Err(Failure::Stopped(words::file_notice(&file.name, &message)))
        }
        CommandResponse::Refused => Err(Failure::Stopped(words::refused_file(&file.name))),
        CommandResponse::Unavailable { .. } => Err(Failure::Unknown),
        CommandResponse::AttachmentStored { .. } => Err(Failure::Stopped(cut_off())),
    }
}

#[cfg(test)]
#[path = "attachment_upload_test.rs"]
mod tests;
