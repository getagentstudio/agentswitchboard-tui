use crate::fd3_mux_protocol::{Op, header, read_frame};
use crate::{MAX_CHUNK_BYTES, MAX_CONCURRENT_STREAMS, MAX_STREAM_BUFFER_BYTES, RelayError};
use bytes::{Bytes, BytesMut};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, Weak},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt},
    sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc},
};

#[derive(Default)]
struct Inbox {
    bytes: BytesMut,
    end: Option<Result<(), RelayError>>,
}

#[derive(Default)]
struct Channel {
    inbox: Mutex<Inbox>,
    ready: Notify,
}
impl Channel {
    fn finish(&self, result: Result<(), RelayError>) {
        let mut inbox = lock(&self.inbox);
        if result.is_err() {
            inbox.bytes.clear()
        }
        inbox.end = Some(result);
        self.ready.notify_one();
    }
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

enum WriteFrame {
    Open(u32),
    Data(u32, Bytes, OwnedSemaphorePermit),
    Reset(u32),
}
struct ActiveStream {
    channel: Arc<Channel>,
    reset: mpsc::OwnedPermit<WriteFrame>,
}

struct Registry {
    high_water: u32,
    streams: HashMap<u32, ActiveStream>,
    failure: Option<RelayError>,
    limit: usize,
    outbound: mpsc::Sender<WriteFrame>,
}

impl Registry {
    fn fail(&mut self, error: RelayError) {
        self.failure = Some(error);
        for (_, stream) in self.streams.drain() {
            stream.channel.finish(Err(error))
        }
    }
    fn reset(&mut self, id: u32, reason: RelayError) {
        if let Some(stream) = self.streams.remove(&id) {
            stream.channel.finish(Err(reason));
            stream.reset.send(WriteFrame::Reset(id));
        }
    }
    fn receive(&mut self, id: u32, op: Op, data: &[u8]) -> Result<(), RelayError> {
        let Some(ActiveStream { channel, .. }) = self.streams.get(&id) else {
            return Ok(());
        };
        match op {
            Op::Open => return Err(RelayError::Malformed),
            Op::Data => {
                let mut inbox = lock(&channel.inbox);
                if data.len() > self.limit.saturating_sub(inbox.bytes.len()) {
                    drop(inbox);
                    self.reset(id, RelayError::BufferLimit);
                } else if !data.is_empty() {
                    inbox.bytes.extend_from_slice(data);
                    channel.ready.notify_one();
                }
            }
            Op::Eof | Op::Reset => {
                channel.finish(if op == Op::Eof {
                    Ok(())
                } else {
                    Err(RelayError::Reset)
                });
                self.streams.remove(&id);
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Fd3MuxClient {
    shared: Arc<Mutex<Registry>>,
    outbound: mpsc::Sender<WriteFrame>,
    data_slots: Arc<Semaphore>,
}

pub struct RelayStream {
    id: u32,
    shared: Arc<Mutex<Registry>>,
    channel: Arc<Channel>,
}

impl RelayStream {
    pub async fn recv(&mut self) -> Result<Option<Bytes>, RelayError> {
        loop {
            {
                let mut inbox = lock(&self.channel.inbox);
                if !inbox.bytes.is_empty() {
                    return Ok(Some(inbox.bytes.split().freeze()));
                }
                if let Some(end) = inbox.end {
                    return end.map(|()| None);
                }
            }
            self.channel.ready.notified().await;
        }
    }
}
impl Drop for RelayStream {
    fn drop(&mut self) {
        lock(&self.shared).reset(self.id, RelayError::Reset);
    }
}

struct DriverGuard(Weak<Mutex<Registry>>);
impl Drop for DriverGuard {
    fn drop(&mut self) {
        if let Some(shared) = self.0.upgrade() {
            let mut registry = lock(&shared);
            if registry.failure.is_none() {
                registry.fail(RelayError::Closed)
            }
        }
    }
}

/// The composition root drives this future alongside the UI. Dropping it wakes every waiter.
impl Fd3MuxClient {
    pub fn new<T: AsyncRead + AsyncWrite + Unpin + Send>(
        io: T,
    ) -> (Self, impl Future<Output = Result<(), RelayError>> + Send) {
        Self::with_buffer_limit(io, MAX_STREAM_BUFFER_BYTES)
    }
    pub fn with_buffer_limit<T: AsyncRead + AsyncWrite + Unpin + Send>(
        io: T,
        limit: usize,
    ) -> (Self, impl Future<Output = Result<(), RelayError>> + Send) {
        // One FIFO preserves OPEN before DATA under concurrent polling.
        // Each queued DATA owns a permit. It cannot consume the reserved
        // capacity for eight OPEN/RESET pairs, even with a stalled writer.
        let (outbound, mut frames) = mpsc::channel(MAX_CONCURRENT_STREAMS * 3);
        let data_slots = Arc::new(Semaphore::new(MAX_CONCURRENT_STREAMS));
        let shared = Arc::new(Mutex::new(Registry {
            outbound: outbound.clone(),
            limit,
            streams: HashMap::new(),
            high_water: 0,
            failure: None,
        }));
        let guard = DriverGuard(Arc::downgrade(&shared));
        let driver = async move {
            let (mut rx, mut tx) = tokio::io::split(io);
            let receive = async {
                loop {
                    let (id, op, data) = read_frame(&mut rx, || {
                        guard.0.upgrade().map_or(u32::MAX, |r| lock(&r).high_water)
                    })
                    .await?;
                    let Some(shared) = guard.0.upgrade() else {
                        return Ok(());
                    };
                    lock(&shared).receive(id, op, &data)?;
                }
            };
            let send = async {
                loop {
                    let Some(frame) = frames.recv().await else {
                        return Ok(());
                    };
                    let (id, op, body) = match frame {
                        WriteFrame::Open(id) => (id, Op::Open, Bytes::new()),
                        WriteFrame::Reset(id) => (id, Op::Reset, Bytes::new()),
                        WriteFrame::Data(id, body, _permit) => {
                            if !guard
                                .0
                                .upgrade()
                                .is_some_and(|r| lock(&r).streams.contains_key(&id))
                            {
                                continue;
                            }
                            (id, Op::Data, body)
                        }
                    };
                    tx.write_all(&header(id, op, body.len())?)
                        .await
                        .map_err(|_| RelayError::Closed)?;
                    tx.write_all(&body).await.map_err(|_| RelayError::Closed)?;
                    tx.flush().await.map_err(|_| RelayError::Closed)?;
                }
            };
            let result = tokio::select! {res=receive=>res,res=send=>res};
            if let Err(error) = result
                && let Some(shared) = guard.0.upgrade()
            {
                lock(&shared).fail(error)
            }
            drop(guard);
            result
        };
        (
            Self {
                shared,
                outbound,
                data_slots,
            },
            driver,
        )
    }

    fn open(&self) -> Result<RelayStream, RelayError> {
        let mut registry = lock(&self.shared);
        if let Some(err) = registry.failure {
            return Err(err);
        }
        if registry.limit == 0 {
            return Err(RelayError::BufferLimit);
        }
        let id = registry
            .high_water
            .checked_add(1)
            .ok_or(RelayError::StreamLimit)?;
        // Reserve a RESET slot for every outstanding OPEN, even under writer backpressure.
        if registry.streams.len() >= MAX_CONCURRENT_STREAMS {
            return Err(RelayError::StreamLimit);
        }
        let reset = registry
            .outbound
            .clone()
            .try_reserve_owned()
            .map_err(|_| RelayError::StreamLimit)?;
        registry
            .outbound
            .try_send(WriteFrame::Open(id))
            .map_err(|_| RelayError::StreamLimit)?;
        registry.high_water = id;
        let channel = Arc::new(Channel::default());
        registry.streams.insert(
            id,
            ActiveStream {
                channel: channel.clone(),
                reset,
            },
        );
        Ok(RelayStream {
            id,
            channel,
            shared: self.shared.clone(),
        })
    }

    pub async fn request(&self, bytes: &[u8]) -> Result<RelayStream, RelayError> {
        let stream = self.open()?;
        for chunk in bytes.chunks(MAX_CHUNK_BYTES) {
            let slot = self
                .data_slots
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| RelayError::Closed)?;
            let permit = self
                .outbound
                .reserve()
                .await
                .map_err(|_| RelayError::Closed)?;
            if let Some(end) = lock(&stream.channel.inbox).end {
                end?;
                break;
            }
            permit.send(WriteFrame::Data(
                stream.id,
                Bytes::copy_from_slice(chunk),
                slot,
            ));
        }
        Ok(stream)
    }
}
#[cfg(test)]
#[path = "fd3_mux_hegel_test.rs"]
mod histories;
