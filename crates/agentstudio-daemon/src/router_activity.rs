//! Isolated reader for a local activity sample. Never publishes a place or retains a pin.
use super::{
    Arc, DaemonCommand, HashMap, LinkSerial, Mutex, Ordering, PageEnd, PageFailureReason,
    PageRefusalReason, ReadKey, ReaderSessionId, RouterCredential, RouterHttpClient,
    RouterReadBridge, RouterReadTool, SessionRef, SourcePage, WorkspaceTicketBytes, failed,
    http_tool, lock, refused, router_request_for,
};
use agentstudio_link_wire::{RouterCallArguments, RouterReply};
use serde_json::{Value, json};
use switchboard_session_calls::{PageResponse, SessionCallResponse, WaitingApprovalsResponse};

pub(super) type ActivityCache = HashMap<(LinkSerial, SessionRef), Arc<Mutex<Option<Sample>>>>;
pub(super) struct Sample {
    position: Value,
    // None until quiet. A failed or cancelled replay stays unknown at this position.
    pub(super) answer: Option<Value>,
}

impl RouterReadBridge {
    pub(super) fn start_activity(
        &mut self,
        read: ReadKey,
        session: SessionRef,
        ticket: Option<&WorkspaceTicketBytes>,
    ) -> SourcePage {
        if self.legacy_links.contains(&read.link) {
            return refused(PageRefusalReason::BadRequest);
        }
        let Some(credential) =
            ticket.and_then(|t| RouterCredential::from_ticket_bytes(t.as_bytes()))
        else {
            return refused(PageRefusalReason::NotAdmitted);
        };
        let client = self.client.clone();
        let Some(pin) = self
            .pin_readers
            .begin(read.link, &client, &self.runtime, &credential)
        else {
            return refused(PageRefusalReason::NotAdmitted);
        };
        self.forget_finished();
        self.counters
            .page_reads_started
            .fetch_add(1, Ordering::SeqCst);
        let cache = self
            .activity
            .entry((read.link, session.clone()))
            .or_default()
            .clone();
        let machine = self.machine_id.clone();
        let daemon = self.daemon.clone();
        let task = self.runtime.spawn(async move {
            let probe = Probe {
                client,
                credential,
                reader: pin.reader(),
                machine,
                session,
            };
            let result = probe
                .sample(&cache)
                .await
                .unwrap_or_else(|| json!({"state":"unknown"}));
            drop(pin);
            let page = RouterReply::new(result.to_string().into_bytes()).map_or_else(
                || failed(PageFailureReason::BadFrame),
                |reply| {
                    SourcePage::ending(PageEnd::Answered {
                        item_count: 0,
                        reply: Box::new(reply),
                    })
                },
            );
            Self::send(&daemon, DaemonCommand::AnswerPage { read, page });
        });
        self.reads.insert(read, task.abort_handle());
        SourcePage::answered_later()
    }
}
struct Probe<'a> {
    client: RouterHttpClient,
    credential: RouterCredential,
    reader: &'a ReaderSessionId,
    machine: String,
    session: SessionRef,
}
impl Probe<'_> {
    async fn ask<T: serde::de::DeserializeOwned>(
        &self,
        tool: RouterReadTool,
        args: Value,
    ) -> Option<T> {
        let args = RouterCallArguments::new(args.to_string().into_bytes())?;
        let body = router_request_for(tool, &args, &self.machine, Some(&self.session)).ok()?;
        let reply = self
            .client
            .call(http_tool(tool), &body, &self.credential, self.reader)
            .await
            .ok()?;
        serde_json::from_str(reply.as_str()).ok()
    }
    async fn sample(&self, cache: &Mutex<Option<Sample>>) -> Option<Value> {
        let SessionCallResponse::Ok { address, body, .. } = self
            .ask::<PageResponse>(
                RouterReadTool::Page,
                json!({"selector":{"kind":"newest"},"limit":1}),
            )
            .await?
        else {
            return None;
        };
        if serde_json::to_value(&address).ok()?
            != crate::router_call_shapes::read_address(&self.machine, &self.session)
        {
            return None;
        }
        let Some(turn) = body.open_turn_id else {
            *lock(cache) = None;
            return Some(json!({"state":"idle"}));
        };
        let position = json!([body.history_id, body.as_of, turn]);
        {
            let mut last = lock(cache);
            let Some(previous) = last.as_mut().filter(|p| p.position == position) else {
                *last = Some(Sample {
                    position,
                    answer: None,
                });
                return Some(json!({"state":"running","turnId":turn,"waiting":null}));
            };
            if let Some(answer) = &previous.answer {
                return Some(answer.clone());
            }
            previous.answer = Some(json!({"state":"unknown"}));
        }
        let SessionCallResponse::Ok {
            address: target,
            body: waits,
            ..
        } = self
            .ask::<WaitingApprovalsResponse>(
                RouterReadTool::WaitingApprovals,
                json!({"pinId":body.pin_id}),
            )
            .await?
        else {
            return None;
        };
        if target != address
            || waits.pin_id != body.pin_id
            || waits.history_id != body.history_id
            || waits.as_of != body.as_of
        {
            return None;
        }
        let answer =
            json!({"state":"running","turnId":turn,"waiting":waits.observed.len().min(99)});
        if let Some(previous) = lock(cache).as_mut().filter(|p| p.position == position) {
            previous.answer = Some(answer.clone());
        }
        Some(answer)
    }
}
