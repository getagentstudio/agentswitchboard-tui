use crate::{SearchJump, SwitchboardTransport, UNREPORTED_FOLDER};
use adapter_api::{
    client::Client,
    generated::{SessionGetInput, SessionID},
};
use opencode_store::{Data, Keep, LoadMore, Options};
use std::{ops::Range, sync::Arc};

fn viewport_keep<T>(rows: &[T], range: Range<usize>, id: impl Fn(&T) -> &str) -> Option<Keep> {
    let visible = rows.get(range.start..range.end.min(rows.len()))?;
    Some(Keep {
        oldest: id(visible.first()?).to_owned(),
        newest: id(visible.last()?).to_owned(),
    })
}

#[derive(Debug, thiserror::Error)]
pub enum BridgeError {
    #[error("store request failed: {0}")]
    Store(String),
    #[error("no visible transcript rows")]
    EmptyViewport,
    #[error("no attached session")]
    Detached,
}

/// Lives on the local task set that owns OpenCode's store.
pub struct ProjectionStoreBridge {
    data: Data,
    transport: Arc<SwitchboardTransport>,
    session: Option<SessionID>,
}
impl ProjectionStoreBridge {
    pub fn local(transport: Arc<SwitchboardTransport>) -> Result<Self, BridgeError> {
        let client = Client::with_transport("http://switchboard.invalid", transport.clone())
            .map_err(|e| BridgeError::Store(e.to_string()))?;
        let data = Data::local(
            client,
            Options {
                directory: UNREPORTED_FOLDER.into(),
                initial_message_limit: Some(i64::from(transport.limits.page_message_limit())),
                ..Default::default()
            },
        );
        Ok(Self {
            data,
            transport,
            session: None,
        })
    }
    pub fn data(&self) -> &Data {
        &self.data
    }
    pub async fn open(&mut self, session: SessionID) -> Result<(), BridgeError> {
        self.detach();
        if !self.transport.open_session(session.as_str()).await {
            return Err(BridgeError::Store("focus unavailable".into()));
        }
        self.data
            .client()
            .session_get(&SessionGetInput {
                session_id: session.clone(),
            })
            .await
            .map_err(|e| BridgeError::Store(e.to_string()))?;
        self.session = Some(session.clone());
        self.data
            .message_sync(&session)
            .await
            .map_err(|e| BridgeError::Store(e.to_string()))
    }
    pub async fn older(&self, viewport: Range<usize>) -> Result<(), BridgeError> {
        let id = self.session.as_ref().ok_or(BridgeError::Detached)?;
        let keep = self
            .data
            .read(|s| viewport_keep(s.messages(id), viewport, |m| m.id()))
            .ok_or(BridgeError::EmptyViewport)?;
        self.data
            .message_load_more(
                id,
                LoadMore {
                    keep: Some(keep),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| BridgeError::Store(e.to_string()))
    }
    pub async fn jump(&mut self, jump: SearchJump) -> Result<(), BridgeError> {
        let id = self.session.as_ref().ok_or(BridgeError::Detached)?;
        let target = self.transport.lock().focused.clone();
        let target = target
            .filter(|target| target.session_id == id.as_str())
            .ok_or(BridgeError::Detached)?;
        self.transport
            .open_hit(&target, jump)
            .await
            .map_err(|refusal| BridgeError::Store(refusal.to_string()))?;
        self.data.evict_session(id);
        self.data
            .message_sync(id)
            .await
            .map_err(|e| BridgeError::Store(e.to_string()))
    }
    pub fn detach(&mut self) {
        if let Some(session) = self.session.take() {
            self.data.evict_session(&session);
            self.transport.detach();
        }
    }
}
impl Drop for ProjectionStoreBridge {
    fn drop(&mut self) {
        self.detach();
        self.data.dispose();
    }
}
#[cfg(test)]
#[path = "projection_store_bridge_test.rs"]
mod tests;
