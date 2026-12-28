//! Share the session's admission checks between paste and final submission.
use crate::{SwitchboardTransport, client_selection::program, prompt_files::encoded_bytes};
use agentstudio_gateway_contract::session_commands_ext_wire::client::{
    ActionAvailability, ActionReason, AgentProgram, SessionCapabilities,
};
use agstui_projection::router_reason_words as words;
pub(crate) const MAX_ATTACHMENT_BYTES: u64 = 10 * 1024 * 1024;

fn mb(bytes: u64) -> String {
    let tenths = bytes.saturating_add(50_000) / 100_000;
    if tenths.is_multiple_of(10) {
        format!("{} MB", tenths / 10)
    } else {
        format!("{}.{} MB", tenths / 10, tenths % 10)
    }
}
pub(crate) fn refused_by_type(media: &str, caps: &SessionCapabilities) -> bool {
    matches!(
        caps.can.attach,
        ActionAvailability::Yes(_) | ActionAvailability::No(ActionReason::NotLoaded)
    ) && !caps.attachments.media_types.iter().any(|m| m == media)
}

pub(crate) fn validate(
    name: &str,
    media: &str,
    bytes: u64,
    caps: &SessionCapabilities,
) -> Result<(), String> {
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

impl SwitchboardTransport {
    pub fn pasted_data_refusal(
        &self,
        session: Option<&str>,
        provider: Option<&str>,
        media: &str,
        encoded: &str,
    ) -> Option<String> {
        let Some(bytes) = encoded_bytes(encoded) else {
            return Some(words::FILE_TYPE.into());
        };
        self.pasted_file_refusal(session, provider, "attachment", media, bytes)
    }

    pub fn pasted_file_refusal(
        &self,
        session: Option<&str>,
        provider: Option<&str>,
        name: &str,
        media: &str,
        bytes: u64,
    ) -> Option<String> {
        if let Some(id) = session {
            let screen = self.lock();
            let real = screen.selection.resolve(id);
            let target = screen.focused.as_ref().filter(|t| t.session_id == real)?;
            if let Some(reason) = screen.selection.send_block(target) {
                return Some(reason.to_owned());
            }
            if let Some((_, caps)) = screen
                .selection
                .current
                .as_ref()
                .filter(|(t, _)| t == target)
            {
                return validate(name, media, bytes, caps).err();
            }
        }
        // Home has no session capabilities yet. Only use Router-wide
        // limits and Claude's unconditional refusal of embedded PDFs.
        let agent = [
            AgentProgram::Claude,
            AgentProgram::Cursor,
            AgentProgram::Antigravity,
            AgentProgram::Codex,
        ]
        .into_iter()
        .find(|a| Some(program(*a).0) == provider)?;
        let label = program(agent).1;
        if agent == AgentProgram::Claude && media == "application/pdf" {
            return Some(words::unsupported_attachment(label, media));
        }
        (bytes > MAX_ATTACHMENT_BYTES)
            .then(|| words::file_size_notice(name, &mb(bytes), label, &mb(MAX_ATTACHMENT_BYTES)))
    }
}
