//! OpenCode inserts the selected path into the prompt. The file belongs
//! to the session's Mac, so no file content is read here.
use crate::{
    SwitchboardTransport, client_catalog::denied, client_selection::program,
    opencode_route_table::json_response, opencode_transport::Reply,
};
use adapter_api::generated::PromptInputFileAttachment;
use agentstudio_gateway_contract::session_commands_ext_wire::{
    ClientTool,
    client::{ActionAvailability, FileFilter, FileResults},
};
use agstui_projection::router_reason_words as words;
use serde_json::json;
use url::Url;

pub(crate) fn text_reference(file: &PromptInputFileAttachment, text: &str) -> bool {
    file.uri.starts_with("file:")
        && file
            .mention
            .as_ref()
            .is_some_and(|mark| !mark.text.is_empty() && text.contains(&mark.text))
}

impl SwitchboardTransport {
    pub(crate) async fn find_mentions(&self, url: &Url) -> Reply {
        let mut query = String::new();
        let mut kind = FileFilter::Any;
        let mut limit = 20;
        let mut requested = None;
        for (key, value) in url.query_pairs() {
            match key.as_ref() {
                "query" => query = value.into_owned(),
                "type" => {
                    kind = match value.as_ref() {
                        "file" => FileFilter::File,
                        "directory" => FileFilter::Directory,
                        _ => return Err(denied(words::FILE_TYPE)),
                    }
                }
                "location[directory]" => requested = Some(value.into_owned()),
                "limit" => {
                    limit = value
                        .parse::<u8>()
                        .ok()
                        .filter(|v| (1..=100).contains(v))
                        .ok_or_else(|| denied(crate::READ_FAILED))?
                }
                _ => {}
            }
        }
        let empty = || {
            json_response(
                200,
                json!({"data":[],"location":{"directory":requested.as_deref().unwrap_or_default()}}),
            )
        };
        let (target, revision, directory, refusal, mac, slot, mut superseded) = {
            let mut screen = self.lock();
            let Some(target) = screen.focused.clone() else {
                return Ok(empty());
            };
            let caps = screen
                .selection
                .current
                .as_ref()
                .filter(|(id, _)| *id == target)
                .map(|(_, caps)| caps);
            let directory = caps
                .and_then(|c| c.working_directory.clone())
                .unwrap_or_else(|| "folder not known".into());
            let refusal = if let Some(reason) = screen.selection.send_block(&target) {
                Some(reason.to_owned())
            } else if let Some(crate::client_selection::CatalogNotice::OlderRouter(message)) =
                &screen.selection.catalog_notice
            {
                Some(message.clone())
            } else if screen.archived.contains(&target) {
                Some(words::ARCHIVED.into())
            } else {
                caps.and_then(|c| match c.can.find_files {
                    ActionAvailability::No(reason) => {
                        Some(words::action(reason, program(c.agent_program).1))
                    }
                    ActionAvailability::Yes(_) => None,
                })
            };
            let mac = screen.target_mac(&target);
            // OpenCode only uses the newest completion. Retire the older
            // lookup before another prefix can occupy a relay stream.
            let (cancel, superseded) = tokio::sync::oneshot::channel();
            screen.selection.mention_search = Some(cancel);
            (
                target,
                screen.focus_revision.clone(),
                directory,
                refusal,
                mac,
                screen.selection.mention_slot.clone(),
                superseded,
            )
        };
        if query.len() > 256 || query.contains('\0') {
            return Ok(empty());
        }
        let result = if let Some(reason) = refusal {
            Err(reason)
        } else {
            let lookup = async {
                let _slot = slot.lock().await;
                self.router_tool::<FileResults>(
                    ClientTool::SessionFilesFind {
                        target: target.clone(),
                        query,
                        kind,
                        limit,
                    },
                    &mac,
                )
                .await
            };
            tokio::select! {
                biased;
                _ = &mut superseded => return Ok(empty()),
                result = lookup => result,
            }
        };
        {
            let screen = self.lock();
            if !std::sync::Arc::ptr_eq(&revision, &screen.focus_revision)
                || screen.focused.as_ref() != Some(&target)
            {
                return Ok(empty());
            }
        }
        let message = match result {
            Ok(FileResults::Found { entries, .. }) => {
                let data: Vec<_> = entries
                    .into_iter()
                    .map(|entry| json!({"path":entry.path,"type":entry.kind}))
                    .collect();
                return Ok(json_response(
                    200,
                    json!({"data":data,"location":{"directory":directory}}),
                ));
            }
            Ok(FileResults::Refused { refused }) => words::files(refused).to_owned(),
            Err(message) => message,
        };
        self.emit(
            "switchboard.files.refused",
            json!({"sessionID":target.session_id,"message":message}),
        );
        Ok(empty())
    }
}

#[cfg(test)]
#[path = "file_mentions_test.rs"]
mod tests;
