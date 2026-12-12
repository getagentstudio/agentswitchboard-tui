//! A link owns each session's two most recent page pins. Pending requests hold
//! only a weak reference so a late answer cannot reopen a closed link.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use agentstudio_link_quiche::LinkSerial;
use agentstudio_link_wire::SessionRef;
use tokio::runtime::Handle;

use crate::router_http_client::{ReaderSessionId, RouterCredential, RouterHttpClient};

const MAX_ACTIVE_PINS_PER_SESSION: usize = 2;
type SessionPins = Mutex<HashMap<SessionRef, VecDeque<(String, PinReader)>>>;

pub(super) struct RouterPinReaders {
    next_seq: AtomicU64,
    links: HashMap<LinkSerial, Arc<SessionPins>>,
}

impl Default for RouterPinReaders {
    fn default() -> Self {
        Self {
            next_seq: AtomicU64::new(1),
            links: HashMap::new(),
        }
    }
}

impl RouterPinReaders {
    pub(super) fn begin(
        &mut self,
        link: LinkSerial,
        client: &RouterHttpClient,
        runtime: &Handle,
        credential: &RouterCredential,
    ) -> Option<PendingPin> {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let reader = ReaderSessionId::new(format!("agentstudio-daemon-link-{}-p-{seq}", link.0))?;
        Some(PendingPin {
            sessions: Arc::downgrade(self.links.entry(link).or_default()),
            owner: PinReader {
                reader,
                client: client.clone(),
                runtime: runtime.clone(),
                credential: credential.clone(),
            },
        })
    }

    pub(super) fn lookup(
        &self,
        link: LinkSerial,
        session: &SessionRef,
        pin: &str,
    ) -> Option<ReaderSessionId> {
        let sessions = self
            .links
            .get(&link)?
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        sessions
            .get(session)?
            .iter()
            .find(|(id, _)| id == pin)
            .map(|(_, owner)| owner.reader.clone())
    }

    pub(super) fn close_link(&mut self, link: LinkSerial) {
        self.links.remove(&link);
    }
}

pub(super) struct PendingPin {
    sessions: Weak<SessionPins>,
    owner: PinReader,
}

impl PendingPin {
    pub(super) fn reader(&self) -> &ReaderSessionId {
        &self.owner.reader
    }

    pub(super) fn register(self, session: SessionRef, reply: &[u8]) {
        #[derive(serde::Deserialize)]
        #[serde(tag = "kind", rename_all = "camelCase")]
        enum Answer {
            Ok { body: PinBody },
        }
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct PinBody {
            pin_id: String,
        }
        let Ok(Answer::Ok { body }) = serde_json::from_slice(reply) else {
            return;
        };
        let Some(sessions) = self.sessions.upgrade() else {
            return;
        };
        let mut sessions = sessions.lock().unwrap_or_else(PoisonError::into_inner);
        let pins = sessions.entry(session).or_default();
        if pins.len() == MAX_ACTIVE_PINS_PER_SESSION {
            pins.pop_front();
        }
        pins.push_back((body.pin_id, self.owner));
    }
}

/// Eviction, link closure and abandoned requests all release the original reader.
struct PinReader {
    reader: ReaderSessionId,
    credential: RouterCredential,
    client: RouterHttpClient,
    runtime: Handle,
}

impl Drop for PinReader {
    fn drop(&mut self) {
        let client = self.client.clone();
        let credential = self.credential.clone();
        let reader = self.reader.clone();
        self.runtime.spawn(async move {
            let _ = client.close_reader(&credential, &reader).await;
        });
    }
}
