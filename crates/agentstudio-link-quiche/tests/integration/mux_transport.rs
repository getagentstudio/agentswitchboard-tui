//! The V6 stand-in for tokio-quiche (D17): `LinkTransport` as streams
//! multiplexed over one simulated Turmoil TCP connection, with a per-stream
//! credit window so a reader that stops reading holds its sender back. It
//! replaces only the transport; quiche's own windows, stream limits and stop
//! frames are what V8 exercises.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use agentstudio_link_quiche::{LinkTransport, TransportError};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const KIND_DATA: u8 = 1;
pub const KIND_FIN: u8 = 2;
pub const KIND_STOP: u8 = 3;
pub const KIND_RESET: u8 = 4;
const KIND_CREDIT: u8 = 5;

/// Bytes a stream may have unread at the far end (the stream window).
pub const STREAM_CREDIT: usize = 64 * 1024;
/// Credit is returned in steps of this many read bytes.
const CREDIT_STEP: usize = 16 * 1024;

/// One mux frame on the simulated wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MuxFrame {
    pub stream_id: u64,
    pub kind: u8,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Default)]
struct Inbound {
    bytes: VecDeque<u8>,
    fin: bool,
    fin_delivered: bool,
    reset: bool,
    read_shut: bool,
    unreturned_credit: usize,
}

#[derive(Debug, Default)]
pub struct MuxTransport {
    is_server: bool,
    inbound: BTreeMap<u64, Inbound>,
    send_credit: BTreeMap<u64, usize>,
    stopped_by_peer: BTreeSet<u64>,
    outbound: VecDeque<MuxFrame>,
    /// Streams the far end lets this side open, when a case limits them.
    peer_streams_limit: Option<u64>,
}

impl MuxTransport {
    pub fn new(is_server: bool) -> Self {
        Self {
            is_server,
            ..Self::default()
        }
    }

    pub fn deliver(&mut self, frame: MuxFrame) {
        match frame.kind {
            KIND_STOP => {
                self.stopped_by_peer.insert(frame.stream_id);
            }
            KIND_CREDIT => {
                let mut amount = [0u8; 8];
                amount.copy_from_slice(&frame.bytes[..8]);
                *self
                    .send_credit
                    .entry(frame.stream_id)
                    .or_insert(STREAM_CREDIT) +=
                    usize::try_from(u64::from_be_bytes(amount)).unwrap();
            }
            _ => {
                let inbound = self.inbound.entry(frame.stream_id).or_default();
                if inbound.read_shut {
                    return;
                }
                match frame.kind {
                    KIND_DATA => inbound.bytes.extend(frame.bytes),
                    KIND_FIN => inbound.fin = true,
                    KIND_RESET => inbound.reset = true,
                    _ => {}
                }
            }
        }
    }

    /// Lets the far end allow `limit` more streams (`None`: plenty).
    pub fn limit_peer_streams(&mut self, limit: Option<u64>) {
        self.peer_streams_limit = limit;
    }

    pub fn take_outbound(&mut self) -> Vec<MuxFrame> {
        self.outbound.drain(..).collect()
    }

    fn credit(&mut self, stream_id: u64) -> &mut usize {
        self.send_credit.entry(stream_id).or_insert(STREAM_CREDIT)
    }
}

impl LinkTransport for MuxTransport {
    fn is_server(&self) -> bool {
        self.is_server
    }

    fn peer_streams_left(&self) -> u64 {
        self.peer_streams_limit.unwrap_or(1_000)
    }

    fn stream_send(
        &mut self,
        stream_id: u64,
        bytes: &[u8],
        fin: bool,
    ) -> Result<usize, TransportError> {
        if self.stopped_by_peer.contains(&stream_id) {
            return Err(TransportError::Stopped);
        }
        let credit = *self.credit(stream_id);
        let sent = bytes.len().min(credit);
        if sent == 0 && !bytes.is_empty() {
            return Err(TransportError::Done);
        }
        *self.credit(stream_id) -= sent;
        if sent > 0 {
            self.outbound.push_back(MuxFrame {
                stream_id,
                kind: KIND_DATA,
                bytes: bytes[..sent].to_vec(),
            });
        }
        if fin && sent == bytes.len() {
            self.outbound.push_back(MuxFrame {
                stream_id,
                kind: KIND_FIN,
                bytes: Vec::new(),
            });
        }
        Ok(sent)
    }

    fn stream_recv(
        &mut self,
        stream_id: u64,
        out: &mut [u8],
    ) -> Result<(usize, bool), TransportError> {
        let Some(inbound) = self.inbound.get_mut(&stream_id) else {
            return Err(TransportError::Done);
        };
        if inbound.reset {
            inbound.reset = false;
            inbound.fin_delivered = true;
            return Err(TransportError::Reset);
        }
        let len = out.len().min(inbound.bytes.len());
        for (slot, byte) in out.iter_mut().zip(inbound.bytes.drain(..len)) {
            *slot = byte;
        }
        let fin = inbound.fin && inbound.bytes.is_empty() && !inbound.fin_delivered;
        if fin {
            inbound.fin_delivered = true;
        }
        inbound.unreturned_credit += len;
        if inbound.unreturned_credit >= CREDIT_STEP {
            let amount = std::mem::take(&mut inbound.unreturned_credit) as u64;
            self.outbound.push_back(MuxFrame {
                stream_id,
                kind: KIND_CREDIT,
                bytes: amount.to_be_bytes().to_vec(),
            });
        }
        if len == 0 && !fin {
            return Err(TransportError::Done);
        }
        Ok((len, fin))
    }

    fn readable(&mut self) -> Vec<u64> {
        self.inbound
            .iter()
            .filter(|(_, inbound)| {
                !inbound.read_shut
                    && (!inbound.bytes.is_empty()
                        || inbound.reset
                        || (inbound.fin && !inbound.fin_delivered))
            })
            .map(|(stream_id, _)| *stream_id)
            .collect()
    }

    fn stream_capacity(&mut self, stream_id: u64) -> Result<usize, TransportError> {
        if self.stopped_by_peer.contains(&stream_id) {
            Err(TransportError::Stopped)
        } else {
            Ok(*self.credit(stream_id))
        }
    }

    fn set_urgency(&mut self, _stream_id: u64, _urgency: u8) {}

    fn shutdown_read(&mut self, stream_id: u64) {
        let inbound = self.inbound.entry(stream_id).or_default();
        inbound.read_shut = true;
        inbound.bytes.clear();
        self.outbound.push_back(MuxFrame {
            stream_id,
            kind: KIND_STOP,
            bytes: Vec::new(),
        });
    }

    fn reset_write(&mut self, stream_id: u64) {
        self.outbound.push_back(MuxFrame {
            stream_id,
            kind: KIND_RESET,
            bytes: Vec::new(),
        });
    }

    fn stream_gone(&self, stream_id: u64) -> bool {
        self.inbound
            .get(&stream_id)
            .is_none_or(|inbound| inbound.read_shut || inbound.fin_delivered)
    }
}

pub async fn write_frames(
    socket: &mut (impl AsyncWrite + Unpin),
    frames: Vec<MuxFrame>,
) -> std::io::Result<()> {
    for frame in frames {
        let mut encoded = Vec::with_capacity(13 + frame.bytes.len());
        encoded.extend_from_slice(&frame.stream_id.to_be_bytes());
        encoded.push(frame.kind);
        encoded.extend_from_slice(&u32::try_from(frame.bytes.len()).unwrap().to_be_bytes());
        encoded.extend_from_slice(&frame.bytes);
        socket.write_all(&encoded).await?;
    }
    Ok(())
}

pub async fn read_frame(socket: &mut (impl AsyncRead + Unpin)) -> std::io::Result<MuxFrame> {
    let mut header = [0u8; 13];
    socket.read_exact(&mut header).await?;
    let mut stream_id = [0u8; 8];
    stream_id.copy_from_slice(&header[..8]);
    let mut len = [0u8; 4];
    len.copy_from_slice(&header[9..13]);
    let mut bytes = vec![0; u32::from_be_bytes(len) as usize];
    socket.read_exact(&mut bytes).await?;
    Ok(MuxFrame {
        stream_id: u64::from_be_bytes(stream_id),
        kind: header[8],
        bytes,
    })
}
