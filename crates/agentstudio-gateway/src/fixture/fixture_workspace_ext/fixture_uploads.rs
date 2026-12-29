//! Bounded in-memory fixture for stage ordering and replay. The Router owns media checks.
use super::{ClientTool as Tool, MACHINE, SessionRef, SessionSourceError};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use switchboard_session_payloads::session_client::MAX_ATTACHMENT_BYTES;
#[derive(Default)]
pub(super) struct Uploads(BTreeMap<String, Stage>);
struct Stage {
    target: SessionRef,
    name: String,
    media_type: String,
    encoded: u64,
    digest: String,
    body: String,
    expires: u64,
    stored: Option<Value>,
}
impl Stage {
    fn progress(&self, id: &str) -> Value {
        json!({"kind":"staging","address":{"machineId":MACHINE,"sessionId":self.target.session_id,"attachmentGeneration":1},"stageId":id,"expiresAtMs":self.expires,"receivedBytes":self.body.len()})
    }
}
impl Uploads {
    pub(super) fn metadata(&self, id: &str) -> Option<(&SessionRef, Value)> {
        let stage = self.0.get(id)?;
        let bytes = stage.stored.as_ref()?.get("bytes")?.as_u64()?;
        Some((
            &stage.target,
            json!({"kind":"attachment","attachmentId":id,"name":stage.name,"mediaType":stage.media_type,"bytes":bytes}),
        ))
    }
    pub(super) fn answer(&mut self, tool: Tool, now: u64) -> Result<Value, SessionSourceError> {
        use SessionSourceError::Denied;
        self.0.retain(|_, s| s.expires > now);
        match tool {
            Tool::SessionAttachmentBegin {
                target,
                request_id,
                encoded_len,
                sha256_hex,
                expires_at_ms,
                name,
                media_type,
            } => {
                if let Some(old) = self.0.get(&request_id) {
                    if old.target != target
                        || old.encoded != encoded_len
                        || old.digest != sha256_hex
                    {
                        return Err(Denied);
                    }
                    return Ok(old
                        .stored
                        .clone()
                        .unwrap_or_else(|| old.progress(&request_id)));
                }
                if self.0.len() >= 32
                    || encoded_len > MAX_ATTACHMENT_BYTES.div_ceil(3) * 4
                    || expires_at_ms <= now
                {
                    return Err(Denied);
                }
                let stage = Stage {
                    target,
                    name,
                    media_type,
                    encoded: encoded_len,
                    digest: sha256_hex,
                    body: String::new(),
                    expires: expires_at_ms,
                    stored: None,
                };
                let reply = stage.progress(&request_id);
                self.0.insert(request_id, stage);
                Ok(reply)
            }
            Tool::SessionAttachmentAppend {
                target,
                stage_id,
                offset,
                piece,
            } => {
                let stage = self
                    .0
                    .get_mut(&stage_id)
                    .filter(|s| s.target == target && s.stored.is_none())
                    .ok_or(Denied)?;
                if offset != stage.body.len() as u64
                    || offset.saturating_add(piece.len() as u64) > stage.encoded
                {
                    return Err(Denied);
                }
                stage.body.push_str(&piece);
                Ok(stage.progress(&stage_id))
            }
            Tool::SessionAttachmentFinalize { target, stage_id } => {
                let stage = self
                    .0
                    .get_mut(&stage_id)
                    .filter(|s| s.target == target && s.stored.is_none())
                    .ok_or(Denied)?;
                if stage.encoded != stage.body.len() as u64
                    || crate::session::command_requests::sha256_hex(stage.body.as_bytes())
                        != stage.digest
                {
                    return Err(Denied);
                }
                let bytes = stage.body.len() / 4 * 3
                    - stage
                        .body
                        .bytes()
                        .rev()
                        .take_while(|b| *b == b'=')
                        .take(2)
                        .count();
                if bytes as u64 > MAX_ATTACHMENT_BYTES {
                    return Err(Denied);
                }
                stage.expires = now.saturating_add(600000);
                let reply = json!({"kind":"attachmentStored","attachmentId":stage_id,"bytes":bytes,"expiresAtMs":stage.expires});
                stage.stored = Some(reply.clone());
                stage.body.clear();
                Ok(reply)
            }
            Tool::SessionAttachmentCancel { target, stage_id } => {
                if !self
                    .0
                    .get(&stage_id)
                    .is_some_and(|s| s.target == target && s.stored.is_none())
                {
                    return Err(Denied);
                }
                self.0.remove(&stage_id);
                Ok(
                    json!({"kind":"cancelled","stageId":stage_id,"address":{"machineId":MACHINE,"sessionId":target.session_id,"attachmentGeneration":1}}),
                )
            }
            _ => Err(Denied),
        }
    }
}

#[cfg(test)]
#[path = "fixture_uploads_test.rs"]
mod tests;
