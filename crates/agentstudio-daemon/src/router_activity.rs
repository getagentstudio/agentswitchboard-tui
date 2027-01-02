//! Isolated reader for a local activity sample. Never publishes a place or retains a pin.
use super::{
    Arc, DaemonCommand, HashMap, LinkSerial, Mutex, Ordering, PageEnd, PageFailureReason,
    PageRefusalReason, ReadKey, RouterCredential, RouterHttpClient, RouterReadBridge,
    RouterReadTool, SessionRef, SourcePage, WorkspaceTicketBytes, failed, http_tool, lock, refused,
    router_request_for,
};
use agentstudio_link_wire::{RouterCallArguments, RouterReply};
use serde_json::{Value, json};
use switchboard_session_calls::{PageResponse, SessionCallResponse, WaitingApprovalsResponse};

pub(super) type ActivityCache = HashMap<(LinkSerial, SessionRef), Arc<Mutex<Option<Sample>>>>;
pub(super) struct Sample {
    position: Value,
    replay: Replay,
}
enum Replay {
    Due {
        skip: u8,
        delay: u8,
    },
    Reading {
        task: tokio::task::AbortHandle,
        answer: tokio::sync::watch::Receiver<Option<Value>>,
        delay: u8,
    },
    Ready(Value),
}
impl Drop for Replay {
    fn drop(&mut self) {
        if let Self::Reading { task, .. } = self {
            task.abort();
        }
    }
}
impl Sample {
    pub(super) fn answer(&self) -> Option<Value> {
        match &self.replay {
            Replay::Ready(answer) => Some(answer.clone()),
            Replay::Reading { answer, .. } => answer.borrow().clone(),
            Replay::Due { .. } => None,
        }
    }
    // A failed replay leaves one, three, then seven subsequent samples unanswered.
    fn due(&mut self) -> Option<u8> {
        if let Replay::Reading { task, delay, .. } = &self.replay {
            if let Some(value) = self.answer() {
                self.replay = Replay::Ready(value);
            } else if task.is_finished() {
                self.replay = Replay::Due {
                    skip: *delay - 1,
                    delay: (*delay * 2).min(8),
                };
            }
        }
        if let Replay::Due { skip, delay } = &mut self.replay {
            if *skip == 0 {
                return Some(*delay);
            }
            *skip -= 1;
        }
        None
    }
}

impl RouterReadBridge {
    pub(super) fn start_activity(
        &mut self,
        read: ReadKey,
        session: SessionRef,
        ticket: Option<&WorkspaceTicketBytes>,
    ) -> SourcePage {
        if self.link_versions.get(&read.link).is_some_and(|v| v.0 == 1) {
            return refused(PageRefusalReason::BadRequest);
        }
        let Some(credential) =
            ticket.and_then(|t| RouterCredential::from_ticket_bytes(t.as_bytes()))
        else {
            return refused(PageRefusalReason::NotAdmitted);
        };
        let client = self.client.background();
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
        let slots = self.replay_slots.clone();
        let clock = self.clock.clone();
        let task = self.runtime.spawn(async move {
            let probe = Probe {
                client,
                credential,
                pin,
                clock,
                slots,
                machine,
                session,
            };
            let result = probe
                .sample(&cache)
                .await
                .unwrap_or_else(|| json!({"state":"unknown"}));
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
struct Probe {
    client: RouterHttpClient,
    credential: RouterCredential,
    pin: super::router_pin_readers::PendingPin,
    slots: Arc<tokio::sync::Semaphore>,
    clock: Arc<dyn agentstudio_link_core::LinkClock>,
    machine: String,
    session: SessionRef,
}
impl Probe {
    async fn ask<T: serde::de::DeserializeOwned>(
        &self,
        tool: RouterReadTool,
        args: Value,
    ) -> Option<T> {
        let args = RouterCallArguments::new(args.to_string().into_bytes())?;
        let body = router_request_for(tool, &args, &self.machine, Some(&self.session)).ok()?;
        let reply = self
            .client
            .call(http_tool(tool), &body, &self.credential, self.pin.reader())
            .await
            .ok()?;
        serde_json::from_str(reply.as_str()).ok()
    }
    async fn sample(self, cache: &Mutex<Option<Sample>>) -> Option<Value> {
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
        let running = json!({"state":"running","turnId":turn,"waiting":null});
        let mut result = {
            let mut last = lock(cache);
            let Some(sample) = last.as_mut().filter(|s| s.position == position) else {
                *last = Some(Sample {
                    position,
                    replay: Replay::Due { skip: 0, delay: 2 },
                });
                return Some(running);
            };
            let Some(delay) = sample.due() else {
                return sample.answer().or_else(|| {
                    matches!(sample.replay, Replay::Reading { .. }).then_some(running)
                });
            };
            let Ok(permit) = self.slots.clone().try_acquire_owned() else {
                return Some(running);
            };
            let (send, answer) = tokio::sync::watch::channel(None);
            let timeout = self
                .clock
                .sleep_until(self.clock.now().after(std::time::Duration::from_secs(60)));
            let task = tokio::spawn(async move {
                let _permit = permit;
                let waits = async {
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
                    Some(
                        json!({"state":"running","turnId":turn,"waiting":waits.observed.len().min(99)}),
                    )
                };
                let value = tokio::select! {biased; ()=timeout=>None, answer=waits=>answer};
                drop(self);
                send.send_replace(value);
            });
            sample.replay = Replay::Reading {
                task: task.abort_handle(),
                answer: answer.clone(),
                delay,
            };
            answer
        };
        // Only the triggering question waits. Its cancellation releases this receiver,
        // leaving the replay and its transient pin owned by the position.
        result.changed().await.ok()?;
        result.borrow().clone()
    }
}
