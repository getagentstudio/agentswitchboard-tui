//! A gateway's page answers over one numbered history, for tests that page, change and
//! leave a session. It keeps the read contract's rules: a fresh cut takes a pin, an older
//! page continues that pin from its exact boundary, and too many changes to messages the
//! screen has not loaded retire the pin.
use agentstudio_gateway_contract::{
    observation_records::RawRouterItem,
    session_read_wire::{
        PageSelector, ReadPageArguments, ReadPageReply, SearchHitRef, StartAgainReason,
    },
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Mutex, MutexGuard},
};
use tokio::sync::watch;

struct Pin {
    id: String,
    as_of: u64,
    oldest_sent: u64,
}

/// Page reads by how they ended. A read that is none of these is still running.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReadCounts {
    pub started: usize,
    pub answered: usize,
    pub cancelled: usize,
}

struct Book {
    identity: Value,
    newest: u64,
    revisions: BTreeMap<u64, u64>,
    event: u64,
    unloaded_bound: usize,
    unloaded: BTreeSet<u64>,
    dirty: bool,
    restart: Option<StartAgainReason>,
    pin: Option<Pin>,
    pins_taken: u64,
    counts: ReadCounts,
}

pub struct ScriptedPages {
    book: Mutex<Book>,
    /// How many reads, in the order they started, may be answered.
    answerable: watch::Sender<usize>,
}

struct RunningRead<'a> {
    pages: &'a ScriptedPages,
    answered: bool,
}
impl Drop for RunningRead<'_> {
    fn drop(&mut self) {
        let mut book = self.pages.book();
        if self.answered {
            book.counts.answered += 1;
        } else {
            book.counts.cancelled += 1;
        }
    }
}

fn message_item(number: u64, revision: u64) -> Value {
    json!({
        "id":format!("m{number}"), "order":number.to_string(), "firstSeenAtMs":10,
        "body":{
            "kind":"assistant", "group":{"id":format!("g{number}"),"order":number.to_string()},
            "body":{"kind":"message","text":{"text":format!("message {number} v{revision}"),"cut":false}}
        }
    })
}

impl ScriptedPages {
    /// `unloaded_bound`: how many changed messages the gateway keeps for ranges the screen
    /// has not loaded before it asks for a fresh cut.
    pub fn new(newest: u64, unloaded_bound: usize) -> Self {
        Self {
            book: Mutex::new(Book {
                identity: json!({"kind":"savedHistory","historyId":"h"}),
                newest,
                revisions: BTreeMap::new(),
                event: 1000,
                unloaded_bound,
                unloaded: BTreeSet::new(),
                dirty: false,
                restart: None,
                pin: None,
                pins_taken: 0,
                counts: ReadCounts::default(),
            }),
            answerable: watch::channel(usize::MAX).0,
        }
    }

    fn book(&self) -> MutexGuard<'_, Book> {
        self.book
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn counts(&self) -> ReadCounts {
        self.book().counts
    }

    pub fn newest(&self) -> u64 {
        self.book().newest
    }

    pub fn text(&self, number: u64) -> String {
        let revision = self.book().revisions.get(&number).copied().unwrap_or(0);
        format!("message {number} v{revision}")
    }

    pub fn hit(&self, number: u64) -> SearchHitRef {
        serde_json::from_value(json!({
            "historyId":"h","itemId":format!("m{number}"),"place":number.to_string(),"revision":"1"
        }))
        .unwrap()
    }

    /// Reads wait from now on, until `release`.
    pub fn hold(&self) {
        let started = self.counts().started;
        self.answerable.send_replace(started);
    }
    /// Answers the first read that waits. The ones after it keep waiting.
    pub fn release_next(&self) {
        self.answerable.send_modify(|reads| *reads += 1);
    }
    pub fn release(&self) {
        self.answerable.send_replace(usize::MAX);
    }

    pub fn restart_next_older_read(&self, reason: StartAgainReason) {
        self.book().restart = Some(reason);
    }

    pub fn replace_history(&self, identity: Value, newest: u64) {
        let mut book = self.book();
        book.identity = identity;
        book.newest = newest;
        book.pin = None;
        book.revisions.clear();
    }

    /// The gateway let its copy of the session go, and the pin with it.
    pub fn expire_pin(&self) {
        self.book().pin = None;
    }

    /// Saves a new state of message `number`, or the next message when it is one past the
    /// newest, and returns the event number and item the live stream carries.
    pub fn save(&self, number: u64) -> (u64, RawRouterItem) {
        let mut book = self.book();
        assert!((1..=book.newest + 1).contains(&number));
        book.newest = book.newest.max(number);
        let revision = book.revisions.entry(number).or_insert(0);
        *revision += 1;
        let item = message_item(number, *revision);
        book.event += 1;
        if book
            .pin
            .as_ref()
            .is_some_and(|pin| number < pin.oldest_sent)
        {
            book.unloaded.insert(number);
            if book.unloaded.len() > book.unloaded_bound {
                book.unloaded.clear();
                book.dirty = true;
            }
        }
        (book.event, serde_json::from_str(&item.to_string()).unwrap())
    }

    pub async fn read(&self, args: ReadPageArguments) -> ReadPageReply {
        let turn = {
            let mut book = self.book();
            book.counts.started += 1;
            book.counts.started
        };
        let mut running = RunningRead {
            pages: self,
            answered: false,
        };
        self.answerable
            .subscribe()
            .wait_for(|reads| *reads >= turn)
            .await
            .unwrap();
        let mut reply = self.book().answer(&args);
        running.answered = true;
        // Items keep their raw bytes, which only the page type itself can decode.
        if reply["kind"] == "ok" {
            return ReadPageReply::Ok {
                target: args.target,
                page: serde_json::from_value(reply["page"].take()).unwrap(),
            };
        }
        reply["target"] = json!(args.target);
        serde_json::from_value(reply).unwrap()
    }
}

impl Book {
    fn answer(&mut self, args: &ReadPageArguments) -> Value {
        let limit = u64::from(args.message_limit);
        let refused = |reason: &str| json!({"kind":"startAgain","reason":reason});
        let newest = self.newest;
        let (first, last) = match &args.selector {
            PageSelector::Newest => (newest.saturating_sub(limit - 1).max(1), newest),
            PageSelector::OlderThan { pin_id, before } => {
                if let Some(reason) = self.restart.take() {
                    self.pin = None;
                    return json!({"kind":"startAgain", "reason":reason});
                }
                if std::mem::take(&mut self.dirty) {
                    self.pin = None;
                    return refused("rangeDirty");
                }
                let Some(pin) = self
                    .pin
                    .as_mut()
                    .filter(|pin| pin.id == *pin_id && pin.oldest_sent == before.0)
                else {
                    return refused("pinExpired");
                };
                let first = before.0.saturating_sub(limit).max(1);
                pin.oldest_sent = first;
                self.unloaded.retain(|number| *number < first);
                (first, before.0 - 1)
            }
            PageSelector::Around { hit } => {
                let half = limit / 2;
                (
                    hit.place.0.saturating_sub(half).max(1),
                    (hit.place.0 + half - 1).min(newest),
                )
            }
            PageSelector::NewestThroughHit { hit } => {
                if newest - hit.place.0 + 1 > limit {
                    return json!({"kind":"hitTooDeep","limit":limit});
                }
                (hit.place.0, newest)
            }
        };
        if !matches!(args.selector, PageSelector::OlderThan { .. }) {
            self.pins_taken += 1;
            self.unloaded.clear();
            self.dirty = false;
            self.pin = Some(Pin {
                id: format!("pin-{}", self.pins_taken),
                as_of: self.event,
                oldest_sent: first,
            });
        }
        let pin = self.pin.as_ref().unwrap();
        let messages: Vec<_> = (first..=last)
            .map(|n| {
                let revision = self.revisions.get(&n).copied().unwrap_or(0);
                json!({"items":[message_item(n, revision)]})
            })
            .collect();
        let edge = |more: bool, from: u64| {
            if more {
                json!({"kind":"more","from":from.to_string()})
            } else {
                json!({"kind":"exhausted"})
            }
        };
        let mut position = self.identity.clone();
        position["event"] = json!(pin.as_of.to_string());
        json!({"kind":"ok","page":{
            "pinId":pin.id, "asOf":position,
            "messages":messages, "older":edge(first > 1, first), "newer":edge(last < newest, last)
        }})
    }
}
