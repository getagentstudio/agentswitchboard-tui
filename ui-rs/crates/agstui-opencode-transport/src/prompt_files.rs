//! Window-owned handles only. The Router owns returned file bodies and
//! each upload future owns its encoded input until completion.
use agentstudio_gateway_contract::session_contract::SessionRef;
use serde::Deserialize;
use std::collections::HashMap;
use tokio::sync::watch;

#[derive(Default)]
pub(crate) struct FileState {
    pub digest: Option<fn(&[u8]) -> String>,
    pub draft: Option<PendingDraft>,
    pub policy_wait: Option<watch::Sender<bool>>,
    pub active: Option<ActiveUpload>,
    pub returned: HashMap<SessionRef, ReturnedFiles>,
    pub refused: bool,
    pub refused_local_pdf: Option<SessionRef>,
    pub finished: Option<(SessionRef, bool)>,
}
pub(crate) struct PendingDraft {
    pub session: String,
    pub restored: watch::Receiver<bool>,
    pub cancelled: bool,
}
pub(crate) struct ActiveUpload {
    pub target: SessionRef,
    pub id: String,
    pub progress: String,
    pub cancel: watch::Sender<bool>,
    pub committing: bool,
}
impl FileState {
    pub fn cancel(&mut self) -> bool {
        if let Some(active) = &self.active
            && !active.committing
        {
            active.cancel.send_replace(true);
            true
        } else if let Some(wait) = &self.policy_wait {
            wait.send_replace(true);
            true
        } else if let Some(draft) = &mut self.draft
            && (*draft.restored.borrow() || draft.restored.has_changed().is_ok())
        {
            draft.cancelled = true;
            true
        } else {
            false
        }
    }
}
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReturnedFile {
    pub attachment_id: String,
    pub name: String,
    pub media_type: String,
    pub bytes: u64,
    pub expires_at_ms: Option<u64>,
}
#[derive(Clone)]
pub(crate) struct ReturnedFiles {
    pub command: String,
    pub files: Vec<ReturnedFile>,
    pub until: u64,
}
impl ReturnedFiles {
    pub fn line(&self, now: u64) -> String {
        if now >= self.until {
            return "The files have expired. Attach them again.".into();
        }
        let mut names = self
            .files
            .iter()
            .take(2)
            .map(|f| agstui_projection::router_reason_words::file_name(&f.name))
            .collect::<Vec<_>>()
            .join(", ");
        let count = self.files.len();
        if count > 2 {
            names.push_str(&format!(" and {} more", count - 2));
        }
        let noun = if count == 1 { "file" } else { "files" };
        format!("{count} {noun}: {names}")
    }
}
pub(crate) struct UploadFile<'a> {
    pub name: String,
    pub media_type: &'a str,
    pub bytes: u64,
    pub encoded: &'a str,
}

pub(crate) fn basename(raw: &str) -> Option<String> {
    let name = raw.rsplit(['/', '\\']).next()?;
    (!matches!(name, "" | "." | "..") && name.len() <= 200 && !name.chars().any(char::is_control))
        .then(|| name.to_owned())
}

pub(crate) fn encoded_bytes(text: &str) -> Option<u64> {
    if text.is_empty() || !text.len().is_multiple_of(4) {
        return None;
    }
    let body = text.trim_end_matches('=');
    let pad = text.len() - body.len();
    if pad > 2
        || !body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
    {
        return None;
    }
    u64::try_from(text.len() / 4 * 3 - pad).ok()
}
