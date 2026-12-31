//! The draft stays cancellable while a new Home chat waits for its first file policy.
use super::{
    Batch, ClientTool, Failure, SessionRef, SwitchboardTransport, UPLOAD_CANCELLED, UploadFile,
    cut_off, denied, watch, words,
};
use crate::opencode_transport::Screen;
use adapter_api::transport::Response;
use agentstudio_gateway_contract::session_command_wire::CommandRefusalCause;
use agstui_driving_core::session_choices::{
    ChoicesUnavailableReason as Reason, SessionChoicesState as State,
};
use std::{sync::Arc, time::Duration};

pub(super) fn not_admitted() -> &'static str {
    words::command_refused(CommandRefusalCause::NotAdmitted)
}

pub(super) fn refused(selection: &crate::client_selection::ClientSelection) -> bool {
    selection.choices.state() == State::Unavailable(Reason::Refused)
}

struct PictureStart {
    target: SessionRef,
    revision: Arc<()>,
    alias: String,
}

impl PictureStart {
    fn capture(screen: &Screen, target: &SessionRef) -> Option<Self> {
        let alias = screen.created_start_alias(target)?;
        Some(Self {
            target: target.clone(),
            revision: screen.focus_revision.clone(),
            alias: alias.to_owned(),
        })
    }

    fn current(&self, screen: &Screen) -> bool {
        Arc::ptr_eq(&self.revision, &screen.focus_revision)
            && screen.created_start_alias(&self.target) == Some(self.alias.as_str())
    }

    fn needs_report(&self, screen: &Screen) -> bool {
        matches!(screen.selection.choices.state(), State::AdmissionPending(_))
            && screen
                .selection
                .current
                .as_ref()
                .is_none_or(|(t, _)| t != &self.target)
    }

    fn verify(&self, screen: &Screen) -> Result<(), Response> {
        if !self.current(screen) {
            return Err(denied(words::DISCONNECTED));
        }
        Ok(())
    }
}

fn check_handoff(screen: &Screen, handoff: Option<&watch::Receiver<bool>>) -> Result<(), Response> {
    if let Some(ready) = handoff
        && screen
            .selection
            .files
            .draft
            .as_ref()
            .is_none_or(|draft| draft.cancelled || !draft.restored.same_channel(ready))
    {
        return Err(denied(UPLOAD_CANCELLED));
    }
    Ok(())
}

// Hold cancellation until prepare_files takes the same lock to install the upload.
pub(super) struct PictureWait<'a> {
    owner: &'a SwitchboardTransport,
    start: PictureStart,
    cancel: watch::Receiver<bool>,
    handoff: Option<watch::Receiver<bool>>,
}

impl PictureWait<'_> {
    fn check(&self, screen: &Screen) -> Result<(), Response> {
        self.start.verify(screen)?;
        if *self.cancel.borrow() {
            return Err(denied(UPLOAD_CANCELLED));
        }
        check_handoff(screen, self.handoff.as_ref())
    }

    pub(super) fn finish(&self, screen: &mut Screen) -> Result<(), Response> {
        self.check(screen)?;
        screen.selection.files.policy_wait = None;
        Ok(())
    }
}

impl Drop for PictureWait<'_> {
    fn drop(&mut self) {
        let mut screen = self.owner.lock();
        let files = &mut screen.selection.files;
        if files
            .policy_wait
            .take_if(|sender| self.cancel.same_channel(&sender.subscribe()))
            .is_none()
        {
            return;
        }
        if let Some(ready) = &self.handoff {
            files.draft.take_if(|d| d.restored.same_channel(ready));
        }
        // The foreground wait borrowed the pending chat's background retry.
        // created_start_alias also checks the live link and archive/close status.
        if self.start.current(&screen)
            && self.start.needs_report(&screen)
            && screen.selection.choices_retry.is_none()
        {
            let gate = screen.selection.choices_read.clone();
            self.owner
                .schedule_choices_retry(&mut screen, self.start.target.clone(), gate);
        }
    }
}

impl SwitchboardTransport {
    pub(super) async fn wait_for_picture_policy(
        &self,
        id: &str,
        pending: bool,
        handoff: Option<&watch::Receiver<bool>>,
    ) -> Result<Option<PictureWait<'_>>, Response> {
        let (mut wait, mut gate) = {
            let mut screen = self.lock();
            let Some(target) = screen.focused.as_ref().filter(|t| t.session_id == id) else {
                return Ok(None);
            };
            let files = &screen.selection.files;
            if files.active.is_some() || (!pending && !files.returned.contains_key(target)) {
                return Ok(None);
            }
            if files.policy_wait.is_some() {
                return Err(denied("A prompt is already uploading."));
            }
            let Some(start) = PictureStart::capture(&screen, target) else {
                return Ok(None);
            };
            if !start.needs_report(&screen) {
                return Ok(None);
            }
            check_handoff(&screen, handoff)?;
            if let Some(retry) = screen.selection.choices_retry.take() {
                retry.abort();
            }
            let (sender, cancel) = watch::channel(false);
            screen.selection.files.policy_wait = Some(sender);
            let wait = PictureWait {
                owner: self,
                start,
                cancel,
                handoff: handoff.cloned(),
            };
            (wait, screen.selection.choices_read.clone())
        };

        // SessionChoices counts the initial refusal. Only four more reads
        // can belong to this foreground wait, through the same publication gate.
        for delay in Self::ADMISSION_DELAYS_MS.into_iter().take(4) {
            let deadline = self.clock.now().after(Duration::from_millis(delay));
            loop {
                let changed = self.admission_changed.notified();
                {
                    let screen = self.lock();
                    wait.check(&screen)?;
                    if !wait.start.needs_report(&screen) {
                        return Ok(Some(wait));
                    }
                    if self.clock.now().has_reached(deadline) {
                        break;
                    }
                }
                tokio::select! {
                    biased;
                    _ = wait.cancel.changed() => {},
                    () = self.clock.sleep_until(deadline) => {},
                    () = changed => {},
                }
            }
            let read = self.try_choices(wait.start.target.clone(), true, gate, false);
            tokio::pin!(read);
            let result = loop {
                let changed = self.admission_changed.notified();
                {
                    let screen = self.lock();
                    wait.check(&screen)?;
                }
                tokio::select! {
                    biased;
                    _ = wait.cancel.changed() => {},
                    reply = &mut read => break reply,
                    () = changed => {}
                }
            };
            let Some(next) = result else {
                break;
            };
            gate = next;
        }
        Ok(Some(wait))
    }
}

impl Batch<'_> {
    async fn wait_for_begin(&mut self, delay: u64) -> Result<(), String> {
        let owner = self.transport;
        let deadline = owner.clock.now().after(Duration::from_millis(delay));
        loop {
            let changed = owner.admission_changed.notified();
            if *self.cancel.borrow() {
                return Err(UPLOAD_CANCELLED.into());
            }
            {
                let screen = owner.lock();
                if !self.self_created.as_ref().is_some_and(|revision| {
                    Arc::ptr_eq(revision, &screen.focus_revision)
                        && screen.created_start_alias(&self.target).is_some()
                }) {
                    return Err(words::DISCONNECTED.into());
                }
            }
            if owner.clock.now().has_reached(deadline) {
                return Ok(());
            }
            tokio::select! {
                biased;
                _ = self.cancel.changed() => return Err(UPLOAD_CANCELLED.into()),
                () = owner.clock.sleep_until(deadline) => {},
                () = changed => {},
            }
        }
    }

    pub(super) async fn upload(
        &mut self,
        file: &UploadFile<'_>,
        request_id: String,
        sha256_hex: String,
        number: usize,
        total: usize,
    ) -> Result<String, String> {
        let mut begin = ClientTool::SessionAttachmentBegin {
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
        let mut resumed = false;
        let mut restarted = false;
        let mut admission_delays = SwitchboardTransport::ADMISSION_DELAYS_MS.into_iter();
        loop {
            match self.transfer(file, begin.clone(), number, total).await {
                Ok(stored) => {
                    self.stage = None;
                    return Ok(stored);
                }
                Err(Failure::Unknown) if !resumed => {
                    resumed = true;
                    continue;
                }
                Err(Failure::NotAdmitted) => {
                    let Some(delay) = admission_delays.next() else {
                        return Err(not_admitted().into());
                    };
                    self.wait_for_begin(delay).await?;
                }
                Err(Failure::Retired) if !restarted => {
                    restarted = true;
                    self.stage = None;
                }
                Err(Failure::Unknown | Failure::Retired) => return Err(cut_off()),
                Err(Failure::Stopped(message)) => return Err(message),
            }
            if let ClientTool::SessionAttachmentBegin { request_id, .. } = &mut begin {
                *request_id = self.transport.fresh_id().map_err(|_| cut_off())?;
            }
        }
    }
}
